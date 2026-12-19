//! Shared behavior for classic calls, realtime calls and scheduled notices.
//! This module has no audio device, controller, network or application handle.
use crate::{db, events, field, voice::Phase, Live, R, V};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

const MAX_NOTICES: usize = 64;
const MAX_NOTICE_BYTES: usize = 384_000;
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Update,
    Reminder,
}

#[derive(Default)]
struct Notices {
    queue: VecDeque<(Priority, String)>,
    active: bool,
}

pub struct Manager {
    live: Arc<Mutex<Live>>,
    events: Arc<events::Bus>,
    notices: Mutex<Notices>,
}
pub struct Playback<'a> {
    pub mood: &'a str,
    pub mouth: u32,
    pub strength: u8,
}
pub struct Frame<'a> {
    pub phase: Option<Phase>,
    pub thinking: bool,
    pub playback: Option<Playback<'a>>,
}

impl Frame<'_> {
    // Compare borrowed labels before writing. Idle audio frames allocate nothing.
    pub(crate) fn apply(self, l: &mut Live) -> bool {
        let speaking = self.playback.is_some();
        let (mood, mouth, strength) = match self.playback {
            Some(p) => (p.mood, p.mouth, p.strength),
            None if self.thinking => ("thinking", 0, 0),
            None => ("neutral", 0, 0),
        };
        let active = self.phase.is_some();
        if l.ready
            && l.audio_error.is_empty()
            && l.active == active
            && l.phase == self.phase
            && l.speaking == speaking
            && l.mouth == mouth
            && l.strength == strength
            && l.emotion == mood
        {
            return false;
        }
        l.ready = true;
        l.audio_error.clear();
        l.active = active;
        l.phase = self.phase;
        l.speaking = speaking;
        l.mouth = mouth;
        l.strength = strength;
        if l.emotion != mood {
            mood.clone_into(&mut l.emotion);
        }
        true
    }
}
pub(super) fn reset_status(l: &mut Live) {
    l.ready = false;
    l.active = false;
    l.phase = None;
    l.speaking = false;
    l.mouth = 0;
    l.strength = 0;
    l.emotion = "neutral".into();
}

impl Manager {
    pub fn new(live: Arc<Mutex<Live>>, events: Arc<events::Bus>) -> Self {
        Self {
            live,
            events,
            notices: Default::default(),
        }
    }
    pub fn publish(&self, frame: Frame<'_>, current: impl FnOnce() -> bool) {
        let mut l = self.live.lock().unwrap();
        if current() && l.reduce(crate::Event::Audio(frame)) {
            drop(l);
            self.events.signal()
        }
    }
    pub fn post(&self, d: &db::Store, s: &str, priority: Priority) -> R<()> {
        let message = if s.chars().take(81).count() > 80 {
            format!("{}…", s.chars().take(79).collect::<String>())
        } else {
            s.into()
        };
        self.live
            .lock()
            .unwrap()
            .reduce(crate::Event::Notice(message));
        self.events.signal();
        if may_notify(d, &d.setting()?)? {
            self.notices.lock().unwrap().defer(s, priority)?;
        }
        Ok(())
    }
    pub fn clear(&self) -> bool {
        let mut n = self.notices.lock().unwrap();
        n.queue.clear();
        std::mem::take(&mut n.active)
    }
    // Lock order when transferring to speech is speech -> notices. No DB,
    // dispatch or playback calls while holding notices. An interrupted item
    // stays at the front until a later successful transfer and drain.
    pub fn interrupt(&self) {
        self.notices.lock().unwrap().active = false;
    }
    pub fn drained(&self) -> bool {
        let mut n = self.notices.lock().unwrap();
        if std::mem::take(&mut n.active) {
            n.queue.pop_front();
        }
        !n.queue.is_empty()
    }
    pub fn start(&self, append: impl FnOnce(&str) -> R<()>) -> R<()> {
        let mut n = self.notices.lock().unwrap();
        if !n.active {
            if let Some((_, text)) = n.queue.front() {
                append(text)?;
                n.active = true;
            }
        }
        Ok(())
    }
}
impl Notices {
    fn defer(&mut self, text: &str, priority: Priority) -> R<()> {
        let text = text.replace("**", "");
        if text.trim().is_empty() {
            return Ok(());
        }
        if let Some(index) = self.queue.iter().position(|(_, s)| s == &text) {
            if priority == Priority::Update
                || self.queue[index].0 == Priority::Reminder
                || (index == 0 && self.active)
            {
                return Ok(());
            }
            // Promote an identical pending update when its reminder becomes due.
            self.queue.remove(index);
        }
        if self.queue.len() >= MAX_NOTICES || text.len() > MAX_NOTICE_BYTES {
            return Err("待播报通知过多，请查看任务记录".into());
        }
        let pos = if priority == Priority::Reminder {
            self.queue
                .iter()
                .enumerate()
                .skip(usize::from(self.active))
                .find(|(_, v)| v.0 == Priority::Update)
                .map_or(self.queue.len(), |p| p.0)
        } else {
            self.queue.len()
        };
        self.queue.insert(pos, (priority, text));
        Ok(())
    }
}
pub(crate) fn notifications_enabled(c: &V) -> bool {
    c["voice"] == true
        && c["engine"] != "seeduplex"
        && c["notify"] == true
        && !field(c, "tts_key").trim().is_empty()
}

