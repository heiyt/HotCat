//! Only local execution evidence enters the ledger. Model transcripts and cached
//! responses are deliberately separate, so neither can invent another effect.
use super::*;
use db::ToolState::{self, *};
use tools::registry::Effect::{self, *};

pub(super) struct Receipt {
    pub effect: Effect,
    pub state: ToolState,
    pub reason: Option<&'static str>,
    external_query: bool,
    target: String,
    summary: String,
}

impl Receipt {
    pub fn from_result(
        name: &str,
        effect: Effect,
        args: &V,
        result: &R<String>,
        auto: bool,
        host: Option<terminal::host::Kind>,
    ) -> Self {
        let payload = result.as_ref().map(String::as_str).unwrap_or_default();
        let (state, reason) = match effect {
            Host => match host {
                Some(k) if k == terminal::host::Kind::Success && result.is_ok() => (Complete, None),
                Some(
                    k @ (terminal::host::Kind::Interrupted
                    | terminal::host::Kind::TimedOut
                    | terminal::host::Kind::Unknown
                    | terminal::host::Kind::PublishFailed),
                ) => (Unverified, Some(k.reason())),
                Some(k) => (Failed, Some(k.reason())),
                None => (Failed, Some("主机命令不可用")),
            },
            _ if result.is_err() => (Failed, None),
            Script if !auto => (Pending, None),
            Script if !serde_json::from_str::<V>(payload).is_ok_and(|v| v["ok"] == true) => {
                (Failed, Some("工作区脚本未成功完成"))
            }
            _ => (Complete, None),
        };
        let plan = (effect == Plan && state == Complete)
            .then(|| serde_json::from_str::<V>(payload).ok())
            .flatten();
        let target = match &plan {
            Some(v) => field(v, "kind"),
            None => field(args, "name"),
        }
        .to_owned();
        let error = result
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default();
        let summary = match (effect, state) {
            (Write, Complete) => format!("已保存《{target}》"),
            (Write, _) => format!("文件未保存《{target}》 · {error}"),
            (Host, _) => String::new(), // The command recovery policy owns this summary.
            (Script, Pending) => "脚本待确认，尚未运行".into(),
            (Script, Complete) => "工作区脚本已完成".into(),
            (Script, _) => "工作区脚本未成功完成".into(),
            (Query, Complete) => format!("{name} 查询完成"),
            (Memory, Failed) => "没有收到长期记忆写入成功的回执，请在记忆页核对".into(),
            (_, Failed) => format!("{name} · 工具未完成：{error}"),
            (Memory, _) if name == "remember" => "已保存记忆".into(),
            (Memory, _) => "已更正记忆".into(),
            (FileChange, _) if name == "trash_file" => "已移入回收区".into(),
            (FileChange, _) => "已重命名".into(),
            (Device | JobChange, _) => payload.into(),
            (Plan, _) => {
                let v = plan.unwrap_or_default();
                format!(
                    "已登记{target}《{}》，{}",
                    field(&v, "title"),
                    field(&v, "time")
                )
            }
            _ => String::new(),
        };
        Self {
            effect,
            state,
            reason,
            external_query: name.starts_with("mcp_"),
            target,
            summary,
        }
    }
}

#[derive(Default)]
pub(super) struct Ledger(Vec<Receipt>);

impl Ledger {
    pub fn record(&mut self, receipt: Receipt) {
        // A later successful retry can resolve a failure only for that same target.
        if matches!(receipt.effect, Write | Script) && receipt.state == Complete {
            self.0.retain(|r| {
                !(r.effect == receipt.effect && r.state == Failed && r.target == receipt.target)
            });
        }
        self.0.push(receipt);
    }

    pub fn failed_write(&self, name: &str) -> bool {
        self.0
            .iter()
            .any(|r| r.effect == Write && r.state == Failed && r.target == name)
    }

    pub fn has(&self, effect: Effect, state: ToolState) -> bool {
        self.0
            .iter()
            .any(|r| r.effect == effect && r.state == state)
    }

    pub fn host_problem(&self) -> Option<db::JobOutcome> {
        let latest = self.0.iter().rev().find(|r| r.effect == Host)?;
        if latest.state == Unverified {
            return Some(db::JobOutcome::Unverified);
        }
        (latest.state != Complete).then(|| {
            if self
                .0
                .iter()
                .any(|r| r.state == Complete && !matches!(r.effect, Query | Goodbye | Host))
            {
                db::JobOutcome::Partial
            } else {
                db::JobOutcome::Failed
            }
        })
    }

    pub fn confirmed(&self) -> String {
        self.0
            .iter()
            .filter(|r| r.state == Complete && r.effect != Query && !r.summary.is_empty())
            .map(|r| r.summary.as_str())
            .collect::<Vec<_>>()
            .join("。")
    }

    pub fn verify_claim(&self, effect: Effect, text: &str) -> String {
        let summary = self.confirmed();
        let matches = self.0.iter().any(|r| {
            r.state == Complete
                && r.effect == effect
                && (effect != Plan
                    || !(text.contains("提醒") || text.contains("闹钟"))
                    || r.target == "提醒")
        });
        if matches {
            return summary;
        }
        let reason = match effect {
            Script if self.has(Script, Pending) => "脚本待确认，尚未运行。",
            Plan => "没有收到对应的提醒或任务创建成功回执，请在任务页核对。",
            Write => "没有收到文件保存成功的回执，请在工作区核对。",
            Device => "没有收到设备调节成功的回执。",
            _ => "没有收到该操作成功的回执。",
        };
        if summary.is_empty() {
            reason.into()
        } else {
            format!("{summary}。{reason}")
        }
    }

    pub fn changes(&self) -> bool {
        self.0.iter().any(|r| !matches!(r.effect, Query | Goodbye))
    }

    // A successful lookup is not evidence of a successful mutation.
    pub fn problem(&self, job: bool) -> Option<(db::JobOutcome, String)> {
        let changes = self.changes();
        let relevant = |r: &&Receipt| {
            if changes {
                !matches!(r.effect, Query | Goodbye | Host)
            } else {
                (job || r.external_query) && r.effect == Query
            }
        };
        let mut items = self.0.iter().filter(relevant);
        if !items.clone().any(|r| r.state == Failed) {
            return None;
        }
        let partial = items.any(|r| r.state == Complete);
        let detail = self
            .0
            .iter()
            .filter(relevant)
            .filter(|r| !r.summary.is_empty())
            .map(|r| r.summary.as_str())
            .collect::<Vec<_>>()
            .join("。");
        Some(if partial {
            (db::JobOutcome::Partial, format!("部分完成。{detail}"))
        } else {
            (db::JobOutcome::Failed, detail)
        })
    }
}
