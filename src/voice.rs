//! Microphone and playback share a clock. Network work never runs on this thread.
use super::*;
use std::{collections::VecDeque, net::ToSocketAddrs, sync::mpsc::Receiver, time::Instant};
use voice_core::{
    audio::Audio,
    detector::Detector,
    doubao::{self, Input},
    segment::{Change, Segment},
    speaker::Speaker,
    wake::Wake,
};
mod greeting;
mod network;
mod output;
mod phase;
pub(crate) mod worker;
use crate::behavior::{self, notifications_enabled, Frame, Playback};
pub use phase::Phase;
pub(crate) mod realtime;
struct Cat;
impl voice_core::Profile for Cat {
    const INPUT: &'static str = "HOTCAT_INPUT";
    const OUTPUT: &'static str = "HOTCAT_OUTPUT";
    const SPEAKER_WAV: &'static str = "HOTCAT_SPEAKER_WAV";
}
pub enum Control {
    Call(u64),
    Hang(u64),
    Enroll(u64),
    Retry(u64),
    Reload,
}
fn command(control: &Receiver<Control>, epoch: u64) -> Option<Control> {
    control.try_iter().find(|cmd| match cmd {
        Control::Reload | Control::Retry(_) => false,
        Control::Call(id) | Control::Hang(id) | Control::Enroll(id) => *id == epoch,
    })
}

// Capture configuration has a separate lifetime from text and serial settings.
pub struct Runtime {
    model: Arc<providers::ModelClient>,
    interrupt: worker::Interrupt,
    generation: AtomicU64,
    commands: SyncSender<Control>,
    turn: session::Current,
    settings: db::SpeechSettings,
    stop_service: Arc<AtomicBool>,
    tts: output::SpeechQueue,
    unsaid: AtomicUsize,
}
impl Runtime {
    pub fn new(
        model: Arc<providers::ModelClient>,
        commands: SyncSender<Control>,
        turn: session::Current,
        settings: db::SpeechSettings,
        stop_service: Arc<AtomicBool>,
    ) -> Self {
        Self {
            model,
            interrupt: Default::default(),
            commands,
            turn,
            settings,
            stop_service,
            generation: AtomicU64::new(1),
            tts: Default::default(),
            unsaid: Default::default(),
        }
    }
    pub fn epoch(&self) -> u64 {
        self.generation.load(SeqCst)
    }
    fn current(&self, epoch: u64) -> bool {
        self.epoch() == epoch && !self.stop_service.load(SeqCst)
    }
    pub fn interrupt_device(&self) {
        self.interrupt.stop();
    }
    pub fn pending(&self) -> usize {
        self.unsaid.load(SeqCst)
    }
    pub fn send(&self, command: fn(u64) -> Control) -> R<()> {
        self.commands
            .try_send(command(self.epoch()))
            .map_err(|_| "音频服务暂不可用".into())
    }
    pub fn wake(&self, live: &Mutex<Live>) {
        // A full queue already wakes capture. The generation is authoritative.
        if let Err(mpsc::TrySendError::Disconnected(_)) = self.commands.try_send(Control::Reload) {
            live.lock()
                .unwrap()
                .reduce(Event::AudioReset("音频服务未运行".into()));
        }
    }
    pub fn reload(&self, live: &Mutex<Live>) {
        self.generation.fetch_add(1, SeqCst);
        self.wake(live);
    }
}
struct Speech {
    pub rev: u64,
    pub text: String,
    pub mood: String,
    pub strength: u8,
}
struct Clip {
    speech: Speech,
    sound: R<(Vec<i16>, u32)>,
}
#[derive(Default)]
struct Retry {
    failures: u32,
}
impl Retry {
    fn delay(&mut self, ran: Duration, lost_stream: bool) -> Duration {
        if ran >= Duration::from_secs(30) {
            self.failures = 0
        }
        // A previously working worker may have exited unexpectedly. Give it
        // one fast restart. Repeated losses and failed opens still back off.
        let fast = lost_stream && self.failures == 0;
        let seconds = 2u64 << self.failures.min(4);
        self.failures = self.failures.saturating_add(1);
        if fast {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(seconds.min(30))
        }
    }
}

