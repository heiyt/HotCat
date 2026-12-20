//! Private, lockstep PCM transport. Only this child opens CPAL devices.
//! Commands accumulate locally during a frame. IPC never runs under dispatch,
//! SQLite or live locks. The child holds the real playback and pause buffers.
use super::*;
use std::{
    io::{Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    process::{Child, Command, Stdio},
};
use voice_core::audio::Frame;

const READ: u8 = 1;
const STOP: u8 = 2;
const CLEAR: u8 = 3;
const PAUSE: u8 = 4;
const RESUME: u8 = 5;
const PLAY: u8 = 6;
const FLUSH: u8 = 7;
const ERROR: u8 = 255;
const MAX_PCM: usize = 12_000_000;
const DEADLINE: Duration = Duration::from_secs(4);
const CLOSE_GRACE: Duration = Duration::from_millis(1800);
const KILL_GRACE: Duration = Duration::from_millis(200);

// Keep the process handle until waitpid confirms exit, even after SIGKILL.
// A D-state kernel thread must not cause a fork loop.
static CHILD: Mutex<Option<Child>> = Mutex::new(None);
pub(crate) fn pid() -> Option<u32> {
    CHILD.lock().unwrap().as_ref().map(Child::id)
}
pub(super) fn reap() {
    let mut slot = CHILD.lock().unwrap();
    if let Some(child) = slot.as_mut() {
        match child.try_wait() {
            Ok(Some(_)) => *slot = None,
            Ok(None) => (),
            Err(e) => eprintln!("回收音频进程失败 · {e}"),
        }
    }
}
// ALSA may have removed the file descriptors while a task still sleeps in
// snd_pcm_unlink. After a service restart the old task is no longer our child.
// Check the kernel wait point before opening PCM, never on the per-frame path.
fn blocked_pcm(proc: &Path) -> std::io::Result<Option<String>> {
    use std::os::unix::fs::MetadataExt;
    let uid = unsafe { libc::geteuid() };
    for entry in fs::read_dir(proc)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let path = entry.path();
        // Other users' processes may be hidden. A task can disappear between
        // any two reads, so only positive evidence prevents opening the card.
        if !entry.metadata().is_ok_and(|m| m.uid() == uid)
            || !fs::read(path.join("comm")).is_ok_and(|v| v == b"hotcat\n")
        {
            continue;
        }
        let Ok(tasks) = fs::read_dir(path.join("task")) else {
            continue;
        };
        for task in tasks {
            let task = task?;
            let path = task.path();
            let Ok(wait) = fs::read_to_string(path.join("wchan")) else {
                continue;
            };
            let wait = wait.trim();
            if !matches!(wait, "snd_pcm_unlink" | "snd_pcm_open" | "snd_pcm_release") {
                continue;
            }
            let Ok(status) = fs::read_to_string(path.join("status")) else {
                continue;
            };
            if status.lines().any(|line| {
                line.starts_with("State:") && line.split_whitespace().nth(1) == Some("D")
            }) {
                return Ok(Some(format!(
                    "{} · 线程 {}",
                    wait,
                    task.file_name().to_string_lossy()
                )));
            }
        }
    }
    Ok(None)
}

// Only an explicit microphone-off or service shutdown interrupts PCM I/O.
// A weak handle cannot keep a socket alive after the supervisor lets go.
#[derive(Default)]
pub(super) struct Interrupt(Mutex<std::sync::Weak<Link>>);

struct Link {
    stream: UnixStream,
    interrupted: AtomicBool,
}

impl Interrupt {
    fn attach(&self, link: &Arc<Link>, current: impl FnOnce() -> bool) -> R<()> {
        let mut slot = self.0.lock().unwrap();
        if !current() {
            return Err("本次音频启动已取消".into());
        }
        *slot = Arc::downgrade(link);
        Ok(())
    }

