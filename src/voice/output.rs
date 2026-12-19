//! Keep text ahead of synthesis, but prefetch at most three decoded clips.
//! Cancelling a turn removes its pending text and audio in the same critical
//! section. The microphone and model streaming threads never wait for playback.
use super::*;
use std::sync::Condvar;

const MAX_BYTES: usize = 6 * 64_000; // Six model steps, each limited to 64 KB.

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
    failed: Option<u64>,
    segment: usize,
}

impl State {
    fn append(&mut self, a: &Runtime, rev: u64, text: &str, mood: &str, strength: u8) -> R<()> {
        if a.turn.get() != rev {
            return Err("已取消".into());
        }
        // A failed segment must not cause the rest of a story to jump ahead.
        // Keep accepting the model text so its full answer remains available.
        if self.failed == Some(rev) {
            return Ok(());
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

impl Runtime {
    pub(crate) fn say(&self, rev: u64, text: &str, mood: &str, strength: u8) -> R<()> {
        let spoken = text.replace("**", "");
        let mut q = self.tts.state.lock().unwrap();
        q.append(self, rev, spoken.trim(), mood, strength)?;
        self.tts.changed.notify_one();
        Ok(())
    }

    pub(crate) fn finish(&self, rev: u64) -> R<()> {
        let mut q = self.tts.state.lock().unwrap();
        if self.turn.get() != rev {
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

    pub(crate) fn cancel(&self, behavior: &behavior::Manager) {
        let mut q = self.tts.state.lock().unwrap();
        q.waiting.clear();
        q.ready.clear();
        q.bytes = 0;
        q.failed = None;
        q.segment = 0;
        self.unsaid.store(0, SeqCst);
        behavior.interrupt();
    }

    // Standby is called by the sole playback consumer once PCM has drained.
    // Never wait for dispatch or SQLite while holding the speech queue.
    pub(crate) fn standby(&self, a: &App, rev: u64) {
        let idle = || self.turn.get() == rev && self.pending() == 0;
        {
            let _q = self.tts.state.lock().unwrap();
            if !idle() || !a.behavior.drained() {
                return;
            }
        }
        let _guard = a.dispatch.lock().unwrap();
        if !idle() || a.sessions.busy() {
            return;
        }
        let policy = {
            let d = a.db();
            d.setting().and_then(|c| behavior::may_notify(&d, &c))
        };
        if !matches!(policy, Ok(true)) {
            a.behavior.clear();
            if let Err(e) = policy {
                a.error(e)
            }
            return;
        }
        let result = {
            let mut q = self.tts.state.lock().unwrap();
            if !idle() {
                return;
            }
            a.behavior.start(|text| {
                q.segment = 0;
                q.failed = None;
                q.append(self, rev, text, "curious", 35)?;
                self.tts.changed.notify_one();
                Ok(())
            })
        };
        if let Err(e) = result {
            a.error(e)
        }
    }

    pub(super) fn take(&self) -> Option<Clip> {
        let mut q = self.tts.state.lock().unwrap();
        let clip = q.ready.pop_front()?;
        self.unsaid.fetch_sub(1, SeqCst);
        self.tts.changed.notify_one();
        Some(clip)
    }

    pub(super) fn synthesize(&self) {
        while !self.stop_service.load(SeqCst) {
            let mut q = self.tts.state.lock().unwrap();
            while q.waiting.is_empty() || q.ready.len() >= 3 {
                if self.stop_service.load(SeqCst) {
                    return;
                }
                q = self
                    .tts
                    .changed
                    .wait_timeout(q, Duration::from_secs(1))
                    .unwrap()
                    .0;
            }
            let speech = q.waiting.pop_front().unwrap();
            q.bytes -= speech.text.len();
            drop(q);
            let current = || !self.stop_service.load(SeqCst) && speech.rev == self.turn.get();
            let sound = if speech.text.is_empty() {
                Ok((vec![], 16000))
            } else {
                let text = speech.text.clone();
                let cfg = self.settings.synthesis();
                cfg.and_then(|c| {
                    network::request(&network::TTS, current, move || providers::synth(&c, &text))
                })
            };
            let mut q = self.tts.state.lock().unwrap();
            if current() {
                q.segment += 1;
                let sound = sound.map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {
                    q.failed = Some(speech.rev);
                    let waiting = q.waiting.len();
                    q.waiting.retain(|s| s.text.is_empty());
                    self.unsaid.fetch_sub(waiting - q.waiting.len(), SeqCst);
                    q.bytes = 0;
                    format!("第 {} 段合成中断，后续朗读已停止 · {e}", q.segment).into()
                });
                q.ready.push_back(Clip { speech, sound });
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn queued_text(&self) -> String {
        self.tts
            .state
            .lock()
            .unwrap()
            .waiting
            .iter()
            .map(|s| s.text.as_str())
            .collect()
    }
}
