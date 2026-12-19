//! One active sandbox at a time. Only approved snapshots or explicit automatic mode can run.
mod execution;
pub mod host;
pub mod outputs;
use super::*;
pub use execution::{automatic, summary, web};
use std::time::Instant;

pub mod sandbox;
const PENDING: Duration = Duration::from_secs(180);

// Each class of grant has its own generation. Restoring a permission never
// resurrects an earlier approval. Child modules alone can touch the slots.
#[derive(Default)]
pub struct Access {
    review: Mutex<Option<Review>>,
    host: Mutex<Option<host::Pending>>,
    runner: Mutex<()>,
    host_generation: AtomicU64,
    scripts: AtomicU64,
    owner: AtomicU64,
}
impl Access {
    pub fn cancel_command(&self) {
        self.host.lock().unwrap().take();
    }
    pub fn cancel_review(&self) {
        self.review.lock().unwrap().take();
    }
    pub fn revoke(&self, host: bool, scripts: bool, owner: bool) {
        if host {
            self.host_generation.fetch_add(1, SeqCst);
        }
        if owner {
            self.owner.fetch_add(1, SeqCst);
        }
        if host || owner {
            // The displayed challenge can also be answered by voice.
            self.cancel_command();
        }
        if scripts {
            self.scripts.fetch_add(1, SeqCst);
        }
        if scripts || owner {
            let mut slot = self.review.lock().unwrap();
            if scripts || slot.as_ref().is_some_and(|r| r.who == Who::Owner) {
                slot.take();
            }
        }
    }
    fn host_version(&self) -> u64 {
        self.host_generation.load(SeqCst)
    }
    // Before spawn the approval is also bound to the identity that could
    // answer the challenge. Already running commands use host_version.
    fn approval_version(&self) -> (u64, u64) {
        (self.host_version(), self.owner.load(SeqCst))
    }
    fn script_version(&self, who: Who) -> (u64, Option<u64>) {
        (
            self.scripts.load(SeqCst),
            (who == Who::Owner).then(|| self.owner.load(SeqCst)),
        )
    }
}

#[test]
fn revoked_challenge_cannot_launch_after_approval() {
    let grants = Access::default();
    let before = grants.approval_version();
    let running = grants.host_version();
    let admin = grants.script_version(Who::Admin);
    let owner = grants.script_version(Who::Owner);
    grants.revoke(false, false, true);
    assert_ne!(grants.approval_version(), before);
    assert_eq!(grants.host_version(), running);
    assert_eq!(grants.script_version(Who::Admin), admin);
    assert_ne!(grants.script_version(Who::Owner), owner);
    let next = grants.approval_version();
    grants.revoke(false, true, false);
    assert_ne!(grants.script_version(Who::Admin), admin);
    assert_eq!(grants.approval_version(), next);
    grants.revoke(true, false, false);
    assert_ne!(grants.approval_version(), next);
    assert_ne!(grants.host_version(), running);
}

