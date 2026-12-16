//! Guest-only voice transport. Only a wake/button connects; no LLM tools or
//! private context. Dropping a call discards both queues and closes the socket.
use super::*;
use tungstenite::Message;
use voice_core::audio::{power, Frame};
mod farewell;
mod protocol;

pub(crate) const VOICES: [(&str, &str); 4] = [
    ("zh_female_vv_uranus_bigtts", "Vivi · 女声"),
    ("zh_female_xiaohe_uranus_bigtts", "小何 · 女声"),
    ("zh_male_m191_uranus_bigtts", "云舟 · 男声"),
    ("zh_male_taocheng_uranus_bigtts", "小天 · 男声"),
];

struct Session {
    key: String,
    name: String,
    prompt: String,
    voice: String,
}
impl Session {
    fn new(c: &V) -> R<Self> {
        let key = field(c, "seed_key").trim();
        if key.is_empty() {
            return Err("请先在设置填写豆包实时语音 API Key".into());
        }
        let name = field(c, "name").to_owned();
        let prompt=format!("你叫{name}。{} 这是访客实时通话。只说简短自然的中文，不要朗读控制词、标签或动作。用户明确道别时只说一句道别。没有文件、系统、任务或联网工具，不能声称已完成这些操作。",field(c,"persona"));
        Ok(Self {
            key: key.into(),
            name,
            prompt,
            voice: field(c, "seed_voice").into(),
        })
    }
}

// Local expression hints adapted from HotDog src/seed_state.rs.
fn seed_mood(user: &str, reply: &str) -> &'static str {
    let has = |s: &str, words: &[&str]| words.iter().any(|w| s.contains(w));
    if has(user, &["难过", "好累", "伤心", "心情不好", "失眠", "害怕"])
        || has(reply, &["抱抱", "别担心", "陪着你", "辛苦了", "慢慢来"])
    {
        "sad"
    } else if has(reply, &["晚安", "好梦", "困了"]) {
        "sleepy"
    } else if has(reply, &["没想到", "不得了", "哇！", "居然"]) {
        "surprised"
    } else if has(reply, &["哈哈", "嘿嘿", "逗你", "猜猜"]) {
        "playful"
    } else if has(
        reply,
        &["恭喜", "太棒", "真好", "开心", "再见", "下次见", "记住"],
    ) {
        "happy"
    } else {
        "neutral"
    }
}

enum Event {
    State(V),
    Audio(Vec<u8>),
    End(R<()>),
}
struct Link {
    stop: Arc<AtomicBool>,
    mic: Receiver<Message>,
    out: SyncSender<Event>,
}
impl protocol::Peer for Link {
    fn closed(&self) -> bool {
        self.stop.load(SeqCst)
    }
    fn incoming(&mut self) -> R<Option<Message>> {
        match self.mic.try_recv() {
            Ok(m) => Ok(Some(m)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Ok(Some(Message::Close(None))),
        }
    }
    fn emit(&mut self, event: V) -> R<()> {
        Ok(self.out.send(Event::State(event))?)
    }
    fn audio(&mut self, bytes: Vec<u8>) -> R<()> {
        Ok(self.out.send(Event::Audio(bytes))?)
    }
}

struct Call {
    stop: Arc<AtomicBool>,
    mic: SyncSender<Message>,
    events: Receiver<Event>,
    pending: VecDeque<Frame>,
    epoch: u64,
    rev: u64,
    phase: Phase,
    mood: String,
    idle: Duration,
    deadline: Instant,
    waiting: bool,
    done: Option<bool>,
    draining: bool,
}
impl Drop for Call {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst)
    }
}

