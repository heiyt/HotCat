//! Per-turn planning state. No database, transport or execution handles.
//! A proposed step always needs a fresh permission check at execution time.
use crate::{providers::field, system, tools, Who, R, V};
use serde_json::json;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

mod calls;
mod recovery;
mod steps;
pub(crate) use calls::{prepare, Call};
const MAX_SCRIPTS: usize = 2;
const MAX_CALLS: usize = 24;

pub enum Entry {
    Conversation {
        has_previous: bool,
    },
    Job {
        scheduled: bool,
        reserved_output: bool,
    },
}
pub fn catalog(
    cfg: &V,
    who: Who,
    voice: bool,
    caps: &system::capabilities::Registry,
    entry: Entry,
) -> Vec<V> {
    let previous = matches!(entry, Entry::Conversation { has_previous: true });
    let mut tools = tools::catalog_for(cfg, who, voice, previous);
    caps.restrict(&mut tools, cfg["script_mode"] == "auto");
    if let Entry::Job {
        scheduled,
        reserved_output,
    } = entry
    {
        tools.retain(|t| {
            let name = field(&t["function"], "name");
            tools::permissions::job_tool(name, scheduled)
                && (name != "save_file" || !reserved_output)
        });
    } else {
        steps::expose(&mut tools, cfg, who, voice);
    }
    tools
}
pub enum Decision {
    Skip(&'static str),
    Cached(String),
    Execute(String),
}

pub struct Planner {
    rounds: usize,
    deadline: Instant,
    goodbye: bool,
    command: recovery::CommandState,
    queued: bool,
    runs: usize,
    attempts: usize,
    last_fresh: Option<usize>,
    sequence: steps::Sequence,
    read_step: Option<usize>,
    history_read: bool,
    skipped: Option<&'static str>,
    external: bool,
    receipts: HashMap<String, String>,
}

impl Default for Planner {
    fn default() -> Self {
        Self::new(&V::Null)
    }
}
impl Planner {
    pub fn new(cfg: &V) -> Self {
        Self {
            rounds: cfg["turn_steps"].as_u64().unwrap_or(6).clamp(2, 12) as usize,
            deadline: Instant::now() + Duration::from_secs(300),
            command: Default::default(),
            queued: false,
            goodbye: false,
            runs: 0,
            attempts: 0,
            last_fresh: None,
            sequence: Default::default(),
            read_step: None,
            history_read: false,
            skipped: None,
            external: false,
            receipts: HashMap::new(),
        }
    }
    pub fn command(&self) -> &recovery::CommandState {
        &self.command
    }
    pub fn record_command(&mut self, kind: crate::terminal::host::Kind) {
        self.command.record(kind);
    }
    pub fn skipped(&self) -> Option<&'static str> {
        self.skipped
    }
    pub fn goodbye(&self) -> bool {
        self.goodbye
    }
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
    pub fn check_time(&self) -> R<()> {
        if self.remaining().is_zero() {
            return Err("本轮处理超时，请核对执行记录".into());
        }
        Ok(())
    }
    pub fn rounds(&self) -> usize {
        self.rounds
    }
    pub fn position(&self) -> usize {
        self.attempts
    }
    // Reserve the final request for a summary even after a successful step.
    pub fn offer(&self, step: usize, catalog: &[V], linked: bool) -> Vec<V> {
        if step >= self.rounds - 1
            || self.attempts >= MAX_CALLS
            || self.last_fresh.is_some_and(|last| step > last + 1)
        {
            return Vec::new();
        }
        catalog
            .iter()
            .filter(|t| {
                let n = field(&t["function"], "name");
                self.allows(n) && (n != "read_page" || linked)
            })
            .cloned()
            .collect()
    }
    pub fn plan(&self, step: usize, calls: Vec<Call>, previous: Option<&V>) -> R<Vec<Call>> {
        self.check_time()?;
        if step >= self.rounds - 1 {
            return Err("本轮已达到工具调用上限".into());
        }
        if calls.len() > MAX_CALLS - self.attempts {
            return Err("超过本轮 24 次工具预算，未执行这批操作".into());
        }
        if self.sequence.active() && (calls.len() != 1 || !self.sequence.allows(&calls[0].name)) {
            return Err("每轮只能执行计划中的当前一步".into());
        }
        calls.into_iter().map(|c| c.resolve(previous)).collect()
    }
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
        if !self.sequence.allows(n) {
            return Some("步骤未通过计划检查，未执行。");
        }
        if (n == "plan_steps" || n.starts_with("mcp_"))
            && self.attempts > usize::from(step.is_some())
        {
            return Some("该请求需在新一轮单独提出。");
        }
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
            return Some("只读查询后的其他操作未执行。请单独说明下一步要做什么。");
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