// Only a retry or enrollment for the current capture may shorten the wait.
// Do not carry a call request across a fault or reset backoff on a stale command.
fn await_retry(
    a: &App,
    epoch: u64,
    control: &Receiver<Control>,
    delay: Duration,
    driver_wait: bool,
) -> bool {
    if !a.voice.current(epoch) {
        return false;
    }
    a.emit(Event::AudioRetry { delay, driver_wait });
    let until = Instant::now() + delay;
    let mut enroll = false;
    while a.voice.current(epoch) && Instant::now() < until {
        match control.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Control::Enroll(requested)) if requested == epoch => {
                enroll = true;
                break;
            }
            Ok(Control::Retry(requested)) if requested == epoch && !driver_wait => break,
            Err(_) => break,
            _ => continue,
        }
    }
    a.emit(Event::AudioRetryStarted);
    enroll
}

#[test]
fn failing_device_opens_back_off_then_reset() {
    let mut r = Retry::default();
    for secs in [2, 4, 8, 16, 30, 30] {
        assert_eq!(r.delay(Duration::ZERO, false).as_secs(), secs);
    }
    assert_eq!(r.delay(Duration::from_secs(60), false).as_secs(), 2);
    assert_eq!(r.delay(Duration::from_secs(60), true).as_millis(), 250);
    assert_eq!(r.delay(Duration::ZERO, true).as_secs(), 4);
}

pub fn spawn(a: Arc<App>, control: Receiver<Control>) -> thread::JoinHandle<()> {
    let speech = a.voice.clone();
    thread::spawn(move || speech.synthesize());
    thread::spawn(move || {
        // The USB streams belong to the microphone switch, not to a model
        // session. Some ALSA drivers block indefinitely on close/reopen.
        let mut device: Option<worker::Device> = None;
        let mut retry = Retry::default();
        while !a.stop_service.load(SeqCst) {
            worker::reap();
            if device.as_ref().is_some_and(worker::Device::broken) {
                device.take();
            }
            let epoch = a.voice.epoch();
            let cfg = a.db().setting();
            if !cfg.as_ref().is_ok_and(notifications_enabled) {
                a.behavior.clear();
            }
            let started = Instant::now();
            let result = match cfg {
                Ok(c) if c["voice"] == true => session(&a, &c, epoch, &control, &mut device),
                _ => {
                    device.take();
                    retry = Retry::default();
                    if let Ok(Control::Enroll(requested)) =
                        control.recv_timeout(Duration::from_secs(3))
                    {
                        enroll_with(&a, requested, &mut device)
                    }
                    continue;
                }
            };
            let broken = device.as_ref().is_some_and(worker::Device::broken);
            let lost_stream = {
                let _guard = a.dispatch.lock().unwrap();
                // A blocked read may finish long after the microphone was
                // disabled. Its failure cannot belong to the next session.
                if !a.voice.current(epoch) {
                    retry = Retry::default();
                    continue;
                }
                // A failed open did not own a conversation. Repeated driver
                // checks must not cancel other work or invalidate UI snapshots.
                if device.is_some() {
                    if result.is_err() {
                        a.stop_voice();
                    }
                    a.sessions.clear_guest();
                }
                let mut l = a.live.lock().unwrap();
                let was_ready = l.ready;
                let error = result
                    .as_ref()
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_default();
                if device.is_some() || l.audio_error != error {
                    l.reduce(Event::AudioReset(error));
                    a.events.signal();
                }
                was_ready && broken
            };
            if broken {
                device.take();
            }
            if let Ok(true) = result {
                enroll_with(&a, epoch, &mut device)
            }
            if let Err(error) = result {
                // Settings and shutdown wake the supervisor immediately.
                let delay = retry.delay(started.elapsed(), lost_stream);
                if await_retry(&a, epoch, &control, delay, error.is::<worker::DriverWait>()) {
                    enroll_with(&a, epoch, &mut device);
                }
                if !a.voice.current(epoch) {
                    retry = Retry::default();
                }
            } else {
                retry = Retry::default()
            }
        }
    })
}
fn session(
    a: &Arc<App>,
    c: &V,
    epoch: u64,
    control: &Receiver<Control>,
    device: &mut Option<worker::Device>,
) -> R<bool> {
    let audio = match device {
        Some(audio) => audio,
        None => device.insert(worker::Device::open(&a.voice, epoch)?),
    };
    let result = if c["engine"] == "seeduplex" {
        realtime::run(a, c, epoch, control, audio)
    } else {
        run(a, c, epoch, control, audio)
    };
    audio.stop();
    audio.clear_input();
    if !audio.broken() {
        audio.flush()?;
    }
    result
}
#[cfg(test)]
fn enroll(a: &App, epoch: u64) {
    enroll_with(a, epoch, &mut None)
}
fn enroll_with(a: &App, epoch: u64, device: &mut Option<worker::Device>) {
    {
        let _guard = a.dispatch.lock().unwrap();
        if a.voice.epoch() != epoch || a.stop_service.load(SeqCst) {
            return;
        }
        a.emit(Event::EnrollmentStarted);
    }
    let r = (|| -> R<()> {
        let audio = match device {
            Some(audio) => audio,
            None => device.insert(worker::Device::open(&a.voice, epoch)?),
        };
        audio.clear_input();
        let p = voice_core::speaker::enroll_with(
            || audio.read().map_err(|e| e.to_string()),
            || a.stop_service.load(SeqCst) || a.voice.epoch() != epoch,
        )?;
        save_enrollment(a, epoch, p)
    })();
    a.emit(Event::EnrollmentFinished(r.err().map(|e| e.to_string())));
}