    pub(super) fn stop(&self) {
        let link = self.0.lock().unwrap().upgrade();
        if let Some(link) = link {
            link.interrupted.store(true, SeqCst);
            // Wake a blocked read/write. The supervisor still owns child cleanup.
            let _ = link.stream.shutdown(Shutdown::Both);
        }
    }
}

pub(super) struct Device {
    link: Arc<Link>,
    commands: Vec<u8>,
    playing: bool,
    level: u32,
    managed: bool,
    broken: bool,
}

#[derive(Debug)]
pub(super) struct DriverWait(String);

impl std::fmt::Display for DriverWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DriverWait {}

impl Device {
    pub fn open(voice: &Runtime, epoch: u64) -> R<Self> {
        if let Some(wait) = blocked_pcm(Path::new("/proc"))? {
            return Err(DriverWait(format!(
                "声卡驱动仍在等待（{wait}），语音已暂停。文字和任务可用。"
            ))
            .into());
        }
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("--audio-worker");
        Self::launch(command, DEADLINE, |link| {
            voice.interrupt.attach(link, || voice.current(epoch))
        })
    }
    fn launch(
        mut command: Command,
        timeout: Duration,
        register: impl FnOnce(&Arc<Link>) -> R<()>,
    ) -> R<Self> {
        reap();
        let (parent, child) = UnixStream::pair()?;
        let mut device = Self::new(parent, timeout)?;
        register(&device.link)?;
        {
            let mut slot = CHILD.lock().unwrap();
            if slot.is_some() {
                return Err(DriverWait("上一音频进程尚未退出，正在等待声卡释放".into()).into());
            }
            let process = command
                .stdin(Stdio::from(OwnedFd::from(child)))
                .stdout(Stdio::null())
                .env_remove("HOTCAT_HOME")
                .spawn()?;
            *slot = Some(process);
            device.managed = true;
        }
        // The command owns the child's end until it is dropped. Keeping it
        // alive would hide EOF when startup fails before the first response.
        drop(command);
        device
            .flush()
            .map_err(|e| format!("音频启动握手失败 · {e}"))?;
        Ok(device)
    }
    fn new(link: UnixStream, timeout: Duration) -> R<Self> {
        link.set_read_timeout(Some(timeout))?;
        link.set_write_timeout(Some(timeout))?;
        Ok(Self {
            link: Arc::new(Link {
                stream: link,
                interrupted: AtomicBool::new(false),
            }),
            commands: vec![],
            playing: false,
            level: 0,
            managed: false,
            broken: false,
        })
    }
    #[cfg(test)]
    pub fn simulated(mut audio: Audio<Cat>) -> R<Self> {
        let (parent, mut child) = UnixStream::pair()?;
        // CPAL streams are not Send on every platform, Linux supports it.
        thread::spawn(move || {
            if let Err(e) = exchange(&mut child, &mut audio) {
                report(&mut child, e);
            }
        });
        Self::new(parent, DEADLINE)
    }
    pub fn clear_input(&mut self) {
        self.commands.push(CLEAR);
    }
    pub fn stop(&mut self) {
        self.commands.clear();
        self.commands.push(STOP);
        self.playing = false;
        self.level = 0;
    }
    pub fn pause_reply(&mut self) {
        self.commands.push(PAUSE);
        self.playing = false;
    }
    pub fn resume_reply(&mut self) {
        self.commands.push(RESUME);
        self.playing = true;
    }
    pub fn playing(&self) -> bool {
        self.playing
    }
    pub fn level(&self) -> u32 {
        self.level
    }
    pub fn enqueue(&mut self, pcm: &[i16], rate: u32) -> R<()> {
        let len = std::mem::size_of_val(pcm);
        if rate == 0
            || len == 0
            || len + self.commands.len() > MAX_PCM
            || pcm.len() > rate as usize * 120
        {
            return Err("播放数据为空、过长或采样率无效".into());
        }
        self.commands.push(PLAY);
        self.commands.extend(rate.to_le_bytes());
        self.commands.extend((len as u32).to_le_bytes());
        self.commands
            .extend(pcm.iter().flat_map(|x| x.to_le_bytes()));
        self.playing = true;
        Ok(())
    }
    // A partial frame leaves both sides out of sync. Never reuse that socket.
    // A recognizer or provider error does not poison the PCM connection.
    pub fn broken(&self) -> bool {
        self.broken || self.link.interrupted.load(SeqCst)
    }
    fn request(&mut self, op: u8) -> R<()> {
        if self.broken() {
            return Err("音频连接已失效".into());
        }
        self.broken = true;
        self.commands.push(op);
        let mut stream = &self.link.stream;
        stream
            .write_all(&self.commands)
            .map_err(|e| format!("音频进程写入中断 · {e}"))?;
        self.commands.clear();
        let mut status = [0; 2];
        stream
            .read_exact(&mut status)
            .map_err(|e| format!("音频进程无响应或已退出 · {e}"))?;
        if status[0] == ERROR {
            let mut buf = vec![0; usize::from(status[1])];
            stream.read_exact(&mut buf)?;
            return Err(format!("音频进程 · {}", String::from_utf8_lossy(&buf)).into());
        }
        if status[0] > 1 || status[1] > 100 {
            return Err("音频进程状态异常".into());
        }
        self.playing = status[0] != 0;
        self.level = u32::from(status[1]);
        self.broken = false;
        Ok(())
    }
    pub fn flush(&mut self) -> R<()> {
        self.request(FLUSH)
    }
    pub fn read(&mut self) -> R<Option<Frame>> {
        self.request(READ)
            .map_err(|e| format!("采集帧失败 · {e}"))?;
        let mut data = [0u8; 640];
        (&self.link.stream)
            .read_exact(&mut data)
            .inspect_err(|_| self.broken = true)?;
        Ok(Some(std::array::from_fn(|i| {
            i16::from_le_bytes([data[i * 2], data[i * 2 + 1]])
        })))
    }
}
// Only the capture supervisor drops a managed Device. Give ALSA time to
// stop the streams in order. Never join a driver thread in the main process.
fn close_link(link: &UnixStream, exited: impl FnMut() -> bool) -> bool {
    if let Err(e) = link.shutdown(Shutdown::Write) {
        if e.kind() != std::io::ErrorKind::NotConnected {
            eprintln!("关闭音频连接失败 · {e}");
        }
    }
    wait_for_exit(CLOSE_GRACE, exited)
}

