//! Keep text ahead of synthesis, but prefetch at most three decoded clips.
//! Cancelling a turn removes its pending text and audio in the same critical
//! section. The microphone and model streaming threads never wait for playback.
use super::*;
use std::sync::Condvar;

const MAX_BYTES: usize = 6 * 64_000; // Six model steps, each limited to 64 KB.
const MAX_NOTICES: usize = 64;

#[derive(Default)]
pub(crate) struct SpeechQueue {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<Speech>,
    bytes: usize,
    ready: VecDeque<Clip>,
    notices: VecDeque<String>,
    notifying: bool,
}

pub(crate) fn notifications_enabled(c: &V) -> bool {
    c["voice"] == true
        && c["engine"] != "seeduplex"
        && c["notify"] == true
        && !field(c, "tts_key").trim().is_empty()
}

impl State {
    fn append(&mut self, a: &App, rev: u64, text: &str, mood: &str, strength: u8) -> R<()> {
        if a.rev.load(SeqCst) != rev {
            return Err("已取消".into());
        }
        if self.bytes + text.len() > MAX_BYTES {
            return Err("待朗读内容过长".into());
        }
        self.bytes += text.len();
        // Merge short adjacent sentences only if synthesis has not started.
        // This bounds allocations even for replies consisting of tiny deltas.
        let mut rest = text;
        if let Some(last) = self.waiting.back_mut() {
            if !last.text.is_empty()
                && last.mood == mood
                && last.strength == strength
                && rest.chars().take(121).count() + last.text.chars().count() <= 120
            {
                last.text.push_str(rest);
                return Ok(());
            }
        }
        while !rest.is_empty() {
            let end = rest.char_indices().nth(120).map_or(rest.len(), |p| p.0);
            self.waiting.push_back(Speech {
                rev,
                text: rest[..end].into(),
                mood: mood.into(),
                strength,
            });
            a.unsaid.fetch_add(1, SeqCst);
            rest = &rest[end..];
        }
        Ok(())
    }
}

impl App {
    pub(crate) fn say(&self, rev: u64, text: &str, mood: &str, strength: u8) -> R<()> {
        let spoken = text.replace("**", "");
        let mut q = self.tts.state.lock().unwrap();
        q.append(self, rev, spoken.trim(), mood, strength)?;
        self.tts.changed.notify_one();
        Ok(())
    }

    pub(crate) fn finish(&self, rev: u64) -> R<()> {
        let mut q = self.tts.state.lock().unwrap();
        if self.rev.load(SeqCst) != rev {
            return Err("已取消".into());
        }
        q.waiting.push_back(Speech {
            rev,
            text: String::new(),
            mood: String::new(),
            strength: 0,
        });
        self.unsaid.fetch_add(1, SeqCst);
        self.tts.changed.notify_one();
        Ok(())
    }
}

impl SpeechQueue {
    pub(crate) fn cancel(&self, a: &App) -> u64 {
        let mut q = self.state.lock().unwrap();
        let rev = a.rev.fetch_add(1, SeqCst) + 1;
        q.waiting.clear();
        q.ready.clear();
        q.bytes = 0;
        q.notifying = false;
        a.unsaid.store(0, SeqCst);
        rev
    }

    pub(crate) fn defer(&self, text: &str) -> R<()> {
        let mut q = self.state.lock().unwrap();
        if q.notices.len() >= MAX_NOTICES || text.len() > MAX_BYTES {
            return Err("待播报通知过多，请查看任务记录".into());
        }
        if !text.trim().is_empty() {
            q.notices.push_back(text.replace("**", ""));
        }
        Ok(())
    }

    pub(super) fn clear_notices(&self) {
        self.state.lock().unwrap().notices.clear();
    }

    // Called only in standby with no playback. Keep a notice until playback
    // finishes, so a new call during synthesis defers it instead of losing it.
    pub(super) fn standby(&self, a: &App, rev: u64) {
        let mut q = self.state.lock().unwrap();
        if a.rev.load(SeqCst) != rev || a.unsaid.load(SeqCst) > 0 {
            return;
        }
        if q.notifying {
            q.notices.pop_front();
            q.notifying = false;
        }
        if let Some(text) = q.notices.front().cloned() {
            if q.append(a, rev, &text, "curious", 35).is_ok() {
                q.notifying = true;
                self.changed.notify_one();
            }
        }
    }

    pub(super) fn take(&self, a: &App) -> Option<Clip> {
        let mut q = self.state.lock().unwrap();
        let clip = q.ready.pop_front()?;
        a.unsaid.fetch_sub(1, SeqCst);
        self.changed.notify_one();
        Some(clip)
    }

    pub(super) fn synthesize(&self, a: &App) {
        while !a.stop_service.load(SeqCst) {
            let mut q = self.state.lock().unwrap();
            while q.waiting.is_empty() || q.ready.len() >= 3 {
                if a.stop_service.load(SeqCst) {
                    return;
                }
                q = self
                    .changed
                    .wait_timeout(q, Duration::from_secs(1))
                    .unwrap()
                    .0;
            }
            let speech = q.waiting.pop_front().unwrap();
            q.bytes -= speech.text.len();
            drop(q);
            let current = || !a.stop_service.load(SeqCst) && speech.rev == a.rev.load(SeqCst);
            let sound = if speech.text.is_empty() {
                Ok((vec![], 16000))
            } else {
                let text = speech.text.clone();
                let cfg = a.db().setting();
                cfg.and_then(|c| {
                    network::request(&network::TTS, current, move || providers::synth(&c, &text))
                })
            };
            let mut q = self.state.lock().unwrap();
            if current() {
                q.ready.push_back(Clip { speech, sound });
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn queued_text(&self) -> String {
        self.state
            .lock()
            .unwrap()
            .waiting
            .iter()
            .map(|s| s.text.as_str())
            .collect()
    }
}
