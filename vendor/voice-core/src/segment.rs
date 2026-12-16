//! The capture clock is the microphone (20 ms frames), not the UI polling rate.
//! Files close early to overlap the user's pause. Streams stay open through
//! short hesitations and hand off audio as it arrives, including quiet frames.
use crate::{audio::Frame, STREAM_CHUNK as BLOCK};
use std::collections::VecDeque;

const PRE_ROLL: usize = 16;
const ONSET: usize = 3;
const TAIL: usize = 6;
pub const MAX_SAMPLES: usize = 30 * 16_000;
const STREAM_FRAMES: usize = 120 * 50;

#[derive(Default)]
pub struct Segment {
    lead: VecDeque<Frame>,
    samples: Vec<i16>,
    hot: usize,
    quiet: usize,
    elapsed: usize,
    streaming: bool,
}
pub enum Change {
    Start,
    End { pcm: Vec<i16>, silence: usize },
    None,
}

impl Segment {
    pub fn streaming() -> Self {
        Self {
            streaming: true,
            ..Self::default()
        }
    }
    pub fn speaking(&self) -> bool {
        self.elapsed != 0
    }
    pub fn candidate(&self) -> bool {
        self.hot > 0
    }
    /// End a discarded segment at the next break. Retain only unsent
    /// quiet frames and any candidate onset as pre-roll, and return the
    /// number of quiet frames already elapsed.
    pub fn close_at_break(&mut self, next_active: bool) -> Option<usize> {
        if !self.speaking() || (self.quiet == 0 && next_active) {
            return None;
        }
        let frames = self.samples.as_chunks::<320>().0;
        let keep = self.quiet.min(frames.len()).min(PRE_ROLL);
        self.lead.extend(&frames[frames.len() - keep..]);
        self.samples.clear();
        self.hot = self.hot.min(keep);
        self.elapsed = 0;
        Some(std::mem::take(&mut self.quiet))
    }
    // The initial pre-roll may be longer than one block. Keep its remainder.
    pub fn take_block(&mut self) -> Option<Vec<i16>> {
        if !self.streaming || self.samples.len() < BLOCK {
            return None;
        }
        let mut tail = Vec::with_capacity(BLOCK);
        tail.extend_from_slice(&self.samples[BLOCK..]);
        let mut block = std::mem::replace(&mut self.samples, tail);
        block.truncate(BLOCK);
        Some(block)
    }
    pub fn update(&mut self, frame: &Frame, active: bool, pause: usize) -> Change {
        self.hot = if active { self.hot + 1 } else { 0 };
        if !self.speaking() {
            if self.lead.len() == PRE_ROLL {
                self.lead.pop_front();
            }
            self.lead.push_back(*frame);
            if self.hot < ONSET {
                return Change::None;
            }
            self.samples.reserve(PRE_ROLL * 320);
            for f in self.lead.drain(..) {
                self.samples.extend_from_slice(&f);
            }
            self.elapsed = ONSET;
            return Change::Start;
        }
        self.samples.extend_from_slice(frame);
        self.elapsed += 1;
        // A click (one or two positive frames) must not restart the pause.
        // If speech is just starting, wait for the third frame before cutting.
        self.quiet = if self.hot >= ONSET { 0 } else { self.quiet + 1 };
        let (cut, at_limit) = if self.streaming {
            (pause, self.elapsed >= STREAM_FRAMES)
        } else {
            let short = self.elapsed - self.quiet < 23;
            (
                pause.min(if short { 21 } else { 30 }),
                self.samples.len() >= MAX_SAMPLES,
            )
        };
        if !at_limit && (self.quiet < cut || self.candidate()) {
            return Change::None;
        }
        let silence = self.quiet;
        let mut pcm = std::mem::take(&mut self.samples);
        if !self.streaming && !self.candidate() {
            pcm.truncate(pcm.len().saturating_sub(silence.saturating_sub(TAIL) * 320));
        }
        self.hot = 0;
        self.quiet = 0;
        self.elapsed = 0;
        Change::End { pcm, silence }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_stream_waits_for_a_break_and_never_replays_uploaded_samples() {
        let mut s = Segment::streaming();
        for n in 1..=10 {
            s.update(&[n; 320], true, 50);
        }
        assert_eq!(s.take_block().unwrap().len(), BLOCK);
        assert_eq!(s.close_at_break(true), None);
        s.update(&[11; 320], true, 50);
        s.update(&[12; 320], false, 50);
        s.update(&[13; 320], true, 50);
        assert_eq!(s.close_at_break(true), Some(2));
        assert!(!s.speaking() && s.candidate());
        assert!(matches!(s.update(&[14; 320], true, 50), Change::None));
        assert!(matches!(s.update(&[15; 320], true, 50), Change::Start));
        assert_eq!(
            s.samples,
            (12..=15).flat_map(|n| [n; 320]).collect::<Vec<_>>()
        );
    }
    #[test]
    fn streaming_keeps_pre_roll_and_all_samples_across_a_hesitation() {
        let mut s = Segment::streaming();
        let mut audio = Vec::new();
        let mut starts = 0;
        // More than a file's cutoff but shorter than a 1 s user pause.
        for i in 0..150 {
            let voiced = (30..52).contains(&i) || (94..100).contains(&i);
            match s.update(&[i; 320], voiced, 50) {
                Change::Start => starts += 1,
                Change::End { pcm, silence } => {
                    assert_eq!((i, silence), (149, 50));
                    assert!(pcm.len() <= BLOCK);
                    audio.extend(pcm);
                }
                Change::None => {}
            }
            if let Some(chunk) = s.take_block() {
                assert_eq!(chunk.len(), BLOCK);
                audio.extend(chunk);
            }
        }
        assert_eq!(starts, 1);
        assert!(!s.speaking());
        assert_eq!(audio, (17..150).flat_map(|i| [i; 320]).collect::<Vec<_>>());
    }

    #[test]
    fn long_stream_does_not_buffer_a_whole_recording_or_end_at_file_limit() {
        let mut s = Segment::streaming();
        let mut samples = 0;
        for frame in 1..=STREAM_FRAMES {
            let change = s.update(&[21; 320], true, 25);
            if let Change::End { pcm, silence } = change {
                assert_eq!(frame, STREAM_FRAMES);
                assert_eq!(silence, 0);
                samples += pcm.len();
            }
            if let Some(chunk) = s.take_block() {
                samples += chunk.len();
            }
            assert!(s.samples.len() < BLOCK);
        }
        assert_eq!(samples, STREAM_FRAMES * 320);
        assert!(!s.speaking());
    }

    #[test]
    fn short_phrase_and_noise_tail() {
        let mut s = Segment::default();
        for _ in 0..1000 {
            assert!(matches!(s.update(&[1; 320], false, 25), Change::None))
        }
        for _ in 0..2 {
            s.update(&[20; 320], true, 25);
        }
        assert!(matches!(s.update(&[20; 320], true, 25), Change::Start));
        for i in 1..21 {
            assert!(matches!(
                s.update(&[4; 320], matches!(i % 8, 3 | 4), 25),
                Change::None
            ));
        }
        let Change::End { pcm, silence } = s.update(&[4; 320], false, 25) else {
            panic!()
        };
        assert_eq!(silence, 21);
        assert_eq!(pcm.len(), 22 * 320);
        assert!(!s.speaking())
    }
    #[test]
    fn onset_at_cutoff_is_not_split_and_continuous_speech_is_bounded() {
        let mut s = Segment::default();
        for _ in 0..50 {
            s.update(&[1; 320], true, 50);
        }
        for _ in 0..29 {
            s.update(&[0; 320], false, 50);
        }
        for _ in 79..1499 {
            assert!(matches!(s.update(&[1; 320], true, 50), Change::None));
        }
        let Change::End { pcm, silence } = s.update(&[1; 320], true, 50) else {
            panic!()
        };
        assert_eq!(pcm.len(), MAX_SAMPLES);
        assert_eq!(silence, 0);
        assert!(!s.speaking());
    }
}
