//! Synchronous transitions, then a coalescible wake-up. Never call into storage,
//! devices, the model or user code while reducing an event.
use super::*;
use serde::Serialize;
mod tone;
pub use tone::Tone;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Turn(u64),
    Job(i64, i64),
}

#[derive(Default, Serialize)]
pub struct Flow {
    #[serde(skip)]
    tone_blocked_until: u64,
    pub sequence: u64,
    pub audio_faults: u64,
    pub audio_recoveries: u64,
    #[serde(skip)]
    recovering: bool,
    pub mcp: Option<&'static str>,
    pub foreground: Option<Progress>,
    pub jobs: Vec<Progress>,
    pub last_turn: Option<&'static str>,
    pub last_job: Option<&'static str>,
}
#[derive(Serialize)]
pub struct Progress {
    #[serde(skip)]
    lane: Lane,
    source: &'static str,
    stage: &'static str,
    tool: Option<String>,
    round: usize,
    plan: Option<(usize, usize)>,
    calls: usize,
    reused: usize,
    last_result: Option<&'static str>,
}
impl Progress {
    fn new(lane: Lane, source: &'static str) -> Self {
        Self {
            lane,
            source,
            stage: "准备中",
            tool: None,
            round: 0,
            plan: None,
            calls: 0,
            reused: 0,
            last_result: None,
        }
    }
}
pub enum Event<'a> {
    Advance(u64, Option<bool>),
    Expression(u64, &'a str, u8),
    ForgetTone,
    Discovery(u64, &'static str),
    Claimed(i64, i64),
    Model(Lane, usize),
    PlanProgress(Lane, usize, usize),
    Tool(Lane, &'a str),
    Result(Lane, &'static str),
    Finish(Lane, &'static str),
    Audio(behavior::Frame<'a>),
    AudioReset(String),
    EnrollmentStarted,
    EnrollmentFinished(Option<String>),
    ClearError,
    DismissHint(u64, &'a str),
    Notice(String),
    Error(String),
}
impl Flow {
    pub fn available(&self) -> bool {
        self.jobs.len() < 2
    }
    fn progress(&mut self, lane: Lane) -> Option<&mut Progress> {
        match lane {
            Lane::Turn(_) => self.foreground.as_mut().filter(|p| p.lane == lane),
            Lane::Job(..) => self.jobs.iter_mut().find(|p| p.lane == lane),
        }
    }
}
impl Live {
    pub fn reduce(&mut self, event: Event<'_>) -> bool {
        use Event::*;
        let f = &mut self.flow;
        match event {
            Advance(rev, source) => {
                if rev <= self.turn {
                    return false;
                }
                self.turn = rev;
                if f.foreground.take().is_some() {
                    f.last_turn = Some("已取消");
                }
                if let Some(voice) = source {
                    f.mcp = None;
                    f.foreground = Some(Progress::new(
                        Lane::Turn(rev),
                        if voice { "语音" } else { "文字" },
                    ));
                    self.error.clear();
                }
            }
            Expression(rev, label, level) => {
                if rev <= f.tone_blocked_until || f.progress(Lane::Turn(rev)).is_none() {
                    return false;
                }
                self.tone.observe(label, level, std::time::Instant::now());
            }
            Discovery(rev, status) => {
                if f.progress(Lane::Turn(rev)).is_none() {
                    return false;
                }
                f.mcp = Some(status);
            }
            ForgetTone => {
                // A reply already in flight belongs to the old persona.
                f.tone_blocked_until = self.turn;
                self.tone = Default::default();
            }
            Claimed(id, version) => {
                let lane = Lane::Job(id, version);
                if !f.available() || f.progress(lane).is_some() {
                    return false;
                }
                f.jobs.push(Progress::new(lane, "后台"));
            }
            PlanProgress(lane, done, total) => {
                let Some(p) = f.progress(lane) else {
                    return false;
                };
                p.plan = Some((done, total));
            }
            Model(lane, round) => {
                let Some(p) = f.progress(lane) else {
                    return false;
                };
                p.stage = "请求模型";
                p.round = round;
                p.tool = None;
            }
            Tool(lane, name) => {
                let Some(p) = f.progress(lane) else {
                    return false;
                };
                p.stage = "工具执行";
                p.tool = Some(name.into());
            }
            Result(lane, status) => {
                let Some(p) = f.progress(lane) else {
                    return false;
                };
                p.stage = "处理回执";
                p.calls += 1;
                p.reused += usize::from(status == "已复用");
                p.last_result = Some(status);
            }
            Finish(lane, status) => {
                if f.progress(lane).is_none() {
                    return false;
                }
                match lane {
                    Lane::Turn(_) => {
                        f.foreground = None;
                        f.last_turn = Some(status);
                        if status != "完成" {
                            self.tone = Default::default();
                        }
                    }
                    Lane::Job(..) => {
                        f.jobs.retain(|p| p.lane != lane);
                        f.last_job = Some(status);
                    }
                }
            }
            Audio(frame) => {
                if !frame.apply(self) {
                    return false;
                }
                if self.flow.recovering {
                    self.flow.recovering = false;
                    self.flow.audio_recoveries += 1;
                }
            }
            AudioReset(error) => {
                if !error.is_empty() && !f.recovering {
                    f.audio_faults += 1;
                    f.recovering = true;
                }
                behavior::reset_status(self);
                self.audio_error = error;
            }
            EnrollmentStarted => {
                self.enrolling = true;
                self.error.clear();
                self.notice = "请连续说话 4 秒".into();
            }
            EnrollmentFinished(error) => {
                self.enrolling = false;
                if let Some(error) = error {
                    if self.notice == "请连续说话 4 秒" {
                        self.notice.clear();
                    }
                    self.error = error;
                } else {
                    self.notice = "声纹已保存，已启用身份判断".into();
                }
            }
            ClearError => self.error.clear(),
            DismissHint(rev, hint) => {
                if self.turn != rev || self.error != hint {
                    return false;
                }
                self.error.clear();
            }
            Notice(message) => self.notice = message,
            Error(error) => self.error = error,
        }
        self.flow.sequence = self.flow.sequence.wrapping_add(1);
        true
    }
}
impl App {
    pub fn emit(&self, event: Event<'_>) {
        let changed = self.live.lock().unwrap().reduce(event);
        if changed {
            self.events.signal()
        }
    }
}

#[test]
fn repeated_audio_errors_count_once_until_a_good_frame() {
    let mut l = Live::default();
    let frame = || {
        Event::Audio(behavior::Frame {
            phase: None,
            thinking: false,
            playback: None,
        })
    };
    for n in 1..=2 {
        l.reduce(Event::AudioReset("无响应".into()));
        l.reduce(Event::AudioReset("仍在等待".into()));
        assert_eq!(l.flow.audio_faults, n);
        assert_eq!(l.flow.audio_recoveries, n - 1);
        assert!(l.reduce(frame()));
        assert!(!l.reduce(frame()));
        assert_eq!(l.flow.audio_recoveries, n);
        assert!(l.audio_error.is_empty() && l.ready);
    }
}

#[test]
fn lanes_are_independent_and_late_events_cannot_resurrect_work() {
    use Event::*;
    let mut l = Live::default();
    let first = Lane::Turn(1);
    assert!(l.reduce(Advance(1, Some(false))));
    assert!(l.reduce(Model(first, 1)));
    assert!(l.reduce(Claimed(21, 4)));
    assert!(l.reduce(Claimed(22, 6)));
    assert!(!l.reduce(Claimed(23, 7)));
    assert!(l.reduce(Advance(2, Some(true))));
    let seq = l.flow.sequence;
    assert!(!l.reduce(Finish(first, "完成")));
    assert!(!l.reduce(Tool(first, "save_file")));
    assert!(!l.reduce(Finish(Lane::Job(21, 3), "完成")));
    assert_eq!(seq, l.flow.sequence);
    assert!(l.reduce(AudioReset("disconnected".into())));
    assert_eq!(l.flow.foreground.as_ref().unwrap().source, "语音");
    assert!(l.reduce(Finish(Lane::Job(21, 4), "部分完成")));
    assert!(l.flow.available());
    assert_eq!(l.flow.jobs.len(), 1);
    assert!(l.reduce(Advance(3, None)));
    assert!(l.flow.foreground.is_none());
    assert_eq!(l.flow.jobs.len(), 1);
}
