//! Foreground host command. A paired browser or a freshly verified owner grants a single immutable request, never a session.
mod outcome;
pub use outcome::{Kind, Outcome};

use super::*;
use std::{
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};
pub(super) struct Pending {
    view: V,
    rev: u64,
    until: Instant,
    reply: SyncSender<bool>,
}
const WAIT_HINT: &str = "等待主人核验命令，请说确认执行和六位码，或在网页处理";
pub fn enabled(c: &V, who: Who) -> bool {
    crate::tools::permissions::host(c, who)
}
struct Outbox {
    path: PathBuf,
    dir: fs::File,
}
impl Outbox {
    fn new(a: &App, ticket: &str) -> R<Self> {
        let path = a.files.canonicalize()?.join(format!(".host-{ticket}"));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let dir = fs::File::open(&path)?;
        Ok(Self { path, dir })
    }
    fn check(&self) -> R<()> {
        let old = self.dir.metadata()?;
        let now = self.path.symlink_metadata()?;
        if !now.is_dir() || (old.dev(), old.ino()) != (now.dev(), now.ino()) {
            return Err("命令输出目录已变更".into());
        }
        Ok(())
    }
    fn publish(&self, a: &App, chat: i64, d: &db::Store) -> R<Vec<V>> {
        self.check()?;
        let pending = outputs::collect(&self.path)?;
        if pending.is_empty() {
            return Ok(vec![]);
        }
        let names: Vec<_> = pending.iter().map(|(name, _)| name.clone()).collect();
        let receipts = outputs::publish(a, pending, |files| {
            d.tool_notice(chat, "主机命令输出", files).map(|_| ())
        })?;
        // Only clean copies already committed. Never recursively delete files
        // a host command may have moved here before failing or timing out.
        for (name, receipt) in names.iter().zip(&receipts) {
            if self.check().is_ok()
                && workspace::attachment(&self.path, name).is_ok_and(|b| {
                    workspace::binary_receipt(name, &b)["sha256"] == receipt["sha256"]
                })
            {
                let _ = fs::remove_file(self.path.join(name));
            }
        }
        Ok(receipts)
    }
}
impl Drop for Outbox {
    fn drop(&mut self) {
        if self.check().is_ok() {
            let _ = fs::remove_dir(&self.path);
        }
    }
}
pub fn summary(a: &App) -> V {
    a.access
        .host
        .lock()
        .unwrap()
        .as_ref()
        .filter(|p| p.until > Instant::now() && p.rev == a.sessions.current())
        .map(|p| p.view.clone())
        .unwrap_or_default()
}
pub fn decide(a: &App, x: &V) -> R<V> {
    let mut slot = a.access.host.lock().unwrap();
    let req = slot.as_ref().ok_or("当前没有待确认的命令")?;
    if req.rev != a.sessions.current()
        || req.until <= Instant::now()
        || x["ticket"] != req.view["ticket"]
        || x["command"] != req.view["command"]
    {
        return Err("命令已失效或发生变化".into());
    }
    req.reply
        .try_send(x["allow"] == true)
        .map_err(|_| "命令已取消")?;
    slot.take();
    Ok(json!({"ok":true}))
}
#[cfg(test)]
pub fn ask(a: &App, chat: i64, who: Who, command: &str, rev: u64) -> R<String> {
    run(a, chat, who, command, rev, None).model
}

pub fn run(
    a: &App,
    chat: i64,
    who: Who,
    command: &str,
    rev: u64,
    previous: Option<Kind>,
) -> Outcome {
    execute(a, chat, who, command, rev, previous).unwrap_or_else(Outcome::failure)
}

fn approval(reply: Result<bool, mpsc::RecvTimeoutError>) -> Result<(), Kind> {
    match reply {
        Ok(true) => Ok(()),
        Ok(false) => Err(Kind::Denied),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Kind::ApprovalTimeout),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Kind::Cancelled),
    }
}

