//! The model can query a fixed set of facts or request a review. Only the
//! interactive CLI can launch an approved snapshot in a separate sandbox.
use super::*;
use std::time::Instant;

pub mod sandbox;
const PENDING: Duration = Duration::from_secs(180);

pub fn query(topic: &str) -> R<String> {
    use std::process::Command;
    // Never pass model-provided strings as paths, arguments, or shell input.
    let (program, args): (&str, &[&str]) = match topic {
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
    };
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
pub struct Review {
    ticket: String,
    chat: i64,
    who: Who,
    name: String,
    digest: String,
    started: Instant,
    stage: Stage,
}
impl Review {
    fn active(&self) -> bool {
        matches!(self.stage, Stage::Pending | Stage::Running) && self.started.elapsed() < PENDING
    }
    fn description(&self) -> &'static str {
        match self.stage {
            Stage::Pending | Stage::Running if !self.active() => "申请已过期，请重新申请",
            Stage::Pending => {
                "尚未运行。请在三分钟内通过主机终端或 SSH 执行 hotcat review 核对并确认。"
            }
            Stage::Running => "终端已领取，等待执行结果",
            Stage::Rejected => "已拒绝，未运行",
            Stage::Success => "已在受限环境运行成功，输出仅显示在确认终端",
            Stage::Failed => "脚本运行失败，详情仅显示在确认终端",
        }
    }
}

pub fn enabled(c: &V, who: Who) -> bool {
    c["scripts"] == true && tools::can_create(c, who)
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

pub fn request(a: &App, chat: i64, who: Who, name: &str) -> R<String> {
    let _guard = a.dispatch.lock().unwrap();
    let (cfg, active) = {
        let d = a.db();
        (d.setting()?, d.active()?)
    };
    if !enabled(&cfg, who) || chat <= 0 || chat != active {
        return Err("当前聊天或权限不允许申请脚本".into());
    }
    let mut slot = a.review.lock().unwrap();
    if slot.as_ref().is_some_and(Review::active) {
        return Err("已有待处理脚本，请先在终端处理".into());
    }
    let (_, digest) = snapshot(a, name)
        .map_err(|_| "请检查工作区脚本，须为非空且不超过 16 KiB 的普通 .py 文本文件")?;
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
    };
    let status = entry.description();
    *slot = Some(entry);
    Ok(status.into())
}
pub fn status(a: &App, chat: i64, who: Who) -> String {
    let slot = a.review.lock().unwrap();
    slot.as_ref()
        .filter(|r| r.chat == chat && r.who == who)
        .map_or("本次聊天没有脚本申请", Review::description)
        .into()
}

// Called only by the local endpoint. No subprocess is started by the HTTP service.
pub fn local(a: &App, x: &V) -> R<V> {
    let _guard = a.dispatch.lock().unwrap();
    let (cfg, chat) = {
        let d = a.db();
        (d.setting()?, d.active()?)
    };
    let mut slot = a.review.lock().unwrap();
    let req = slot.as_mut().ok_or("暂无待确认脚本")?;
    let op = field(x, "op");
    if op != "script_preview" && req.ticket != field(x, "ticket") {
        return Err("申请已变化，请重新查看".into());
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
        a.live.lock().unwrap().notice = req.description().into();
        return Ok(json!({"ok":true}));
    }
    if req.stage != Stage::Pending || !enabled(&cfg, req.who) || req.chat != chat {
        return Err("申请已失效或已被领取".into());
    }
    if op == "script_reject" {
        req.stage = Stage::Rejected;
        a.live.lock().unwrap().notice = req.description().into();
        return Ok(json!({"ok":true}));
    }
    let (body, digest) = snapshot(a, &req.name).inspect_err(|_| req.stage = Stage::Rejected)?;
    if digest != req.digest {
        req.stage = Stage::Rejected;
        return Err("文件内容已变化，原申请作废".into());
    }
    match op {
        "script_preview" => Ok(
            json!({"ticket":req.ticket,"name":req.name,"digest":digest,"source":body,"who":req.who.label()}),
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
    };
    assert!(!r.active());
    assert!(r.description().contains("过期"));
}