fn save_enrollment(a: &App, epoch: u64, profile: Vec<f32>) -> R<()> {
    // Extraction may complete after the user cleared the print or changed modes.
    let _guard = a.dispatch.lock().unwrap();
    if a.voice.epoch() != epoch || a.stop_service.load(SeqCst) {
        return Err("设置已变更或服务已停止，本次声纹未保存".into());
    }
    let d = a.db();
    let mut cfg = d.setting()?;
    cfg["print"] = json!(profile);
    cfg["identity"] = json!("identify");
    d.save(&cfg)?;
    drop(d);
    a.access.revoke(false, false, true);
    a.invalidate_capture();
    Ok(())
}

fn resolve() -> voice_core::Result<Vec<std::net::SocketAddr>> {
    let mut v: Vec<_> = ("openspeech.bytedance.com", 443)
        .to_socket_addrs()
        .map_err(|_| "无法解析豆包识别地址")?
        .collect();
    v.sort_by_key(|x| x.is_ipv6());
    Ok(v)
}
struct Stream {
    tx: SyncSender<Input>,
    reply: Receiver<voice_core::Result<String>>,
    stop: Arc<AtomicBool>,
    failed: bool,
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst)
    }
}
impl Stream {
    fn start(cfg: &V) -> Self {
        Self::connect(cfg, doubao::Target::Service(resolve))
    }
    fn connect(cfg: &V, target: doubao::Target) -> Self {
        let (tx, rx) = mpsc::sync_channel(48);
        let (done, reply) = mpsc::channel();
        let key = field(cfg, "asr_key").to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        thread::spawn(move || {
            let _ = done.send(doubao::recognize(
                target,
                doubao::Silence::NoSpeech,
                &key,
                rx,
                &flag,
            ));
        });
        Self {
            tx,
            reply,
            stop,
            failed: false,
        }
    }
    fn push(&mut self, pcm: Vec<i16>) {
        if self.tx.try_send(Input::Audio(pcm)).is_err() {
            self.failed = true
        }
    }
    fn finish(self, pcm: Vec<i16>, current: impl Fn() -> bool) -> R<String> {
        use mpsc::{RecvTimeoutError, TrySendError};
        // Include backpressure while sending the tail in the same deadline.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut input = pcm
            .chunks(voice_core::STREAM_CHUNK)
            .map(|s| Input::Audio(s.to_vec()))
            .chain([Input::Finish]);
        let mut next = input.next();
        while current() {
            if Instant::now() >= deadline {
                return Err("识别等待超时".into());
            }
            if let Some(packet) = next.take() {
                match self.tx.try_send(packet) {
                    Ok(()) => {
                        next = input.next();
                        continue;
                    }
                    Err(TrySendError::Full(packet)) => next = Some(packet),
                    Err(TrySendError::Disconnected(_)) => {}
                }
            }
            match self.reply.recv_timeout(network::POLL) {
                Ok(result) => {
                    let text = result?;
                    if self.failed {
                        return Err("识别网络跟不上录音速度".into());
                    }
                    return Ok(text);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("识别连接中断".into()),
            }
        }
        Err("识别已取消".into())
    }
}
struct Utterance {
    audio: Vec<i16>,
    sample: Vec<i16>,
    stream: Option<Stream>,
}
fn recognize(
    c: &V,
    model: &Option<Speaker>,
    u: Utterance,
    current: impl Fn() -> bool,
) -> R<(Who, String)> {
    let who = identity::classify(c, model, &u.sample)?;
    if !current() || (c["identity"] == "owner" && who != Who::Owner) {
        return Ok((who, String::new()));
    }
    let text = if c["asr"] == "doubao" {
        u.stream
            .unwrap_or_else(|| Stream::start(c))
            .finish(u.audio, current)?
    } else {
        let cfg = c.clone();
        network::request(&network::ASR, current, move || {
            providers::transcribe(&cfg, &u.audio)
        })?
    };
    Ok((who, text))
}

// Keep one ordered recognizer per audio session. A hangup, a chat switch or
// dropping the session invalidates both queued and in-flight utterances.
struct Recognizer {
    call: Arc<AtomicU64>,
    work: SyncSender<(u64, Utterance)>,
    answers: Receiver<(u64, R<(Who, String)>)>,
    pending: usize,
}

impl Recognizer {
    fn new(cfg: V, net: Option<Speaker>) -> Self {
        let (work, requests) = mpsc::sync_channel::<(u64, Utterance)>(3);
        let (done, answers) = mpsc::channel();
        let call = Arc::new(AtomicU64::new(0));
        let active = call.clone();
        thread::spawn(move || {
            while let Ok((id, u)) = requests.recv() {
                let current = || active.load(SeqCst) == id;
                if !current() {
                    continue;
                }
                let result = recognize(&cfg, &net, u, current);
                if current() && done.send((id, result)).is_err() {
                    break;
                }
            }
        });
        Self {
            call,
            work,
            answers,
            pending: 0,
        }
    }