fn execute(
    a: &App,
    chat: i64,
    who: Who,
    command: &str,
    rev: u64,
    previous: Option<Kind>,
) -> Result<Outcome, Kind> {
    let unreadable = |c: char| {
        c.is_control()
            || matches!(
                c,
                '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}'
            )
    };
    if command.trim().is_empty() || command.len() > 2048 || command.chars().any(unreadable) {
        return Err(Kind::InvalidCommand);
    }
    let version = a.access.host_version();
    let cancelled = || {
        a.access.host_version() != version
            || a.sessions.current() != rev
            || a.stop_service.load(SeqCst)
    };
    let check = || -> Result<V, Kind> {
        let d = a.db();
        let cfg = d.setting().map_err(|_| Kind::Unavailable)?;
        if chat <= 0
            || chat != d.active().map_err(|_| Kind::Unavailable)?
            || cancelled()
            || !enabled(&cfg, who)
        {
            return Err(Kind::Cancelled);
        }
        Ok(cfg)
    };
    let (reply, rx) = mpsc::sync_channel(1);
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| Kind::StartFailed)?;
    let ticket: String = bytes.iter().map(|v| format!("{v:02x}")).collect();
    let (until, grant) = {
        let _guard = a.dispatch.lock().unwrap();
        let cfg = check()?;
        let code =
            if cfg["engine"] == "classic" && cfg["identity"] != "open" && cfg["voice"] == true {
                bytes[..6]
                    .iter()
                    .map(|b| char::from(b'0' + b % 10))
                    .collect::<String>()
            } else {
                String::new()
            };
        let mut view = json!({"code":code,"ticket":ticket,"command":command,"dir":a.files,"uid":unsafe{libc::geteuid()},"who":who.label()});
        if let Some(kind) = previous {
            view["correction"] = json!(kind.summary());
        }
        let until = Instant::now() + PENDING;
        *a.access.host.lock().unwrap() = Some(Pending {
            view,
            rev,
            until,
            reply,
        });
        (until, a.access.approval_version())
    };
    if who == Who::Owner {
        announce(a, rev);
    }
    a.events.signal();
    let allowed = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
    {
        let mut slot = a.access.host.lock().unwrap();
        if slot.as_ref().is_some_and(|p| p.view["ticket"] == ticket) {
            slot.take();
        }
    }
    a.emit(Event::DismissHint(rev, WAIT_HINT));
    a.events.signal();
    approval(allowed)?;
    let outbox = Outbox::new(a, &ticket).map_err(|_| Kind::StartFailed)?;
    let mut child = {
        let _guard = a.dispatch.lock().unwrap();
        check()?;
        // Revocation can race an affirmative reply already in the channel.
        if a.access.approval_version() != grant {
            return Err(Kind::Cancelled);
        }
        if Instant::now() >= until {
            return Err(Kind::ApprovalTimeout);
        }
        if unsafe { libc::geteuid() } == 0 {
            return Err(Kind::Unavailable);
        }
        Command::new("/usr/bin/setpriv")
            .args(["--no-new-privs", "/bin/sh", "-c", command])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", std::env::var_os("HOME").unwrap_or_default())
            .env("LANG", "C.UTF-8")
            .env("HOTCAT_OUTPUT", &outbox.path)
            .current_dir(&a.files)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Kind::StartFailed)?
    };
    let stdout = drain(child.stdout.take().unwrap());
    let stderr = drain(child.stderr.take().unwrap());
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|_| Kind::Unknown)? {
            break status;
        }
        let interrupted = cancelled();
        if interrupted || Instant::now() > deadline {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            return Err(if interrupted {
                Kind::Interrupted
            } else {
                Kind::TimedOut
            });
        }
        thread::sleep(Duration::from_millis(50));
    };
    let read = |r: mpsc::Receiver<String>| {
        r.recv_timeout(Duration::from_secs(1))
            .unwrap_or_else(|_| "输出尚未关闭".into())
    };
    let stdout = read(stdout);
    let stderr = read(stderr);
    let _guard = a.dispatch.lock().unwrap();
    // An expired turn after spawn cannot imply "not executed".
    check().map_err(|_| Kind::Unknown)?;
    let files = if status.success() {
        outbox
            .publish(a, chat, &a.db())
            .map_err(|_| Kind::PublishFailed)?
    } else {
        Vec::new()
    };
    Ok(Outcome::completed(status, stdout, stderr, files))
}
fn drain(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (s, r) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.by_ref().take(8193).read_to_end(&mut bytes);
        let truncated = bytes.len() > 8192;
        bytes.truncate(8192);
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if truncated {
            text.push_str("…已截断")
        }
        let _ = s.send(text);
        // Limit what reaches the model, not what the child can write. Closing
        // the read end prematurely can give a healthy command SIGPIPE.
        if truncated {
            let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        }
    });
    r
}