impl Call {
    fn connect(a: &App, c: &V) -> R<Self> {
        let session = Session::new(c)?;
        let (mic, input) = mpsc::sync_channel(12);
        let (out, events) = mpsc::sync_channel(48);
        let stop = Arc::new(AtomicBool::new(false));
        let mut link = Link {
            stop: stop.clone(),
            mic: input,
            out,
        };
        let epoch = a.chat_epoch.load(SeqCst);
        let rev = a.rev.load(SeqCst);
        thread::Builder::new()
            .name("hotcat-realtime".into())
            .spawn(move || {
                let result = protocol::call(
                    &session,
                    &mut link,
                    #[cfg(test)]
                    None,
                );
                let _ = link.out.send(Event::End(result));
            })?;
        Ok(Self {
            stop,
            mic,
            events,
            pending: VecDeque::new(),
            epoch,
            rev,
            phase: Phase::Connecting,
            mood: "neutral".into(),
            idle: Duration::from_secs(c["idle"].as_u64().unwrap_or(30)),
            deadline: Instant::now() + Duration::from_secs(25),
            waiting: false,
            done: None,
            draining: false,
        })
    }
    fn reset_timer(&mut self, idle: bool) {
        self.waiting = idle;
        self.deadline = Instant::now()
            + if idle {
                self.idle
            } else {
                Duration::from_secs(35)
            };
    }
    fn tick(&mut self, a: &App, audio: &mut Audio<Cat>, frame: Frame) -> R<bool> {
        if self.epoch != a.chat_epoch.load(SeqCst) || self.rev != a.rev.load(SeqCst) {
            return Ok(false);
        }
        if self.draining {
            return Ok(audio.playing());
        }
        for _ in 0..32 {
            let event = match self.events.try_recv() {
                Ok(e) => e,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => return Err("豆包实时连接中断".into()),
            };
            match event {
                Event::End(r) => {
                    r?;
                    return Ok(false);
                }
                Event::Audio(bytes) => {
                    let pcm = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(i16::from_le_bytes)
                        .collect::<Vec<_>>();
                    audio.enqueue(&pcm, 24000)?;
                    self.reset_timer(false);
                }
                Event::State(e) => match field(&e, "type") {
                    "ready" => {
                        self.phase = self.phase.realtime("ready");
                        self.reset_timer(true);
                    }
                    "record" | "ask" | "idle" => {
                        self.phase = self.phase.realtime(field(&e, "type"));
                        audio.stop();
                        self.done = None;
                        self.reset_timer(e["type"] == "idle");
                    }
                    "mood" => self.mood = field(&e, "value").into(),
                    "turn" => {
                        dialog::record_guest(a, self.epoch, field(&e, "user"), field(&e, "reply"))?
                    }
                    "done" => self.done = Some(e["hangup"] == true),
                    "closed" => {
                        // A graceful server close can arrive in the same tick as the
                        // final PCM frames. Drain them without uploading more audio.
                        self.draining = true;
                        return Ok(audio.playing());
                    }
                    _ => (),
                },
            }
        }
        if !audio.playing() {
            if let Some(bye) = self.done.take() {
                if bye {
                    return Ok(false);
                }
                self.phase = Phase::Listening;
                self.reset_timer(true);
            }
            if Instant::now() > self.deadline {
                return if self.waiting {
                    Ok(false)
                } else {
                    Err("实时语音响应超时".into())
                };
            }
        }
        if self.pending.len() >= 150 {
            self.pending.pop_front();
        }
        self.pending.push_back(frame);
        if self.phase != Phase::Connecting {
            while self.pending.len() > 1 && self.pending.front().is_some_and(|f| power(f) < 0.004) {
                self.pending.pop_front();
            }
            if let Some(next) = self.pending.pop_front() {
                let bytes = next
                    .iter()
                    .flat_map(|s| s.to_le_bytes())
                    .collect::<Vec<_>>();
                self.mic
                    .try_send(Message::binary(bytes))
                    .map_err(|_| "实时语音上传积压或中断")?;
            }
        }
        Ok(true)
    }
}

pub(super) fn run(a: &Arc<App>, c: &V, epoch: u64, control: &Receiver<Control>) -> R<bool> {
    let mut audio = Audio::<Cat>::open_filtered(None)?;
    let mut wake = Wake::new(field(c, "wake")).map_err(|e| e.to_string())?;
    let mut guard = WakeGuard::default();
    let mut call: Option<Call> = None;
    while !a.stop_service.load(SeqCst) && a.settings.load(SeqCst) == epoch {
        let Some(frame) = audio.read()? else {
            thread::sleep(Duration::from_millis(4));
            continue;
        };
        let cmd = control.try_recv().ok();
        if let Some(link) = call.as_mut() {
            let cont = if matches!(cmd, Some(Control::Hang)) {
                false
            } else {
                link.tick(a, &mut audio, frame).unwrap_or_else(|e| {
                    a.error(e);
                    false
                })
            };
            if !cont {
                call = None;
                audio.stop();
                guard.after_hangup(&mut wake);
                a.guest.lock().unwrap().clear();
            }
        } else if matches!(cmd, Some(Control::Call))
            || (guard.listen(false) && wake.feed(&frame).map_err(|e| e.to_string())?)
        {
            let _dispatch = a.dispatch.lock().unwrap();
            if epoch != a.settings.load(SeqCst) {
                break;
            }
            a.stop();
            a.guest.lock().unwrap().clear();
            a.live.lock().unwrap().error.clear();
            match Call::connect(a, c) {
                Ok(started) => {
                    call = Some(started);
                    super::chime(&mut audio)?;
                }
                Err(e) => {
                    a.error(e);
                    guard.after_hangup(&mut wake);
                }
            }
        }
        let mut live = a.live.lock().unwrap();
        live.ready = true;
        live.audio_error.clear();
        live.active = call.is_some();
        if live.active {
            live.who = "访客".into();
        }
        live.phase = call
            .as_ref()
            .map(|c| c.phase.with_playback(audio.playing()));
        live.speaking = live.phase == Some(Phase::Speaking);
        live.mouth = if live.speaking { audio.level() } else { 0 };
        live.strength = if live.speaking { 55 } else { 0 };
        live.emotion = call
            .as_ref()
            .filter(|_| live.speaking)
            .map(|v| v.mood.clone())
            .unwrap_or_else(|| {
                if live.phase == Some(Phase::Thinking) {
                    "thinking".into()
                } else {
                    "neutral".into()
                }
            });
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