    fn reset(&mut self) {
        self.call.fetch_add(1, SeqCst);
        self.pending = 0;
    }

    fn submit(&mut self, u: Utterance) -> R<()> {
        self.work
            .try_send((self.call.load(SeqCst), u))
            .map_err(|_| "识别队列繁忙，请重试")?;
        self.pending += 1;
        Ok(())
    }

    fn take(&mut self) -> Option<R<(Who, String)>> {
        loop {
            match self.answers.try_recv() {
                Ok((id, result)) if id == self.call.load(SeqCst) => {
                    self.pending -= 1;
                    return Some(result);
                }
                Ok(_) => continue,
                Err(mpsc::TryRecvError::Disconnected) if self.pending > 0 => {
                    self.reset();
                    return Some(Err("语音识别线程已退出".into()));
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        self.reset();
    }
}
fn matcher(c: &V) -> R<Option<Speaker>> {
    if c["identity"] == "open" {
        return Ok(None);
    }
    Ok(Speaker::configured::<Cat>(Some(serde_json::from_value(
        c["print"].clone(),
    )?))?)
}

// Only gate the wake detector. A button press must still start a call immediately.
#[derive(Default)]
struct WakeGuard {
    skip: usize,
}
impl WakeGuard {
    fn after_hangup(&mut self, wake: &mut Wake) {
        wake.reset();
        self.skip = 30; // 600 ms of microphone frames, including buffered speaker tail
    }
    fn listen(&mut self, playing: bool) -> bool {
        if playing {
            return false;
        }
        if self.skip == 0 {
            return true;
        }
        self.skip -= 1;
        false
    }
}

fn chime(audio: &mut worker::Device) -> R<()> {
    let beep: Vec<i16> = (0..1600)
        .map(|i| ((i as f32 * 0.27).sin() * 1200.) as i16)
        .collect();
    audio.enqueue(&beep, 16000)?;
    Ok(())
}

fn run(
    a: &Arc<App>,
    c: &V,
    epoch: u64,
    control: &Receiver<Control>,
    audio: &mut worker::Device,
) -> R<bool> {
    let mut wake = Wake::new(field(c, "wake")).map_err(|e| e.to_string())?;
    let mut detector = Detector::new(None)?;
    let net = matcher(c)?;
    let streaming = c["asr"] == "doubao" && c["identity"] != "owner";
    let segment = || {
        if streaming {
            Segment::streaming()
        } else {
            Segment::default()
        }
    };
    let mut seg = segment();
    let mut stream = None;
    let mut sample = vec![];
    let mut asr = Recognizer::new(c.clone(), net);
    let mut chat_epoch = a.sessions.epoch();
    let mut discard_segment = false;
    let mut active = false;
    let mut wake_guard = WakeGuard::default();
    let greetings = greeting::Greetings::new(a.voice.clone());
    let mut last = Instant::now();
    let mut rev = a.sessions.current();
    let mut paused = false;

    let mut cue = false;
    let mut mood = "neutral".to_owned();
    let mut strength = 0;
    let idle = Duration::from_secs(c["idle"].as_u64().unwrap_or(30));
    let pause = c["pause"].as_u64().unwrap_or(600) as usize / 20;
    let mut joined = String::new();
    let mut role = None;
    audio.clear_input();
    'frames: while !a.stop_service.load(SeqCst) && a.voice.epoch() == epoch {
        let Some(frame) = audio.read()? else {
            thread::sleep(Duration::from_millis(4));
            continue;
        };
        if a.voice.epoch() != epoch {
            break;
        }
        let current = a.sessions.epoch();
        let current_rev = a.sessions.current();
        if current != chat_epoch || current_rev != rev {
            // A web stop or a new text turn also invalidates this capture, even
            // when the chat did not change. Don't reuse a partial utterance.
            chat_epoch = current;
            rev = current_rev;
            audio.stop();
            asr.reset();
            discard_segment = seg.speaking() || seg.candidate();
            if !discard_segment {
                seg = segment();
            }
            stream = None;
            sample.clear();
            joined.clear();
            role = None;
            paused = false;
        }
        let cmd = command(control, epoch);
        let playing = audio.playing();
        let busy = a.sessions.busy();
        let timed_out = active
            && !playing
            && !busy
            && asr.pending == 0
            && !seg.speaking()
            && a.voice.pending() == 0
            && last.elapsed() >= idle;
        if matches!(cmd, Some(Control::Enroll(requested)) if requested == epoch) {
            let _guard = a.dispatch.lock().unwrap();
            if a.voice.epoch() != epoch {
                break;
            }
            a.stop_voice();
            return Ok(true);
        }
        if timed_out || matches!(cmd, Some(Control::Hang(_))) {
            let _guard = a.dispatch.lock().unwrap();
            if epoch != a.voice.epoch() {
                break;
            }
            if timed_out && !matches!(cmd, Some(Control::Hang(_))) && a.sessions.current() != rev {
                continue;
            }
            a.sessions.clear_guest();
            active = false;
            wake_guard.after_hangup(&mut wake);
            discard_segment = false;
            role = None;
            asr.reset();
            stream = None;
            seg = segment();
            joined.clear();
            sample.clear();
            rev = a.stop_voice();
            audio.stop();
            paused = false;
        } else if !active
            && (matches!(cmd, Some(Control::Call(_)))
                || (wake_guard.listen(playing) && wake.feed(&frame).map_err(|e| e.to_string())?))
        {
            let _guard = a.dispatch.lock().unwrap();
            if epoch != a.voice.epoch() {
                break;
            }
            a.sessions.clear_guest();
            if a.sessions.label_if_idle("") {
                a.emit(Event::ClearError);
            }
            active = true;
            asr.reset();
            last = Instant::now();
            if !terminal::host::summary(a).is_null() {
                rev = a.sessions.current();
                terminal::host::announce(a, rev);
            } else {
                rev = a.stop_voice();
                audio.stop();
                let latest = a.db().setting()?;
                if busy || field(&latest, "tts_key").trim().is_empty() || !db::model_ready(&latest)
                {
                    chime(audio)?;
                    cue = true;
                } else if let Err(e) = greetings.start(rev) {
                    a.error(e);
                }
            }
        }
        if a.sessions.current() != rev {
            continue;
        }
        if active {
            let voiced = detector.voiced(&frame, playing)?;
            if voiced || playing || asr.pending > 0 || busy || a.voice.pending() > 0 {
                last = Instant::now()
            }
            let change = seg.update(&frame, voiced, pause);
            if discard_segment {
                if !seg.speaking() && !seg.candidate() {
                    discard_segment = false;
                    seg = segment();
                }
                continue;
            }
            if matches!(change, Change::Start) {
                if !paused {
                    audio.pause_reply();
                    paused = true;
                }
                sample.clear();
                if streaming {
                    stream = Some(Stream::start(c));
                }
            }
            if voiced && seg.speaking() && sample.len() < 64000 {
                sample.extend(frame)
            }
            if let Some(st) = &mut stream {
                while let Some(chunk) = seg.take_block() {
                    st.push(chunk)
                }
            }
            if let Change::End { pcm, .. } = change {
                let u = Utterance {
                    audio: pcm,
                    sample: std::mem::take(&mut sample),
                    stream: stream.take(),
                };
                if let Err(e) = asr.submit(u) {
                    a.error(e)
                }
            }
        }
        while let Some(res) = asr.take() {
            // Host approval and speaker changes must see the same turn as the
            // recording. A newer turn may have arrived since this frame began.
            let _guard = a.dispatch.lock().unwrap();
            if a.sessions.current() != rev || a.sessions.epoch() != chat_epoch {
                continue 'frames;
            }
            match res {
                Ok((who, text)) if !text.trim().is_empty() => {
                    if terminal::host::voice(a, who, &text) {
                        joined.clear();
                        paused = false;
                        audio.stop();
                        continue;
                    }
                    if role != Some(who) {
                        a.sessions.reset_guest_context();
                        joined.clear()
                    }
                    role = Some(who);
                    joined.push_str(text.trim());
                }
                Err(e) if e.to_string() != voice_core::NO_SPEECH => a.error(e),
                _ => {}
            }
        }
        if asr.pending == 0 && !seg.speaking() && !seg.candidate() {
            if !joined.is_empty() {
                paused = false;
                audio.stop();
                let submitted =
                    dialog::submit_voice(a, &joined, role.unwrap_or(Who::Guest), chat_epoch, rev);
                joined.clear();
                // Adopt only our own turn. Reloading here could accidentally
                // adopt a concurrent text request and keep the old capture.
                match submitted {
                    Ok(0) => continue,
                    Ok(next) => rev = next,
                    Err(e) => a.error(e),
                }
            } else if paused {
                audio.resume_reply();
                paused = false;
            }
        }
        if !audio.playing() && !paused && !seg.speaking() && asr.pending == 0 {
            if !active && !busy {
                a.voice.standby(a, rev);
            }
            let next = a.voice.take().or_else(|| {
                if active && !seg.candidate() {
                    greetings.take(&a.voice).unwrap_or_else(|e| {
                        a.error(e);
                        None
                    })
                } else {
                    None
                }
            });
            if let Some(clip) = next {
                if clip.speech.rev == a.sessions.current() {
                    last = Instant::now();
                    if clip.speech.text.is_empty() {
                        a.sessions.clear_guest();
                        role = None;
                        seg = segment();
                        active = false;
                        wake_guard.after_hangup(&mut wake);
                        asr.reset();
                    } else {
                        match clip.sound {
                            Ok((pcm, hz)) => {
                                cue = false;
                                audio.enqueue(&pcm, hz)?;
                                mood = clip.speech.mood;
                                strength = clip.speech.strength
                            }
                            Err(e) => a.error(format!("朗读失败 · {e}")),
                        }
                    }
                }
            }
        }
        let (busy, typed) = a.sessions.activity();
        let playing = audio.playing();
        cue &= playing;
        let speaking = !cue && playing;
        let phase = active.then(|| {
            Phase::classic(
                seg.speaking(),
                asr.pending > 0 || !joined.is_empty(),
                !typed && (busy || a.voice.pending() > 0),
                speaking,
            )
        });
        let frame = Frame {
            phase,
            thinking: busy,
            playback: speaking.then(|| Playback {
                mood: &mood,
                mouth: audio.level(),
                strength,
            }),
        };
        a.behavior.publish(frame, || a.voice.epoch() == epoch);
    }
    Ok(false)
}
#[cfg(test)]
#[path = "voice_tests.rs"]
mod tests;