    pub fn admit(&mut self, step: usize, n: &str, args: &V, files: &[V]) -> R<Decision> {
        self.check_time()?;
        // Count denials and cached answers too. A batch can contain multiple
        // tools in a single model round, each with its own position in the log.
        if self.attempts >= MAX_CALLS {
            return Err("已达到本轮 24 次工具执行预算，请核对已完成步骤".into());
        }
        self.attempts += 1;
        if let Some(reason) = self.blocked(n, Some(step)) {
            self.skipped.get_or_insert(reason);
            return Ok(Decision::Skip(reason));
        }
        let mut key = if n == "host_command" {
            format!("{n}:{}", field(args, "command").trim_matches(' '))
        } else {
            format!("{n}{args}")
        };
        if n == "request_script" {
            if let Some(file) = files.iter().rev().find(|v| v["name"] == args["name"]) {
                key.push_str(field(file, "sha256"));
            }
        }
        if let Some(r) = self.receipts.get(&key) {
            if let Some(kind) = self.command.last() {
                self.command = recovery::CommandState::Duplicate(kind);
                return Ok(Decision::Cached(
                    "与上次申请的命令相同，未重复执行。请说明原失败原因。".into(),
                ));
            }
            return Ok(Decision::Cached(r.clone()));
        }
        self.last_fresh = Some(step);
        self.external |= matches!(n, "read_page" | "search");
        if n == "read_file" {
            self.read_step = Some(step);
        }
        self.history_read |= n == "job_history" || n.starts_with("mcp_");

        Ok(Decision::Execute(key))
    }
    pub fn script_started(&mut self) {
        self.runs += 1;
    }
    pub fn accepted(&mut self, n: &str, auto: bool) {
        self.queued = matches!(n, "background" | "condition" | "device_schedule")
            || (n == "request_script" && !auto);
        self.goodbye = n == "goodbye";
    }
    pub fn remember(&mut self, key: String, result: &str) {
        // Also cache ambiguous failures. A timeout can follow a successful write.
        self.receipts.insert(key, result.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn save() -> Call {
        Call {
            id: "s".into(),
            name: "save_last_reply".into(),
            args: json!({"name":"a.txt"}),
        }
    }
    #[test]
    fn reserve_summary_and_validate_aliases_before_execution() -> R<()> {
        let p = Planner::new(&json!({"turn_steps":1}));
        let catalog = [
            json!({"function":{"name":"read_page"}}),
            json!({"function":{"name":"search"}}),
        ];
        assert_eq!(p.rounds(), 2);
        assert_eq!(p.offer(0, &catalog, false).len(), 1);
        assert_eq!(p.offer(0, &catalog, true).len(), 2);
        assert!(p.offer(1, &catalog, true).is_empty());
        assert!(p.plan(1, vec![save()], Some(&json!("x"))).is_err());
        assert!(p.plan(0, vec![save()], None).is_err());
        let batch = p.plan(0, vec![save()], Some(&json!("正文")))?;
        assert_eq!(batch[0].name, "save_file");
        assert_eq!(batch[0].args["content"], "正文");
        Ok(())
    }
    #[test]
    fn reject_over_budget_batch_and_expired_step() -> R<()> {
        let mut p = Planner::default();
        let key = match p.admit(0, "volume", &json!({"value":22}), &[])? {
            Decision::Execute(k) => k,
            _ => panic!("first call must execute"),
        };
        p.remember(key, "read-back timeout");
        assert!(
            matches!(p.admit(1,"volume",&json!({"value":22}),&[])?,Decision::Cached(r) if r=="read-back timeout")
        );
        assert!(p
            .plan(2, (0..23).map(|_| save()).collect(), Some(&json!("x")))
            .is_err());
        assert_eq!(p.position(), 2);
        p.deadline = Instant::now();
        assert!(p.admit(2, "volume", &json!({"value":23}), &[]).is_err());
        assert!(p.plan(2, vec![], None).is_err());
        assert_eq!(p.position(), 2);
        Ok(())
    }
}
