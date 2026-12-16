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
mod phase;
pub use phase::Phase;
pub(crate) mod realtime;
struct Cat;
impl voice_core::Profile for Cat {
    const INPUT: &'static str = "HOTCAT_INPUT";
    const OUTPUT: &'static str = "HOTCAT_OUTPUT";
    const SPEAKER_WAV: &'static str = "HOTCAT_SPEAKER_WAV";
}
pub enum Control {
    Call,
    Hang,
    Enroll,
}
pub struct Speech {
    pub rev: u64,
    pub text: String,
    pub mood: String,
    pub strength: u8,
}
struct Clip {
    speech: Speech,
    sound: R<(Vec<i16>, u32)>,
}
pub fn spawn(a: Arc<App>, control: Receiver<Control>, speech: Receiver<Speech>) {
    let (tx, clips) = mpsc::sync_channel(3);
    let t = a.clone();
    thread::spawn(move || {
        while let Ok(s) = speech.recv() {
            if s.rev != t.rev.load(SeqCst) {
                t.unsaid.fetch_sub(1, SeqCst);
                continue;
            }
            let sound = if s.text.is_empty() {
                Ok((vec![], 16000))
            } else {
                let cfg = t.db().setting();
                cfg.and_then(|c| providers::synth(&c, &s.text))
            };
            if s.rev != t.rev.load(SeqCst) {
                t.unsaid.fetch_sub(1, SeqCst);
                continue;
            }
            if tx.send(Clip { speech: s, sound }).is_err() {
                break;
            }
        }
    });
    thread::spawn(move || {
        while !a.stop_service.load(SeqCst) {
            let epoch = a.settings.load(SeqCst);
            let cfg = a.db().setting();
            let result = match cfg {
                Ok(c) if c["voice"] == true && c["engine"] == "seeduplex" => {
                    realtime::run(&a, &c, epoch, &control)
                }
                Ok(c) if c["voice"] == true => run(&a, &c, epoch, &control, &clips),
                _ => {
                    if matches!(
                        control.recv_timeout(Duration::from_millis(120)),
                        Ok(Control::Enroll)
                    ) {
                        enroll(&a, epoch)
                    }
                    continue;
                }
            };
            {
                let _guard = a.dispatch.lock().unwrap();
                if result.is_err() && a.live.lock().unwrap().who != "本机" {
                    a.stop();
                }
                a.guest.lock().unwrap().clear();
                let mut l = a.live.lock().unwrap();
                l.ready = false;
                l.active = false;
                l.phase = None;
                l.speaking = false;
                l.mouth = 0;
                l.emotion = "neutral".into();
                l.audio_error = result
                    .as_ref()
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_default();
            }
            while clips.try_recv().is_ok() {
                a.unsaid.fetch_sub(1, SeqCst);
            }
            if let Ok(true) = result {
                enroll(&a, epoch)
            }
            if result.is_err() {
                thread::sleep(Duration::from_secs(2))
            }
        }
    });
}
fn enroll(a: &App, epoch: u64) {
    {
        let mut l = a.live.lock().unwrap();
        l.enrolling = true;
        l.error.clear();
        l.notice = "请连续说话 4 秒".into();
    }
    let r = (|| -> R<()> {
        let p = voice_core::speaker::enroll::<Cat>(|| {
            a.stop_service.load(SeqCst) || a.settings.load(SeqCst) != epoch
        })?;
        let d = a.db();
        let mut cfg = d.setting()?;
        cfg["print"] = json!(p);
        cfg["identity"] = json!("identify");
        d.save(&cfg)?;
        a.settings.fetch_add(1, SeqCst);
        Ok(())
    })();
    let mut l = a.live.lock().unwrap();
    l.enrolling = false;
    l.notice.clear();
    match r {
        Ok(_) => l.notice = "声纹已保存，已启用身份判断".into(),
        Err(e) => l.error = e.to_string(),
    }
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
    fn finish(self, pcm: Vec<i16>) -> R<String> {
        for chunk in pcm.chunks(voice_core::STREAM_CHUNK) {
            if self.tx.send(Input::Audio(chunk.to_vec())).is_err() {
                break;
            }
        }
        let _ = self.tx.send(Input::Finish);
        let txt = self
            .reply
            .recv_timeout(Duration::from_secs(20))
            .map_err(|_| "识别等待超时")??;
        if self.failed {
            return Err("识别网络跟不上录音速度".into());
        }
        Ok(txt)
    }
}
struct Utterance {
    audio: Vec<i16>,
    sample: Vec<i16>,
    stream: Option<Stream>,
}
fn recognize(c: &V, model: &Option<Speaker>, u: Utterance) -> R<(Who, String)> {
    let who = identity::classify(c, model, &u.sample)?;
    if c["identity"] == "owner" && who != Who::Owner {
        return Ok((who, String::new()));
    }
    let text = if c["asr"] == "doubao" {
        u.stream
            .unwrap_or_else(|| Stream::start(c))
            .finish(u.audio)?
    } else {
        providers::transcribe(c, &u.audio)?
    };
    Ok((who, text))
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

fn chime(audio: &mut Audio<Cat>) -> R<()> {
    let beep: Vec<i16> = (0..1600)
        .map(|i| ((i as f32 * 0.27).sin() * 1200.) as i16)
        .collect();
    audio.stop();
    audio.enqueue(&beep, 16000)?;
    Ok(())
}

fn run(
    a: &Arc<App>,
    c: &V,
    epoch: u64,
    control: &Receiver<Control>,
    clips: &Receiver<Clip>,
) -> R<bool> {
    let mut audio = Audio::<Cat>::open_filtered(None)?;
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
    let (work, requests) = mpsc::sync_channel::<(u64, Utterance)>(3);
    let (done, answers) = mpsc::channel();
    let cfg = c.clone();
    thread::spawn(move || {
        while let Ok((id, u)) = requests.recv() {
            if done.send((id, recognize(&cfg, &net, u))).is_err() {
                break;
            }
        }
    });
    let mut call = 0u64;
    let mut chat_epoch = a.chat_epoch.load(SeqCst);
    let mut discard_segment = false;
    let mut pending = 0;
    let mut active = false;
    let mut wake_guard = WakeGuard::default();
    let greetings = greeting::Greetings::new(a.clone(), c.clone());
    let mut last = Instant::now();
    let mut rev = a.rev.load(SeqCst);
    let mut paused: Option<VecDeque<i16>> = None;

    let mut ready = false;
    let mut cue = false;
    let mut mood = "neutral".to_owned();
    let mut strength = 0;
    let idle = Duration::from_secs(c["idle"].as_u64().unwrap_or(30));
    let pause = c["pause"].as_u64().unwrap_or(600) as usize / 20;
    let mut joined = String::new();
    let mut role = None;
    while !a.stop_service.load(SeqCst) && a.settings.load(SeqCst) == epoch {
        let Some(frame) = audio.read()? else {
            thread::sleep(Duration::from_millis(4));
            continue;
        };
        if !ready {
            let mut l = a.live.lock().unwrap();
            l.ready = true;
            l.audio_error.clear();
            ready = true;
        }
        let current = a.chat_epoch.load(SeqCst);
        if current != chat_epoch {
            // Invalidate old recognitions without reopening the audio device.
            // Discard the rest of a sentence that started in the previous chat.
            chat_epoch = current;
            call += 1;
            pending = 0;
            discard_segment = seg.speaking() || seg.candidate();
            if !discard_segment {
                seg = segment();
            }
            stream = None;
            sample.clear();
            joined.clear();
            role = None;
            paused = None;
        }
        let cmd = control.try_recv().ok();
        let playing = audio.playing();
        let busy = a.live.lock().unwrap().busy;
        let timed_out = active
            && !playing
            && !busy
            && pending == 0
            && !seg.speaking()
            && a.unsaid.load(SeqCst) == 0
            && last.elapsed() >= idle;
        if matches!(cmd, Some(Control::Enroll)) {
            let _guard = a.dispatch.lock().unwrap();
            a.stop();
            return Ok(true);
        }
        if timed_out || matches!(cmd, Some(Control::Hang)) {
            let _guard = a.dispatch.lock().unwrap();
            a.guest.lock().unwrap().clear();
            active = false;
            wake_guard.after_hangup(&mut wake);
            discard_segment = false;
            role = None;
            call += 1;
            pending = 0;
            stream = None;
            seg = segment();
            joined.clear();
            sample.clear();
            a.stop();
        } else if !active
            && (matches!(cmd, Some(Control::Call))
                || (wake_guard.listen(playing) && wake.feed(&frame).map_err(|e| e.to_string())?))
        {
            let _guard = a.dispatch.lock().unwrap();
            a.guest.lock().unwrap().clear();
            {
                let mut live = a.live.lock().unwrap();
                live.who.clear();
                live.error.clear();
            }
            active = true;
            call += 1;
            last = Instant::now();
            let n = a.stop();
            if field(c, "tts_key").trim().is_empty() || field(c, "chat_key").trim().is_empty() {
                chime(&mut audio)?;
                cue = true;
                rev = n;
            } else {
                greetings.start(a, n);
            }
        }
        if a.rev.load(SeqCst) != rev {
            rev = a.rev.load(SeqCst);
            audio.stop();
            paused = None;
        }
        if active {
            let voiced = detector.voiced(&frame, playing)?;
            if voiced || playing || pending > 0 || busy || a.unsaid.load(SeqCst) > 0 {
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
                if paused.is_none() {
                    paused = Some(audio.pause_reply())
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
                if work.try_send((call, u)).is_ok() {
                    pending += 1;
                } else {
                    a.error("识别队列繁忙，请重试")
                }
            }
        }
        while let Ok((id, res)) = answers.try_recv() {
            if id != call {
                continue;
            }
            pending -= 1;
            match res {
                Ok((who, text)) if !text.trim().is_empty() => {
                    if role != Some(who) {
                        a.guest.lock().unwrap().reset_context();
                        joined.clear()
                    }
                    role = Some(who);
                    joined.push_str(text.trim());
                }
                Err(e) if e.to_string() != voice_core::NO_SPEECH => a.error(e),
                _ => {}
            }
        }
        if pending == 0 && !seg.speaking() && !seg.candidate() {
            if !joined.is_empty() {
                paused = None;
                audio.stop();
                if let Err(e) = dialog::submit(
                    a,
                    &joined,
                    role.unwrap_or(Who::Unknown),
                    dialog::Origin::Voice(chat_epoch),
                    false,
                ) {
                    a.error(e)
                }
                joined.clear();
                rev = a.rev.load(SeqCst);
            } else if let Some(saved) = paused.take() {
                audio.resume_reply(saved);
            }
        }
        if !audio.playing() && paused.is_none() && !seg.speaking() && pending == 0 {
            let next = clips
                .try_recv()
                .ok()
                .inspect(|_| {
                    a.unsaid.fetch_sub(1, SeqCst);
                })
                .or_else(|| {
                    if active && !seg.candidate() {
                        greetings.take(a)
                    } else {
                        None
                    }
                });
            if let Some(clip) = next {
                if clip.speech.rev == a.rev.load(SeqCst) {
                    last = Instant::now();
                    if clip.speech.text.is_empty() {
                        a.guest.lock().unwrap().clear();
                        role = None;
                        seg = segment();
                        active = false;
                        wake_guard.after_hangup(&mut wake);
                        call += 1;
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
        let mut l = a.live.lock().unwrap();
        l.active = active;
        cue &= audio.playing();
        l.speaking = !cue && audio.playing();
        l.phase = active.then(|| {
            Phase::classic(
                seg.speaking(),
                pending > 0 || !joined.is_empty(),
                l.who != Who::Admin.label() && (l.busy || a.unsaid.load(SeqCst) > 0),
                l.speaking,
            )
        });
        l.mouth = if l.speaking { audio.level() } else { 0 };
        l.emotion = if l.speaking {
            mood.clone()
        } else if l.busy {
            "thinking".into()
        } else {
            "neutral".into()
        };
        l.strength = if l.speaking { strength } else { 0 };
    }
    Ok(false)
}
#[cfg(test)]
#[path = "voice_tests.rs"]
mod tests;
