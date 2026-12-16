use super::*;
use crate::providers::field;
mod policy;
mod session;
pub use session::{record_guest, GuestSession};

mod executor;
mod model;
mod output;
mod recovery;
pub use output::{attachment_notice, clean, history_text, invalid_notice};

struct Turn {
    app: Arc<App>,
    rev: u64,
    who: Who,
    voice: bool,
    chat: i64,
    user_msg: Option<i64>,
    job: i64,
    scheduled: bool,
    start: i64,
}
impl Turn {
    fn current(&self) -> bool {
        if self.job > 0 {
            self.app
                .db()
                .0
                .query_row("SELECT status FROM jobs WHERE id=?", [self.job], |r| {
                    r.get::<_, String>(0)
                })
                .is_ok_and(|s| s == "执行中")
        } else {
            self.app.rev.load(SeqCst) == self.rev
        }
    }
    fn check(&self) -> R<()> {
        if self.current() {
            Ok(())
        } else {
            Err("已取消".into())
        }
    }
    fn run(&self, cfg: V, history: Vec<V>, output_name: &str) -> R<String> {
        let prompt = self.prompt(
            &cfg,
            output_name,
            history.last().map_or("", |v| field(v, "content")),
        )?;
        // Capture the answer visible at submission. Later chat changes cannot retarget a save.
        let previous = history
            .iter()
            .rev()
            .find(|m| m["role"] == "assistant")
            .map(|m| m["content"].clone());
        let mut actions = executor::Actions::default();
        let auto =
            cfg["script_mode"] == "auto" && terminal::enabled(&cfg, self.who) && self.job == 0;
        let linked = history
            .last()
            .is_some_and(|m| field(m, "content").contains("https://"));
        let mut model = model::Conversation::new(&cfg, prompt, history);
        let catalog = self.available_tools(&cfg, output_name, previous.is_some());
        let web_enabled = catalog.iter().any(|t| t["function"]["name"] == "search");
        let limit = cfg["turn_steps"].as_u64().unwrap_or(6).clamp(2, 12) as usize;
        for step in 0..limit {
            self.check()?;
            let tools: Vec<_> = catalog
                .iter()
                .filter(|t| {
                    let name = field(&t["function"], "name");
                    step + 1 < limit
                        && actions.allows(name)
                        && (name != "read_page" || actions.allows_page(linked))
                })
                .cloned()
                .collect();
            let answer = model.next(self, &actions, tools, step == 0)?;
            let (body, sent) = match answer {
                model::Step::Calls(calls) => {
                    for call in calls {
                        let (name, args) = call.resolve(previous.as_ref())?;
                        let result = actions.call(self, step, name, args, auto)?;
                        model.receipt(call.id, result);
                    }
                    if self.job > 0 {
                        if let Some(reason) = actions.skipped {
                            return Err(reason.into());
                        }
                    }
                    continue;
                }
                model::Step::Text { body, sent } => (body, sent),
            };
            return self.deliver(body, sent, actions, web_enabled, output_name);
        }
        Err("本轮已达到工具调用上限".into())
    }
    fn deliver(
        &self,
        body: String,
        sent: usize,
        actions: executor::Actions,
        web_enabled: bool,
        output_name: &str,
    ) -> R<String> {
        let a = &self.app;
        let (mut text, mood, strength) = clean(&body, true);
        if let Some(problem) = actions.write_error {
            if self.job > 0 {
                return Err(problem.into());
            }
            text = if actions.command.last().is_some() || actions.skipped.is_some() {
                format!("{problem}。{text}")
            } else {
                problem
            };
        } else if !actions.device.is_empty()
            && actions.command.last().is_none()
            && actions.skipped.is_none()
            && (actions.failure.is_some() || text.is_empty() || text == output::invalid())
        {
            text = actions.device.join("。");
        }
        if text.trim().is_empty() {
            return Err("模型返回空内容，请检查配置".into());
        }
        if self.job > 0 && !actions.succeeded {
            if let Some(reason) = actions.failure {
                return Err(reason.into());
            }
        }
        self.commit(
            &text,
            web_enabled.then_some(&actions.sources),
            actions.files,
            &actions.notices,
            output_name,
        )?;
        if self.voice {
            a.say(
                self.rev,
                text.get(sent..).unwrap_or_default(),
                &mood,
                strength,
            )?;
            if actions.goodbye {
                a.finish(self.rev)?
            }
        }
        Ok(text)
    }
    fn clear_draft(&self) {
        if self.job == 0 {
            let mut l = self.app.live.lock().unwrap();
            if l.turn == self.rev {
                l.draft.clear()
            }
        }
    }
}
pub enum Origin {
    Voice(u64),
    Text(Option<i64>),
}

