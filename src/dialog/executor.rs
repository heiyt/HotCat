//! Per-turn authority, receipts and audit. Only structured calls reach this module.
use super::*;
use crate::agent::{Call, Decision, Planner};
use receipts::{Ledger, Receipt};
use tools::registry::{self, Effect, Spec};

// Each proposed call gets exactly one response under its original ID, including
// cache hits and skips. Only actual execution produces new evidence.
pub(super) struct ToolResponse {
    pub id: String,
    pub content: String,
}

#[derive(Default)]
pub(super) struct Actions {
    pub files: Vec<V>,
    pub file_notices: Vec<db::AttachmentNotice>,
    pub ledger: Ledger,
    pub interrupted: bool,
    pub notices: Vec<db::AttachmentNotice>,
    pub sources: sources::Sources,
    memory: db::MemorySnapshot,
    pub planner: Planner,
    pub mcp: Option<crate::mcp::Client>,
}
impl Actions {
    pub fn new(cfg: &V, memory: db::MemorySnapshot) -> Self {
        Self {
            memory,
            planner: Planner::new(cfg),
            ..Default::default()
        }
    }

    fn invoke(&mut self, t: &Turn, spec: Spec, n: &str, args: &V, auto: bool) -> R<String> {
        let a = &t.app;
        // Linearize short mutations with settings changes and foreground stop.
        // Network, host, sandbox and hardware calls have separate lifetimes.
        let _dispatch = spec.short_mutation().then(|| a.dispatch.lock().unwrap());
        let c = a.db().setting()?;
        if t.job > 0 && !spec.job(t.scheduled) {
            return Err("该入口不允许此操作".into());
        }
        if !spec.permitted(&c, t.who, t.voice) {
            if n == "host_command" {
                self.planner
                    .record_command(terminal::host::Kind::Unavailable);
            }
            return Err("权限已关闭".into());
        }
        t.check()?;
        self.planner.check_time()?;
        match n {
            name if name.starts_with("mcp_") => {
                self.mcp.as_mut().ok_or("没有 MCP 会话")?.call(name, args)
            }
            "plan_steps" => self.planner.begin_steps(args),
            "correct_memory" => self.memory.correct(&a.db(), args),
            "host_command" if t.job == 0 => {
                let result = terminal::host::run(
                    a,
                    t.chat,
                    t.who,
                    field(args, "command"),
                    t.rev,
                    self.planner.command().last(),
                );
                self.planner.record_command(result.kind);
                result.model
            }
            "host_command" => Err("后台不可执行主机命令".into()),
            "request_script" => {
                let name = field(args, "name");
                if self.ledger.failed_write(name) {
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
                    self.planner.script_started();
                    let (result, notice) =
                        terminal::automatic(a, t.chat, t.who, name, t.rev, digest)?;
                    self.notices.extend(notice);
                    Ok(result)
                } else {
                    terminal::request_checked(a, t.chat, t.who, name, digest, t.rev)
                }
            }
            _ => tools::execute(a, t.who, t.voice, n, args, t.start, t.chat),
        }
    }
    fn progress(&self, t: &Turn, name: &str, suffix: &str) -> R<()> {
        if t.job > 0 {
            let progress = format!("步骤 {} · {name}{suffix}", self.planner.position());
            if !t.app.db().progress(t.job, t.job_revision, &progress)? {
                return Err("已取消".into());
            }
        }
        Ok(())
    }
    pub fn execute(&mut self, t: &Turn, step: usize, call: Call, auto: bool) -> R<ToolResponse> {
        let Call { id, name, args } = call;
        let content = self.call(t, step, &name, args, auto)?;
        Ok(ToolResponse { id, content })
    }

    pub(super) fn call(
        &mut self,
        t: &Turn,
        step: usize,
        n: &str,
        args: V,
        auto: bool,
    ) -> R<String> {
        t.check()?;
        let a = &t.app;
        let spec = registry::lookup(n).ok_or("未注册的工具")?;
        let decision = self.planner.admit(step, n, &args, &self.files)?;
        let key = match decision {
            Decision::Skip(reason) => {
                a.db()
                    .skip_turn_tool(t.chat, t.job, t.who, n, t.user_msg, reason)?;
                a.emit(Event::Result(t.lane(), "已跳过"));
                return Ok(json!({"ok":false,"skipped":true,"reason":reason}).to_string());
            }
            Decision::Cached(result) => {
                self.progress(t, n, "（复用本轮结果，未重复执行）")?;
                a.emit(Event::Result(t.lane(), "已复用"));
                return Ok(result);
            }
            Decision::Execute(key) => key,
        };
        self.progress(t, n, "")?;
        let ticket = a
            .db()
            .begin_turn_tool(t.chat, t.job, t.who, n, t.user_msg)?;
        a.emit(Event::Tool(t.lane(), n));
        let outcome = self.invoke(t, spec, n, &args, auto);
        let receipt = Receipt::from_result(
            n,
            spec.effect,
            &args,
            &outcome,
            auto,
            self.planner.command().last(),
        );
        a.db()
            .finish_turn_tool(ticket, receipt.state, receipt.reason)?;
        a.emit(Event::Result(t.lane(), receipt.state.label()));
        self.sources.record(n, &args, &outcome);
        self.planner
            .feedback(n, receipt.state == db::ToolState::Complete);
        if let Some((done, total)) = self.planner.progress() {
            a.emit(Event::PlanProgress(t.lane(), done, total));
        }
        self.ledger.record(receipt);
        let result = match outcome {
            Ok(s) => {
                self.planner.accepted(n, auto);
                if spec.effect == Effect::Write {
                    self.publish(t, serde_json::from_str(&s)?)?;
                }
                s
            }
            Err(e) => {
                let msg = format!("工具未完成：{e}");
                if t.job > 0 {
                    a.db()
                        .progress(t.job, t.job_revision, &format!("{n} · {msg}"))?;
                }
                msg
            }
        };
        self.planner.remember(key, &result);
        Ok(result)
    }

    fn publish(&mut self, t: &Turn, file: V) -> R<()> {
        self.files.push(file.clone());
        let d = t.app.db();
        if t.job > 0 {
            if d.0.execute(
                "UPDATE jobs SET files=? WHERE id=? AND rev=? AND status='执行中' AND reserved=0",
                rusqlite::params![serde_json::to_string(&self.files)?, t.job, t.job_revision],
            )? != 1
            {
                return Err("任务已取消".into());
            }
        } else if t.chat > 0 {
            self.file_notices
                .push(d.tool_notice(t.chat, "已保存到工作区", &[file])?);
        }
        Ok(())
    }
}