pub fn announce(a: &App, rev: u64) {
    let v = summary(a);
    let code = field(&v, "code");
    if code.is_empty() {
        return;
    }
    let cmd = field(&v, "command");
    let info = if cmd.chars().count() <= 100 {
        format!("申请在主机执行命令，{cmd}。请核对网页原文。")
    } else {
        "命令较长，请先在网页检查全文。".into()
    };
    let digits = code.chars().map(|c| format!("{c}，")).collect::<String>();
    let correction = if v["correction"].is_string() {
        "上次命令未成功，请重新确认修正后的命令。"
    } else {
        ""
    };
    let _ = a.voice.say(
        rev,
        &format!("{correction}{info}同意请说确认执行，加上以下六位数字。验证码为，{digits}也可以说取消执行。"),
        "neutral",
        0,
    );
}
fn answer(text: &str, code: &str) -> Option<bool> {
    if code.len() != 6 {
        return None;
    }
    let clean: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && !"，。！？,.!?、：:".contains(*c))
        .map(|c| match c {
            '零' | '〇' => '0',
            '一' | '幺' => '1',
            '二' | '两' => '2',
            '三' => '3',
            '四' => '4',
            '五' => '5',
            '六' => '6',
            '七' => '7',
            '八' => '8',
            '九' => '9',
            _ => c,
        })
        .collect();
    if clean == "取消执行" {
        Some(false)
    } else if clean == format!("确认执行{code}") {
        Some(true)
    } else {
        None
    }
}
pub fn voice(a: &App, who: Who, text: &str) -> bool {
    let mut view = summary(a);
    if view.is_null() {
        return false;
    }
    if who == Who::Owner {
        if let Some(allow) = answer(text, field(&view, "code")) {
            view["allow"] = json!(allow);
            let _ = decide(a, &view);
            return true;
        }
    }
    let slot = a.access.host.lock().unwrap();
    if slot
        .as_ref()
        .is_some_and(|p| p.view["ticket"] == view["ticket"])
    {
        a.error(WAIT_HINT);
    }
    true
}

#[test]
fn oversized_command_output_does_not_close_the_pipe_early() -> R<()> {
    use std::io::Write;
    let (reader, mut writer) = std::os::unix::net::UnixStream::pair()?;
    writer.set_write_timeout(Some(Duration::from_secs(3)))?;
    let result = drain(reader);
    writer.write_all(&vec![b'x'; 512 * 1024])?;
    drop(writer);
    let text = result.recv_timeout(Duration::from_secs(3))?;
    assert_eq!(text, "x".repeat(8192) + "…已截断");
    Ok(())
}

#[test]
fn approval_distinguishes_refusal_expiry_and_cancellation() {
    use mpsc::RecvTimeoutError::{Disconnected, Timeout};
    assert_eq!(approval(Ok(true)), Ok(()));
    assert_eq!(approval(Ok(false)), Err(Kind::Denied));
    assert_eq!(approval(Err(Timeout)), Err(Kind::ApprovalTimeout));
    assert_eq!(approval(Err(Disconnected)), Err(Kind::Cancelled));
}

#[test]
fn invalid_commands_never_reach_approval() -> R<()> {
    let store = db::Store::open(":memory:".as_ref())?;
    let app = App::new(store, PathBuf::new(), mpsc::sync_channel(1).0);
    for cmd in [" ", "one\ntwo", "print\u{202e}hidden", &"x".repeat(2049)] {
        let result = run(&app, 0, Who::Admin, cmd, app.sessions.current(), None);
        assert_eq!(result.kind, Kind::InvalidCommand);
        assert_eq!(result.model.unwrap_err().to_string(), result.kind.reason());
        assert!(summary(&app).is_null());
    }
    Ok(())
}

#[test]
fn verbal_confirmation_requires_full_exact_answer() {
    assert_eq!(answer("确认执行，零幺二三四五。", "012345"), Some(true));
    for t in [
        "好",
        "确认执行",
        "不要确认执行012345",
        "确认执行012346",
        "确认执行012345然后删文件",
    ] {
        assert_eq!(answer(t, "012345"), None)
    }
}
