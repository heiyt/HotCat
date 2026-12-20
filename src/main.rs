mod agent;
mod api;
mod behavior;
mod board;
mod clock;
mod conditions;
mod coordination;
use coordination::{Event, Lane};
mod db;
mod dialog;
mod events;
mod identity;
mod mcp;
mod mobile;
mod providers;
mod scheduler;
mod session;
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
    flow: coordination::Flow,
    #[serde(skip)]
    tone: coordination::Tone,
    turn: u64,
    error: String,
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
    store: Arc<Mutex<db::Store>>,
    live: Arc<Mutex<Live>>,
    events: Arc<events::Bus>,
    dispatch: Mutex<()>,
    files: PathBuf,
    file_lock: Mutex<()>,
    access: terminal::Access,
    sessions: session::Manager,
    voice: Arc<voice::Runtime>,
    behavior: behavior::Manager,
    board: Arc<board::Manager>,
    capabilities: Arc<system::capabilities::Registry>,
    controls: tools::devices::Controls,
    started: std::time::Instant,
    model: Arc<providers::ModelClient>,
    inflight: AtomicUsize,
    stop_service: Arc<AtomicBool>,
}
impl App {
    fn new(store: db::Store, files: PathBuf, audio: SyncSender<voice::Control>) -> Self {
        let live = Arc::default();
        let events = Arc::default();
        let sessions = session::Manager::default();
        let store = Arc::new(Mutex::new(store));
        let stop_service = Arc::new(AtomicBool::new(false));
        let model = Arc::new(providers::ModelClient::default());
        let voice = Arc::new(voice::Runtime::new(
            model.clone(),
            audio,
            sessions.observe(),
            db::SpeechSettings::new(store.clone()),
            stop_service.clone(),
        ));
        App {
            behavior: behavior::Manager::new(Arc::clone(&live), Arc::clone(&events)),
            voice,
            sessions,
            live,
            events,
            store,
            files,
            file_lock: Default::default(),
            access: Default::default(),
            dispatch: Default::default(),
            board: Default::default(),
            capabilities: Default::default(),
            controls: Default::default(),
            started: std::time::Instant::now(),
            model,
            inflight: Default::default(),
            stop_service,
        }
    }
    fn db(&self) -> events::StoreGuard<'_> {
        events::StoreGuard::new(self.store.lock().unwrap(), &self.events)
    }
    // Cross-domain side effects run under dispatch. No session state lock
    // is held while revoking approval or dropping queued audio.
    fn stop(&self) -> u64 {
        self.advance(None, None)
    }
    fn advance(&self, ticket: Option<u64>, start: Option<(Who, bool)>) -> u64 {
        if start.is_some_and(|(who, _)| !who.personal()) {
            self.emit(Event::ForgetTone);
        }
        self.access.cancel_command();
        let rev = self.sessions.advance(ticket, start);
        self.voice.cancel(&self.behavior);
        self.emit(Event::Advance(rev, start.map(|(_, voice)| voice)));
        rev
    }
    fn stop_voice(&self) -> u64 {
        if self.sessions.text_active() {
            self.sessions.current()
        } else {
            self.stop()
        }
    }
    fn invalidate_capture(&self) {
        self.voice.reload(&self.live);
        self.sessions.invalidate_voice();
        self.stop_voice();
        self.emit(Event::AudioReset(String::new()));
    }
    fn reset_chat(&self) {
        self.emit(Event::ForgetTone);
        self.access.cancel_review();
        self.sessions.invalidate_voice();
        self.stop();
        self.sessions.forget_results();
    }
    fn error(&self, e: impl ToString) {
        self.emit(Event::Error(e.to_string()));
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
// A dying instance may have released its TCP listener just before flock.
// Never touch SQLite until the kernel has granted this process exclusive access.
fn lock_data_dir(root: &std::path::Path) -> R<fs::File> {
    let directory = fs::File::open(root)?;
    let mut backoff = [50, 100, 200, 400].into_iter();
    loop {
        match directory.try_lock() {
            Ok(()) => return Ok(directory),
            Err(fs::TryLockError::WouldBlock) => {
                let Some(ms) = backoff.next() else {
                    return Err("无法独占数据目录，请确认没有另一个热猫服务".into());
                };
                eprintln!("数据目录占用，{ms} 毫秒后重试");
                thread::sleep(Duration::from_millis(ms));
            }
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

#[test]
fn startup_waits_for_the_previous_directory_owner() -> R<()> {
    let path = workspace::test_root("pending-lock");
    let first = lock_data_dir(&path)?;
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        drop(first);
    });
    let second = lock_data_dir(&path)?;
    release.join().unwrap();
    assert!(matches!(
        fs::File::open(&path)?.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(second);
    fs::remove_dir(path)?;
    Ok(())
}

fn main() -> R<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|v| v == "--audio-worker")
    {
        return voice::worker::serve();
    }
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
    clock::wait_at_start();
    let server = api::listen(&addr)?;
    // SQLite, model features and the access token must stay local to this user.
    unsafe {
        libc::umask(0o077);
    }
    private_dir(&root)?;
    // Keep a second port or a stale service from running restart recovery
    // against the live scheduler. Linux releases flock on process exit.
    let _directory_lock = lock_data_dir(&root)?;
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
    let a = Arc::new(App::new(store, files, audio));
    let quit = a.stop_service.clone();
    ctrlc::set_handler(move || quit.store(true, SeqCst))?;
    let capture = voice::spawn(a.clone(), control);
    a.board.configure(field(&a.db().setting()?, "serial"));
    let board = a
        .board
        .clone()
        .spawn(a.live.clone(), a.stop_service.clone(), a.events.clone());
    a.capabilities
        .clone()
        .spawn(a.stop_service.clone(), a.events.clone());
    scheduler::spawn(a.clone());
    println!(
        "HotCat {} · http://{addr} · hotcat url 获取登录链接",
        env!("CARGO_PKG_VERSION")
    );
    let result = api::serve(a.clone(), server, &token, &addr);
    a.stop_service.store(true, SeqCst);
    a.voice.interrupt_device();
    a.voice.wake(&a.live);
    board.thread().unpark();
    // Bound service shutdown even if opening or closing PCM is stuck.
    let deadline = std::time::Instant::now() + Duration::from_millis(3000);
    while !capture.is_finished() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if capture.is_finished() {
        capture.join().map_err(|_| "音频管理线程异常退出")?;
    } else {
        eprintln!("音频管理线程退出超时，请检查音频进程和驱动状态");
    }
    board.join().map_err(|_| "控制板线程异常退出")?;
    result
}