pub(crate) fn may_notify(d: &db::Store, c: &V) -> R<bool> {
    if !notifications_enabled(c) {
        return Ok(false);
    }
    outside_quiet_hours(d, c)
}

pub(crate) fn outside_quiet_hours(d: &db::Store, c: &V) -> R<bool> {
    let local = d.local_time(db::now())?;
    let hour = local.get(11..13).ok_or("设备时间无效")?.parse::<u64>()?;
    Ok(!quiet(c, hour))
}

fn quiet(cfg: &V, hour: u64) -> bool {
    let start = cfg["quiet_start"].as_u64().unwrap_or_default();
    let end = cfg["quiet_end"].as_u64().unwrap_or_default();
    if start <= end {
        (start..end).contains(&hour)
    } else {
        hour >= start || hour < end
    }
}

#[test]
fn quiet_crosses_midnight_and_reminders_precede_updates() -> R<()> {
    let c = serde_json::json!({"quiet_start":22,"quiet_end":7});
    for h in 0..24 {
        assert_eq!(quiet(&c, h), !(7..22).contains(&h));
    }
    let mut q = Notices::default();
    q.defer("任务完成", Priority::Update)?;
    q.defer("任务完成", Priority::Update)?;
    q.defer("到时", Priority::Reminder)?;
    assert_eq!(q.queue.len(), 2);
    assert_eq!(q.queue[0].1, "到时");
    Ok(())
}

#[test]
fn interrupted_and_failed_notices_remain_pending() -> R<()> {
    let b = Manager::new(Default::default(), Default::default());
    let push = |text, priority| b.notices.lock().unwrap().defer(text, priority);
    push("甲", Priority::Update)?;
    push("乙", Priority::Update)?;
    push("丙", Priority::Update)?;
    b.start(|s| {
        assert_eq!(s, "甲");
        Ok(())
    })?;
    push("丙", Priority::Reminder)?;
    b.start(|_| panic!("already speaking"))?;
    b.interrupt();
    assert!(b.drained());
    assert!(b.start(|_| Err("busy".into())).is_err());
    for s in ["甲", "丙", "乙"] {
        b.start(|text| {
            assert_eq!(text, s);
            Ok(())
        })?;
        assert_eq!(b.drained(), s != "乙");
    }
    assert!(!b.clear());
    Ok(())
}
#[test]
fn ignore_stale_and_duplicate_frames_but_publish_strength() {
    let b = Manager::new(Default::default(), Default::default());
    let frame = |strength| Frame {
        phase: Some(Phase::Speaking),
        thinking: false,
        playback: Some(Playback {
            mouth: 7,
            strength,
            mood: "happy",
        }),
    };
    b.publish(frame(10), || false);
    assert!(!b.live.lock().unwrap().ready);
    b.publish(frame(10), || true);
    let mut l = b.live.lock().unwrap();
    assert!(!frame(10).apply(&mut l));
    assert!(frame(20).apply(&mut l));
    assert_eq!(l.strength, 20);
    assert!(Frame {
        phase: None,
        thinking: false,
        playback: None
    }
    .apply(&mut l));
    assert!(!l.active && !l.speaking);
    assert_eq!((l.strength, l.mouth), (0, 0));
    assert_eq!(l.emotion, "neutral");
}