pub const TOPICS: [&str; 7] = [
    "disk", "memory", "system", "uptime", "clock", "cpu", "python",
];
// Discovery and execution share exactly the same whitelist.
pub fn query_command(topic: &str) -> R<(&'static str, &'static [&'static str])> {
    Ok(match topic {
        "disk" => (
            "/usr/bin/df",
            &["-h", "--output=size,used,avail,pcent", "/"],
        ),
        "memory" => ("/usr/bin/free", &["-h"]),
        "system" => ("/usr/bin/uname", &["-srm"]),
        "uptime" => ("/usr/bin/uptime", &["-p"]),
        "cpu" => ("/usr/bin/nproc", &[]),
        "clock" => ("/usr/bin/date", &["-Is"]),
        "python" => ("/usr/bin/python3", &["-I", "-S", "--version"]),
        _ => return Err("没有开放这项终端查询".into()),
    })
}
pub fn query(topic: &str) -> R<String> {
    use std::process::Command;
    let (program, args) = query_command(topic)?;
    let out = system::run_command(Command::new(program).env_clear().args(args))?;
    if !out.status.success() {
        return Err("终端查询失败，请检查本机是否支持对应程序和参数".into());
    }
    let text = String::from_utf8(out.stdout)?;
    Ok(json!({"query":topic,"output":text.trim()}).to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Pending,
    Running,
    Rejected,
    Success,
    Failed,
}
struct Review {
    ticket: String,
    chat: i64,
    who: Who,
    name: String,
    digest: String,
    started: Instant,
    stage: Stage,
    result: Option<V>,
}
impl Review {
    fn active(&self) -> bool {
        matches!(self.stage, Stage::Pending | Stage::Running) && self.started.elapsed() < PENDING
    }
    fn description(&self) -> &'static str {
        match self.stage {
            Stage::Pending | Stage::Running if !self.active() => "申请已过期，请重新申请",
            Stage::Pending => {
                "尚未运行。请在三分钟内通过网页聊天页或终端 hotcat review 核对并确认。"
            }
            Stage::Running => "正在隔离运行",
            Stage::Rejected => "已拒绝，未运行",
            Stage::Success => "隔离运行成功",
            Stage::Failed => "脚本运行失败",
        }
    }
}

pub fn enabled(c: &V, who: Who) -> bool {
    tools::permissions::script(c, who)
}
fn snapshot(a: &App, name: &str) -> R<(String, String)> {
    if !name.ends_with(".py") {
        return Err("仅接受热猫工作区内的 .py 文件".into());
    }
    let _lock = a.file_lock.lock().unwrap();
    let body = workspace::read(&a.files, name)?;
    if body.trim().is_empty() || body.len() > 16384 {
        return Err("仅接受非空、最多 16 KiB 的 Python 脚本".into());
    }
    let hash = workspace::receipt(name, &body);
    Ok((body, field(&hash, "sha256").into()))
}

#[cfg(test)]
pub fn request(a: &App, chat: i64, who: Who, name: &str) -> R<String> {
    request_checked(a, chat, who, name, None, a.sessions.current())
}

pub fn request_checked(
    a: &App,
    chat: i64,
    who: Who,
    name: &str,
    expected_digest: Option<&str>,
    rev: u64,
) -> R<String> {
    let _guard = a.dispatch.lock().unwrap();
    let (cfg, active) = {
        let d = a.db();
        (d.setting()?, d.active()?)
    };
    if a.sessions.current() != rev || !enabled(&cfg, who) || chat <= 0 || chat != active {
        return Err("当前聊天或权限不允许申请脚本".into());
    }
    let mut slot = a.access.review.lock().unwrap();
    if slot.as_ref().is_some_and(Review::active) {
        return Err("已有待处理脚本，请先处理".into());
    }
    let (_, digest) = snapshot(a, name)
        .map_err(|_| "请检查工作区脚本，须为非空且不超过 16 KiB 的普通 .py 文本文件")?;
    if expected_digest.is_some_and(|hash| hash != digest) {
        return Err("本轮创建的脚本已变化，未提交执行申请".into());
    }
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| "随机数不可用")?;
    let ticket = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let entry = Review {
        ticket,
        chat,
        who,
        name: name.into(),
        digest,
        started: Instant::now(),
        stage: Stage::Pending,
        result: None,
    };
    let status = entry.description();
    *slot = Some(entry);
    Ok(status.into())
}
pub fn status(a: &App, chat: i64, who: Who) -> String {
    let slot = a.access.review.lock().unwrap();
    slot.as_ref()
        .filter(|r| r.chat == chat && r.who == who)
        .map_or("本次聊天没有脚本申请", Review::description)
        .into()
}

// Revalidate the single-use ticket, current permissions and file digest under dispatch.
pub fn local(a: &App, x: &V) -> R<V> {
    let _guard = a.dispatch.lock().unwrap();
    let d = a.db();
    let (cfg, chat) = (d.setting()?, d.active()?);
    let mut slot = a.access.review.lock().unwrap();
    let req = slot.as_mut().ok_or("暂无待确认脚本")?;
    let op = field(x, "op");
    if op != "script_preview" && req.ticket != field(x, "ticket") {
        return Err("申请已变化，请重新查看".into());
    }
    if op == "script_result" {
        return Ok(req.result.clone().unwrap_or(V::Null));
    }
    if !req.active() {
        return Err("申请已过期或已处理".into());
    }
    if op == "script_done" && req.stage == Stage::Running {
        req.stage = if x["success"] == true {
            Stage::Success
        } else {
            Stage::Failed
        };
        a.emit(Event::Notice(req.description().into()));
        return Ok(json!({"ok":true}));
    }
    if req.stage != Stage::Pending || !enabled(&cfg, req.who) || req.chat != chat {
        return Err("申请已失效或已被领取".into());
    }
    if op == "script_reject" {
        req.stage = Stage::Rejected;
        let audit = d.begin_tool(chat, 0, req.who, "script_reject")?;
        d.finish_tool(audit, true)?;
        a.emit(Event::Notice(req.description().into()));
        return Ok(json!({"ok":true}));
    }
    let (body, digest) = snapshot(a, &req.name).inspect_err(|_| req.stage = Stage::Rejected)?;
    if digest != req.digest {
        req.stage = Stage::Rejected;
        return Err("文件内容已变化，原申请作废".into());
    }
    match op {
        "script_preview" => Ok(
            json!({"ticket":req.ticket,"name":req.name,"digest":digest,"source":body,"who":req.who.label(),
                "workspace_input":tools::permissions::workspace_input(&cfg,req.who)}),
        ),
        "script_claim" if field(x, "digest") == digest => {
            req.stage = Stage::Running;
            Ok(json!({"ok":true}))
        }
        _ => Err("脚本摘要不符或操作无效".into()),
    }
}

#[test]
fn abandoned_reviews_expire() {
    let r = Review {
        ticket: "old".into(),
        chat: 1,
        who: Who::Admin,
        name: "check.py".into(),
        digest: String::new(),
        started: Instant::now() - PENDING,
        stage: Stage::Pending,
        result: None,
    };
    assert!(!r.active());
    assert!(r.description().contains("过期"));
}