pub fn submit(a: &Arc<App>, text: &str, who: Who, origin: Origin, background: bool) -> R<u64> {
    submit_inner(a, text, who, origin, background, None)
}
pub fn submit_voice(a: &Arc<App>, text: &str, who: Who, epoch: u64, expected_rev: u64) -> R<u64> {
    submit_inner(
        a,
        text,
        who,
        Origin::Voice(epoch),
        false,
        Some(expected_rev),
    )
}
fn submit_inner(
    a: &Arc<App>,
    text: &str,
    who: Who,
    origin: Origin,
    background: bool,
    expected_rev: Option<u64>,
) -> R<u64> {
    let text = text.trim();
    if text.is_empty() || text.len() > 12000 {
        return Err("消息为空或超过限制".into());
    }
    let _guard = a.dispatch.lock().unwrap();
    if expected_rev.is_some_and(|rev| rev != a.rev.load(SeqCst)) {
        return Ok(0);
    }
    let voice = match origin {
        Origin::Voice(epoch) if epoch != a.chat_epoch.load(SeqCst) => return Ok(0),
        Origin::Voice(_) => true,
        Origin::Text(Some(chat)) if chat != a.db().active()? => {
            return Err("当前聊天已切换，请核对聊天后再发送".into());
        }
        Origin::Text(_) => false,
    };
    if a.inflight.load(SeqCst) >= 5 {
        return Err("等待中的请求过多，请稍后重试".into());
    }
    let (cfg, chat, user_msg, history) = {
        let d = a.db();
        let cfg = d.setting()?;
        if field(&cfg, "chat_key").trim().is_empty() {
            return Err("请先配置对话 API Key".into());
        }
        if who.personal() {
            a.guest.lock().unwrap().reset_context();
            if background && text.len() > 4096 {
                return Err("后台任务指令过长".into());
            }
            let (chat, msg) = d.start_turn(text, voice.then_some(who))?;
            if background {
                d.create_plan(
                    &db::Plan {
                        kind: "后台任务".into(),
                        text: text.into(),
                        ..Default::default()
                    },
                    chat,
                    "chat",
                )?;
                return Ok(0);
            }
            (cfg, chat, Some(msg), d.history(chat, 24)?)
        } else {
            let (chat, msg, history) =
                a.guest
                    .lock()
                    .unwrap()
                    .begin(&d, who, text, cfg["save_guest_voice"] == true)?;
            (cfg, chat, msg, history)
        }
    };
    let rev = a.stop();
    {
        let mut l = a.live.lock().unwrap();
        l.turn = rev;
        l.busy = true;
        l.error.clear();
        l.draft.clear();
        l.who = who.label().into();
    }
    a.inflight.fetch_add(1, SeqCst);
    let t = Turn {
        app: a.clone(),
        rev,
        who,
        voice,
        chat,
        user_msg,
        job: 0,
        scheduled: false,
        start: db::now(),
    };
    if let Err(e) = thread::Builder::new()
        .name(format!("chat-{rev}"))
        .spawn(move || {
            let result = t.run(cfg, history, "");
            let a = &t.app;
            a.inflight.fetch_sub(1, SeqCst);
            {
                let mut l = a.live.lock().unwrap();
                if l.turn == rev {
                    l.busy = false;
                    l.draft.clear();
                    if let Err(e) = result {
                        l.error = e.to_string()
                    }
                }
            }
        })
    {
        a.inflight.fetch_sub(1, SeqCst);
        let mut l = a.live.lock().unwrap();
        l.busy = false;
        l.error = format!("无法启动对话线程：{e}");
        return Err(l.error.clone().into());
    }
    Ok(rev)
}
pub fn execute_job(a: &Arc<App>, work: &db::Work) -> R<String> {
    let cfg = a.db().setting()?;
    work.check_source(&cfg)?;
    let turn = Turn {
        app: a.clone(),
        rev: 0,
        who: if work.owner_voice {
            Who::Owner
        } else {
            Who::Admin
        },
        voice: false,
        chat: work.chat,
        user_msg: None,
        job: work.id,
        scheduled: work.scheduled,
        start: db::now(),
    };
    // Legacy CLI task submissions inherit only the history visible at submission.
    let history = if work.anchor > 0 {
        let messages = a.db().history_until(work.chat, work.anchor)?;
        if messages.is_empty() {
            return Err("原聊天已删除".into());
        }
        messages
    } else if let Some((_, fact)) = &work.trigger {
        vec![
            json!({"role":"user","content":format!("触发时的设备信息（仅供参考）\n{fact}\n本次任务\n{}",work.text)}),
        ]
    } else {
        vec![json!({"role":"user","content":work.text})]
    };
    turn.run(cfg, history, &work.output_name)
}

#[test]
fn labels() {
    assert_eq!(
        clean("[happiness?] Let me pick: [happy:55]好[playful:35]", true),
        ("好".into(), "playful".into(), 35)
    );
    assert_eq!(clean("a[0] [sad:", false).0, "a[0] ");
    assert_eq!(clean("好了【happy：50】", true).0, "好了");
}

#[cfg(test)]
mod reliability_tests;
