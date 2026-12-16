//! Per-turn authority, receipts and audit. Only structured calls reach this module.
use super::*;
use std::collections::HashMap;

const MAX_SCRIPTS: usize = 2;
#[derive(Default)]
pub(super) struct Actions {
    pub files: Vec<V>,
    pub notices: Vec<db::AttachmentNotice>,
    pub sources: sources::Sources,
    pub goodbye: bool,
    pub write_error: Option<String>,
    pub failure: Option<String>,
    pub succeeded: bool,
    pub device: Vec<String>,
    pub command: recovery::CommandState,
    queued: bool,
    runs: usize,
    failed_writes: std::collections::HashSet<String>,
    read_step: Option<usize>,
    history_read: bool,
    pub skipped: Option<&'static str>,
    external: bool,
    receipts: HashMap<String, String>,
}
impl Actions {
    // Also applied between calls in a single model response. Data obtained by
    // reading an external resource cannot authorize another privileged action.
    pub fn allows(&self, n: &str) -> bool {
        self.skipped.is_none() && self.blocked(n, None).is_none()
    }

    pub fn read_only(&self) -> bool {
        self.read_step.is_some() || self.history_read
    }

    // Some(step) means this call was already present in the same model response.
    // None is the next model request, after it has seen the untrusted data.
    fn blocked(&self, n: &str, step: Option<usize>) -> Option<&'static str> {
        if self.queued {
            return Some("已有任务或脚本提交，后续操作未执行。请先查看提交结果。");
        }
        if self.goodbye {
            return Some("通话已结束，后续操作未执行。");
        }
        if let Some(batch) = self.read_step {
            if step != Some(batch) || !matches!(n, "read_file" | "list_files") {
                return Some(match n {
                    "save_file" | "update_file" | "rename_file" | "trash_file" => {
                        "本轮读文件后只做分析，后续文件修改未执行。请单独说明要保存或修改的内容。"
                    }
                    "request_script" => "读文件后没有运行脚本。要继续，请单独说明要运行哪个脚本。",
                    _ => "读文件后的其他操作未执行。请单独说明下一步要做什么。",
                });
            }
        }
        if self.history_read {
            return Some("查询任务历史后的其他操作未执行。请单独说明下一步要做什么。");
        }
        if !self.command.allows(n) {
            return Some("当前命令流程已结束，其他操作未执行。");
        }
        if self.external && !matches!(n, "read_page" | "search" | "save_file") {
            return Some("联网查询后不能直接操作设备或运行程序，后续操作未执行。请单独提出请求。");
        }
        if self.runs >= MAX_SCRIPTS {
            return Some("本轮脚本已达到执行上限，后续操作未执行。请先核对运行结果。");
        }
        if self.runs > 0 && !matches!(n, "save_file" | "request_script" | "goodbye") {
            return Some("隔离脚本运行后的其他操作未执行。请单独提出请求。");
        }
        None
    }
    pub fn allows_page(&self, linked: bool) -> bool {
        linked || self.sources.has_search()
    }
    fn invoke(&mut self, t: &Turn, n: &str, args: &V, auto: bool) -> R<String> {
        let a = &t.app;
        let c = a.db().setting()?;
        if !tools::permissions::permitted(&c, t.who, t.voice, n) {
            if n == "host_command" {
                self.command.record(terminal::host::Kind::Unavailable);
            }
            return Err("权限已关闭".into());
        }
        t.check()?;
        match n {
            "host_command" if t.job == 0 => {
                let result = terminal::host::run(
                    a,
                    t.chat,
                    t.who,
                    field(args, "command"),
                    t.rev,
                    self.command.last(),
                );
                self.command.record(result.kind);
                result.model
            }
            "host_command" => Err("后台不可执行主机命令".into()),
            "request_script" => {
                let name = field(args, "name");
                if self.failed_writes.contains(name) {
                    return Err("本轮写入这个脚本失败，不能改用同名旧文件".into());
                }
                let digest = self
                    .files
                    .iter()
                    .rev()
                    .find(|v| v["name"] == name)
                    .and_then(|v| v["sha256"].as_str());
                if digest.is_none() && !tools::permissions::workspace_input(&c, t.who) {
                    return Err("未授权读取旧脚本，请新建脚本".into());
                }
                if auto {
                    self.runs += 1;
                    let (result, notice) =
                        terminal::automatic(a, t.chat, t.who, name, t.rev, digest)?;
                    self.notices.extend(notice);
                    Ok(result)
                } else {
                    terminal::request_checked(a, t.chat, t.who, name, digest)
                }
            }
            _ => tools::execute(a, t.who, t.voice, n, args, t.start, t.chat),
        }
    }
    pub fn call(&mut self, t: &Turn, step: usize, n: &str, args: V, auto: bool) -> R<String> {
        t.check()?;
        if let Some(reason) = self.blocked(n, Some(step)) {
            t.app
                .db()
                .skip_turn_tool(t.chat, t.job, t.who, n, t.user_msg, reason)?;
            self.skipped.get_or_insert(reason);
            return Ok(json!({"ok":false,"skipped":true,"reason":reason}).to_string());
        }
        let mut key = if n == "host_command" {
            format!("{n}:{}", field(&args, "command").trim_matches(' '))
        } else {
            format!("{n}{args}")
        };
        if n == "request_script" {
            if let Some(file) = self.files.iter().rev().find(|v| v["name"] == args["name"]) {
                key.push_str(field(file, "sha256"));
            }
        }
        if let Some(r) = self.receipts.get(&key) {
            if let Some(kind) = self.command.last() {
                // The second proposal was identical. Close without issuing a ticket.
                self.command = recovery::CommandState::Duplicate(kind);
                return Ok("与上次申请的命令相同，未重复执行。请说明原失败原因。".into());
            }
            return Ok(r.clone());
        }
        self.external |= matches!(n, "read_page" | "search");
        if n == "read_file" {
            self.read_step = Some(step);
        }
        self.history_read |= n == "job_history";
        let a = &t.app;
        if t.job > 0
            && !a
                .db()
                .progress(t.job, "执行中", &format!("步骤 {} · {n}", step + 1))?
        {
            return Err("已取消".into());
        }
        let ticket = a
            .db()
            .begin_turn_tool(t.chat, t.job, t.who, n, t.user_msg)?;
        let outcome = self.invoke(t, n, &args, auto);
        let (success, reason) = if let Some(kind) = self.command.last() {
            (kind == terminal::host::Kind::Success, Some(kind.reason()))
        } else if auto && n == "request_script" {
            let ok = outcome
                .as_ref()
                .is_ok_and(|s| serde_json::from_str::<V>(s).is_ok_and(|v| v["ok"] == true));
            (ok, Some("工作区脚本未成功完成"))
        } else {
            (outcome.is_ok(), None)
        };
        a.db().finish_turn_tool(ticket, success, reason)?;
        self.sources.record(n, &args, &outcome);
        let result = match outcome {
            Ok(s) => {
                self.succeeded |= success;
                self.queued = matches!(n, "background" | "condition" | "device_schedule")
                    || (n == "request_script" && !auto);
                if matches!(n, "save_file" | "update_file") {
                    self.files.push(serde_json::from_str(&s)?);
                    self.failed_writes.remove(field(&args, "name"));
                    self.write_error = None;
                }
                self.goodbye = n == "goodbye";
                s
            }
            Err(e) => {
                let msg = format!("工具未完成：{e}");
                if matches!(n, "save_file" | "update_file") {
                    self.failed_writes.insert(field(&args, "name").to_owned());
                    self.write_error = Some(format!("文件未保存 · {e}"))
                }
                let reason = format!("{n} · {msg}");
                if t.job > 0 {
                    a.db().progress(t.job, "执行中", &reason)?;
                }
                self.failure = Some(reason);
                msg
            }
        };
        if matches!(n, "volume" | "brightness") {
            self.device.push(format!(
                "{}：{}",
                if n == "volume" { "音量" } else { "亮度" },
                result
            ))
        }
        // Do not replay ambiguous failures, e.g. when a device applied a change
        // but its read-back timed out. A corrected argument is a separate call.
        self.receipts.insert(key, result.clone());
        Ok(result)
    }
}