fn wait_for_exit(limit: Duration, mut exited: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + limit;
    while !exited() {
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    true
}

impl Drop for Device {
    fn drop(&mut self) {
        let exited = || {
            reap();
            pid().is_none()
        };
        if !self.managed || close_link(&self.link.stream, exited) {
            return;
        }
        if let Some(child) = CHILD.lock().unwrap().as_mut() {
            eprintln!("音频进程未按时关闭，尝试终止 PID {}", child.id());
            if let Err(e) = child.kill() {
                eprintln!("终止音频进程失败 · {e}");
            }
        }
        // SIGKILL is asynchronous. A single try_wait here can miss the exit
        // just before the disabled supervisor goes to sleep for three seconds.
        // Retain the slot if an uninterruptible driver still owns the child.
        wait_for_exit(KILL_GRACE, exited);
    }
}

fn report(link: &mut UnixStream, e: impl ToString) {
    let text = e.to_string();
    let msg = &text.as_bytes()[..text.len().min(255)];
    // Peer may already have left.
    let _ = link.write_all(&[&[ERROR, msg.len() as u8][..], msg].concat());
}
pub(crate) fn serve() -> R<()> {
    let mut link = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    link.peer_addr()?;
    // If the parent dies while open() is in the kernel, EOF cannot be read.
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // systemd normally signals the entire control group. Wake the reader
    // on SIGTERM so the worker can run CPAL destructors before it exits.
    let wake = link.try_clone()?;
    ctrlc::set_handler(move || {
        if let Err(e) = wake.shutdown(Shutdown::Read) {
            eprintln!("唤醒音频进程失败 · {e}");
        }
    })?;
    let mut audio = match Audio::<Cat>::open_filtered(None) {
        Ok(audio) => audio,
        Err(e) => {
            report(&mut link, &e);
            return Err(e.into());
        }
    };
    let result = exchange(&mut link, &mut audio);
    if let Err(ref e) = result {
        report(&mut link, e);
    }
    audio.release_device();
    result
}
fn number(link: &mut UnixStream) -> R<u32> {
    let mut bytes = [0; 4];
    link.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}
fn exchange(link: &mut UnixStream, audio: &mut Audio<Cat>) -> R<()> {
    let mut paused = None;
    let mut op = [0u8; 1];
    while link.read(&mut op)? != 0 {
        match op[0] {
            STOP => {
                paused = None;
                audio.stop();
            }
            CLEAR => audio.clear_input(),
            PAUSE => paused = Some(audio.pause_reply()),
            RESUME => {
                if let Some(samples) = paused.take() {
                    audio.resume_reply(samples)
                }
            }
            PLAY => {
                let rate = number(link)?;
                let len = number(link)? as usize;
                if !(2..=MAX_PCM).contains(&len) || !len.is_multiple_of(2) || rate == 0 {
                    return Err("播放包无效".into());
                }
                let mut raw = vec![0; len];
                link.read_exact(&mut raw)?;
                let pcm: Vec<i16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(i16::from_le_bytes)
                    .collect();
                audio.enqueue(&pcm, rate)?;
            }
            READ | FLUSH => {
                let mut packet = [0u8; 642];
                let read = op[0] == READ;
                if read {
                    let frame = loop {
                        if let Some(frame) = audio.read()? {
                            break frame;
                        }
                        thread::sleep(Duration::from_millis(3));
                    };
                    for (dst, sample) in packet[2..].as_chunks_mut::<2>().0.iter_mut().zip(frame) {
                        dst.copy_from_slice(&sample.to_le_bytes());
                    }
                }
                packet[0] = u8::from(audio.playing());
                packet[1] = audio.level().min(100) as u8;
                // A parent shutting down the microphone can close its read
                // side while this frame is being captured. Retire normally.
                if let Err(e) = link.write_all(&packet[..if read { 642 } else { 2 }]) {
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                    ) {
                        return Ok(());
                    }
                    return Err(e.into());
                }
            }
            _ => return Err("未知音频命令".into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabling_audio_wakes_the_pending_read_and_cannot_close_the_next_link() -> R<()> {
        let interrupt = Interrupt::default();
        let (a, mut unresponsive) = UnixStream::pair()?;
        let mut device = Device::new(a, DEADLINE)?;
        interrupt.attach(&device.link, || true)?;
        let read = thread::spawn(move || device.read().is_err() && device.broken());
        let mut request = [0u8];
        unresponsive.set_read_timeout(Some(Duration::from_secs(2)))?;
        unresponsive.read_exact(&mut request)?;
        assert_eq!(request, [READ]);
        let start = Instant::now();
        interrupt.stop();
        assert!(read.join().unwrap());
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(interrupt.0.lock().unwrap().upgrade().is_none());

        let (a, _peer) = UnixStream::pair()?;
        let next = Device::new(a, DEADLINE)?;
        assert!(interrupt.attach(&next.link, || false).is_err());
        interrupt.stop();
        assert!(!next.broken());
        Ok(())
    }
    #[test]
    fn previous_service_pcm_wait_blocks_reopen_only_until_released() -> R<()> {
        let proc = workspace::test_root("pcm-proc");
        let old = proc.join("210");
        let task = old.join("task/222");
        fs::create_dir_all(&task)?;
        fs::write(old.join("comm"), "hotcat\n")?;
        fs::write(
            task.join("status"),
            "Name:\thotcat\nState:\tD (disk sleep)\n",
        )?;
        for wait in ["snd_pcm_unlink", "snd_pcm_open", "snd_pcm_release"] {
            fs::write(task.join("wchan"), wait)?;
            let reason = blocked_pcm(&proc)?.unwrap();
            assert!(reason.contains(wait) && reason.contains("222"));
        }
        fs::write(task.join("wchan"), "futex_wait")?;
        assert!(blocked_pcm(&proc)?.is_none());
        fs::write(task.join("wchan"), "snd_pcm_unlink")?;
        fs::write(old.join("comm"), "other\n")?;
        assert!(blocked_pcm(&proc)?.is_none());
        fs::write(old.join("comm"), "hotcat\n")?;
        fs::write(task.join("status"), "State:\tS (sleeping)\n")?;
        assert!(blocked_pcm(&proc)?.is_none());
        fs::remove_dir_all(old)?;
        assert!(blocked_pcm(&proc)?.is_none());
        fs::remove_dir(proc)?;
        Ok(())
    }

    #[test]
    fn normal_shutdown_delivers_eof_before_waiting_for_the_worker() -> R<()> {
        let (parent, child) = UnixStream::pair()?;
        let mut process = Command::new("/bin/cat")
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .spawn()?;
        let mut status = None;
        let closed = close_link(&parent, || {
            status = process.try_wait().unwrap();
            status.is_some()
        });
        if !closed {
            process.kill()?;
            process.wait()?;
        }
        assert!(closed && status.is_some_and(|s| s.success()));
        Ok(())
    }

    #[test]
    fn stalled_child_is_reaped_before_supervisor_goes_idle() -> R<()> {
        for _ in 0..2 {
            let mut command = Command::new("/bin/sleep");
            command.arg("10");
            let start = Instant::now();
            let failure = Device::launch(command, Duration::from_millis(80), |_| Ok(()))
                .err()
                .ok_or("意外握手")?;
            assert!(failure.to_string().contains("无响应"), "{failure}");
            assert!(start.elapsed() < Duration::from_secs(3));
            assert_eq!(pid(), None);
        }
        Ok(())
    }

    #[test]
    fn uninterruptible_worker_cannot_block_reaping_forever() {
        let start = Instant::now();
        assert!(!wait_for_exit(KILL_GRACE, || false));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn silent_and_truncated_worker_are_bounded() -> R<()> {
        let (a, mut b) = UnixStream::pair()?;
        let mut dev = Device::new(a, Duration::from_millis(60))?;
        let start = Instant::now();
        assert!(dev.read().is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
        let (a, c) = UnixStream::pair()?;
        drop(b);
        b = c;
        let mut dev = Device::new(a, Duration::from_millis(100))?;
        b.write_all(&[1, 23, 42])?;
        b.shutdown(std::net::Shutdown::Write)?;
        assert!(dev.read().is_err());
        assert!(dev.broken());
        assert!(dev.flush().is_err());
        assert!(dev.enqueue(&[1], 0).is_err());
        Ok(())
    }
    #[test]
    fn ipc_pause_resume_preserves_playback_samples() -> R<()> {
        let (audio, count) = Audio::<Cat>::simulated(vec![]);
        let mut dev = Device::simulated(audio)?;
        dev.enqueue(&[200; 16000], 16000)?;
        dev.read()?;
        dev.pause_reply();
        dev.flush()?;
        let n = count.load(SeqCst);
        dev.read()?;
        assert_eq!(n, count.load(SeqCst));
        dev.resume_reply();
        for _ in 0..150 {
            dev.read()?;
            if !dev.playing() {
                break;
            }
        }
        assert_eq!(24000, count.load(SeqCst));
        Ok(())
    }
}
