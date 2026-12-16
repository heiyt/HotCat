mod api;
mod board;
mod conditions;
mod db;
mod dialog;
mod identity;
mod mobile;
mod providers;
mod scheduler;
mod sources;
mod system;
mod terminal;
mod tools;
mod voice;
mod workspace;
use identity::Who;
use providers::field;
use serde_json::{json, Value as V};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
type R<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Default, serde::Serialize)]
struct Live {
    turn: u64,
    #[serde(skip)]
    text_reply: Option<i64>,
    busy: bool,
    draft: String,
    error: String,
    who: String,
    ready: bool,
    active: bool,
    phase: Option<voice::Phase>,
    speaking: bool,
    mouth: u32,
    emotion: String,
    strength: u8,
    audio_error: String,
    notice: String,
    board: String,
    #[serde(skip)]
    board_online: Option<bool>,
    telemetry: V,
    enrolling: bool,
}
struct App {
    store: Mutex<db::Store>,
    live: Mutex<Live>,
    dispatch: Mutex<()>,
    files: PathBuf,
    file_lock: Mutex<()>,
    review: Mutex<Option<terminal::Review>>,
    guest: Mutex<dialog::GuestSession>,
    chat_epoch: AtomicU64,
    rev: AtomicU64,
    settings: AtomicU64,
    inflight: AtomicUsize,
    stop_service: AtomicBool,
    audio: SyncSender<voice::Control>,
    tts: SyncSender<voice::Speech>,
    unsaid: AtomicUsize,
}
impl App {
    fn new(
        store: db::Store,
        files: PathBuf,
        audio: SyncSender<voice::Control>,
        tts: SyncSender<voice::Speech>,
    ) -> Self {
        App {
            store: Mutex::new(store),
            files,
            file_lock: Default::default(),
            review: Default::default(),
            guest: Default::default(),
            chat_epoch: Default::default(),
            live: Default::default(),
            dispatch: Default::default(),
            rev: AtomicU64::new(1),
            settings: AtomicU64::new(1),
            inflight: Default::default(),
            stop_service: Default::default(),
            audio,
            tts,
            unsaid: Default::default(),
        }
    }
    fn db(&self) -> std::sync::MutexGuard<'_, db::Store> {
        self.store.lock().unwrap()
    }
    fn stop(&self) -> u64 {
        let rev = self.rev.fetch_add(1, SeqCst) + 1;
        let mut l = self.live.lock().unwrap();
        l.turn = rev;
        l.text_reply = None;
        l.busy = false;
        l.draft.clear();
        rev
    }
    // Called under dispatch when the active chat or identity policy changes.
    fn reset_chat(&self) {
        self.review.lock().unwrap().take();
        self.chat_epoch.fetch_add(1, SeqCst);
        self.stop();
        self.guest.lock().unwrap().clear();
    }
    fn say(&self, rev: u64, text: &str, mood: &str, strength: u8) -> R<()> {
        let spoken = text.replace("**", "");
        for part in spoken.trim().chars().collect::<Vec<_>>().chunks(120) {
            self.queue(voice::Speech {
                rev,
                text: part.iter().collect(),
                mood: mood.into(),
                strength,
            })?;
        }
        Ok(())
    }
    fn finish(&self, rev: u64) -> R<()> {
        self.queue(voice::Speech {
            rev,
            text: String::new(),
            mood: String::new(),
            strength: 0,
        })
    }
    fn queue(&self, s: voice::Speech) -> R<()> {
        self.unsaid.fetch_add(1, SeqCst);
        if self.tts.try_send(s).is_err() {
            self.unsaid.fetch_sub(1, SeqCst);
            return Err("朗读队列已满".into());
        }
        Ok(())
    }
    fn notice(&self, s: &str) {
        let mut l = self.live.lock().unwrap();
        l.notice = if s.chars().count() > 80 {
            format!("{}…", s.chars().take(79).collect::<String>())
        } else {
            s.into()
        };
        let rev = self.rev.load(SeqCst);
        let speak = l.ready && !l.active && !l.busy && !l.speaking;
        drop(l);
        if speak
            && self.db().setting().is_ok_and(|c| {
                c["engine"] != "seeduplex"
                    && c["notify"] == true
                    && !field(&c, "tts_key").is_empty()
            })
        {
            let _ = self.say(rev, s, "curious", 35);
        }
    }
    fn error(&self, e: impl ToString) {
        self.live.lock().unwrap().error = e.to_string()
    }
}
fn private_dir(p: &std::path::Path) -> R<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(p)?;
    if !p.symlink_metadata()?.is_dir() {
        return Err("数据目录不可为链接".into());
    }
    if p.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err("请使用权限为 700 的独立数据目录".into());
    }
    Ok(())
}
fn main() -> R<()> {
    let root = if let Some(p) = std::env::var_os("HOTCAT_HOME") {
        PathBuf::from(p)
    } else {
        PathBuf::from(std::env::var_os("HOME").ok_or("需要 HOME")?).join(".local/share/hotcat")
    };
    let addr = format!(
        "127.0.0.1:{}",
        std::env::var("HOTCAT_PORT")
            .unwrap_or("8732".into())
            .parse::<u16>()?
    );
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.first().is_some_and(|x| x != "serve") {
        return api::cli(&root, &addr, &args);
    }
    let server = tiny_http::Server::http(&addr)?;
    // SQLite, model features and the access token must stay local to this user.
    unsafe {
        libc::umask(0o077);
    }
    private_dir(&root)?;
    let files = root.join("files");
    private_dir(&files)?;
    let store = db::Store::open(&root.join("hotcat.db"))?;
    let token_path = root.join("access.key");
    let token = if token_path.exists() {
        fs::read_to_string(&token_path)?
    } else {
        let mut b = [0; 32];
        getrandom::getrandom(&mut b).map_err(|_| "随机数不可用")?;
        let s = b.iter().map(|v| format!("{v:02x}")).collect::<String>();
        fs::write(&token_path, &s)?;
        s
    };
    if token.len() != 64 {
        return Err("本机访问令牌无效".into());
    }
    let (audio, control) = mpsc::sync_channel(16);
    let (tts, speech) = mpsc::sync_channel(48);
    let a = Arc::new(App::new(store, files, audio, tts));
    let quit = a.clone();
    ctrlc::set_handler(move || quit.stop_service.store(true, SeqCst))?;
    voice::spawn(a.clone(), control, speech);
    let board = board::spawn(a.clone());
    scheduler::spawn(a.clone());
    println!(
        "HotCat {} · http://{addr} · hotcat url 获取登录链接",
        env!("CARGO_PKG_VERSION")
    );
    let result = api::serve(a.clone(), server, &token, &addr);
    a.stop_service.store(true, SeqCst);
    board.thread().unpark();
    board.join().map_err(|_| "控制板线程异常退出")?;
    result
}
