use super::*;
use crate::tools::permissions::workspace_input;

pub fn summary(a: &App) -> V {
    let slot = a.access.review.lock().unwrap();
    slot.as_ref()
        .filter(|r| r.active())
        .map(|r| json!({"name":r.name,"running":r.stage==Stage::Running,"ticket":r.ticket}))
        .unwrap_or_default()
}

// Never leak the source or process output in the polled application state.
pub fn web(a: &Arc<App>, x: &V) -> R<V> {
    let op = field(x, "op");
    let p = local(a, &json!({"op":"script_preview"}))?;
    if op == "review_source" {
        return Ok(p);
    }
    if p["ticket"] != x["ticket"] || p["digest"] != x["digest"] {
        return Err("申请已变化，请重新查看".into());
    }
    if op == "review_deny" {
        return local(a, &json!({"op":"script_reject","ticket":p["ticket"]}));
    }
    let cli = op == "script_run_cli";
    local(
        a,
        &json!({"op":"script_claim","ticket":p["ticket"],"digest":p["digest"]}),
    )?;
    let a = a.clone();
    thread::spawn(move || {
        let _runner = a.access.runner.lock().unwrap();
        // request_script only created the review. Record the actual run separately,
        // including errors, interrupted reviews, and failures to publish attachments.
        let mut audit = None;
        // A review can wait behind another run. Recheck after the wait, and
        // derive access from the stored identity, never the preview label.
        let inputs = (|| -> R<_> {
            let _guard = a.dispatch.lock().unwrap();
            let d = a.db();
            let slot = a.access.review.lock().unwrap();
            let r = slot
                .as_ref()
                .filter(|r| {
                    r.ticket == field(&p, "ticket") && r.stage == Stage::Running && r.active()
                })
                .ok_or("申请已过期或撤销")?;
            let cfg = d.setting()?;
            if !enabled(&cfg, r.who) || d.active()? != r.chat {
                return Err("权限或会话已变更".into());
            }
            audit = Some(d.begin_tool(r.chat, 0, r.who, "script_run")?);
            Ok((
                workspace_input(&cfg, r.who),
                r.who,
                a.access.script_version(r.who),
            ))
        })();
        let result = inputs.and_then(|(read, who, version)| {
            sandbox::run(&a, field(&p, "source").into(), read, || {
                a.access.script_version(who) == version
            })
            .map(|out| (out, read))
        });
        let _guard = a.dispatch.lock().unwrap();
        let d = a.db();
        let close_audit = |success| {
            if let Some(id) = audit {
                if let Err(e) = d.finish_tool(id, success) {
                    a.error(format!("脚本执行记录保存失败：{e}"));
                }
            }
        };
        let mut slot = a.access.review.lock().unwrap();
        let Some(r) = slot
            .as_mut()
            .filter(|r| r.ticket == field(&p, "ticket") && r.stage == Stage::Running)
        else {
            close_audit(false);
            return;
        };
        let finish = (|| -> R<V> {
            let (out, read) = result?;
            let cfg = d.setting()?;
            if !r.active()
                || !enabled(&cfg, r.who)
                || d.active()? != r.chat
                || (read && !workspace_input(&cfg, r.who))
            {
                return Err("权限或会话已变更".into());
            }
            let files = outputs::publish(&a, out.files, |files| {
                if !cli || !files.is_empty() {
                    let text = format!(
                        "{} · {}\n{}{}",
                        r.name,
                        if out.ok {
                            "运行完成"
                        } else {
                            "执行失败"
                        },
                        if cli { "" } else { &out.stdout },
                        if cli { "" } else { &out.stderr }
                    );
                    d.tool_notice(r.chat, text.trim(), files)?;
                }
                Ok(())
            })?;
            Ok(json!({"ok":out.ok,"stdout":out.stdout,"stderr":out.stderr,"files":files}))
        })();
        let v = finish.unwrap_or_else(|e| {
            if !cli {
                let text = format!("{} · 执行失败\n{e}", r.name);
                if let Err(err) = d.tool_notice(r.chat, &text, &[]) {
                    a.error(format!("附件回执保存失败：{err}"));
                }
            }
            json!({"ok":false,"stderr":e.to_string()})
        });
        let success = v["ok"] == true;
        close_audit(success);
        r.stage = if success {
            Stage::Success
        } else {
            Stage::Failed
        };
        if cli {
            r.result = Some(v)
        }
    });
    Ok(json!({"ok":true}))
}

pub fn automatic(
    a: &App,
    chat: i64,
    who: Who,
    name: &str,
    rev: u64,
    expected_digest: Option<&str>,
) -> R<(String, Option<db::AttachmentNotice>)> {
    let _runner = a.access.runner.try_lock().map_err(|_| "脚本执行中")?;
    let version = a.access.script_version(who);
    let current = || a.access.script_version(who) == version && a.sessions.current() == rev;
    let validate = || -> R<bool> {
        let d = a.db();
        let c = d.setting()?;
        if !current()
            || !enabled(&c, who)
            || c["script_mode"] != "auto"
            || chat <= 0
            || chat != d.active()?
        {
            return Err("自动执行未授权或本轮已结束".into());
        }
        Ok(workspace_input(&c, who))
    };
    let read = validate()?;
    let (body, digest) = snapshot(a, name)?;
    if (!read && expected_digest.is_none()) || expected_digest.is_some_and(|hash| hash != digest) {
        return Err("本轮未创建该脚本或脚本已变化，未自动运行".into());
    }
    let out = sandbox::run(a, body, read, current)?;
    let _guard = a.dispatch.lock().unwrap();
    if !validate()? && read {
        return Err("工作区读取权限已变更".into());
    }
    let d = a.db();
    let mut notice = None;
    let files = outputs::publish(a, out.files, |files| {
        if !files.is_empty() {
            notice = Some(d.tool_notice(chat, "已保存到工作区", files)?);
        }
        Ok(())
    })?;
    Ok((
        json!({"ok":out.ok,"stdout":out.stdout,"stderr":out.stderr,"files":files}).to_string(),
        notice,
    ))
}
