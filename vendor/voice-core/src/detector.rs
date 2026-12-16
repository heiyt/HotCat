//! Frame-level speech detection. Segment confirms sustained onsets.
use crate::{
    audio::{power, Frame},
    vad::Vad,
    Result,
};

pub struct Detector {
    vad: Vad,
    floor: f32,
    threshold: f32,
}

impl Detector {
    pub fn new(sensitivity: Option<u64>) -> Result<Self> {
        Ok(Self {
            vad: Vad::new()?,
            floor: 0.001,
            threshold: match sensitivity {
                Some(1) => 0.62,
                Some(3) => 0.26,
                _ => 0.42,
            },
        })
    }
    pub fn voiced(&mut self, frame: &Frame, playing: bool) -> Result<bool> {
        let score = self.vad.feed(frame)?;
        Ok(self.classify(score, power(frame), playing))
    }

    // Segment alone confirms a three-frame onset,
    // including at the end of a pause or during playback.
    fn classify(&mut self, score: f32, rms: f32, playing: bool) -> bool {
        if !playing && score < 0.1 {
            self.floor += 0.025 * (rms.min(0.04) - self.floor);
        }
        let adaptive = (self.threshold + (self.floor - 0.003) * 6.).clamp(0.22, 0.75);
        let gate = if playing {
            adaptive.max(0.65)
        } else {
            adaptive
        };
        score > gate && rms > 0.0008
    }
}

#[cfg(test)]
mod tests {
    use super::Detector;
    use crate::segment::{Change, Segment};

    fn detector() -> Detector {
        Detector::new(None).unwrap()
    }

    #[test]
    fn playback_rejects_short_bursts_but_keeps_the_full_interruption() {
        let mut d = detector();
        let mut segment = Segment::default();
        for n in 1..=2 {
            for _ in 0..n {
                let active = d.classify(0.9, 0.01, true);
                assert!(matches!(
                    segment.update(&[100; 320], active, 25),
                    Change::None
                ));
            }
            let quiet = d.classify(0., 0., true);
            segment.update(&[0; 320], quiet, 25);
        }
        for n in 1..=6 {
            let active = d.classify(0.9, 0.01, true);
            let change = segment.update(&[200; 320], active, 25);
            assert_eq!(matches!(change, Change::Start), n == 3);
        }
        for _ in 0..20 {
            segment.update(&[0; 320], false, 25);
        }
        let Change::End { pcm, .. } = segment.update(&[0; 320], false, 25) else {
            panic!("the interruption did not end");
        };
        assert_eq!(pcm.iter().filter(|&&v| v == 200).count(), 6 * 320);
    }

    #[test]
    fn last_playback_frame_does_not_delay_the_next_word() {
        let mut d = detector();
        let mut segment = Segment::default();
        // A moderate onset fails the echo gate only while output is playing.
        assert!(!d.classify(0.55, 0.01, true));
        for n in 1..=7 {
            let active = d.classify(0.55, 0.01, false);
            assert!(active);
            let change = segment.update(&[200; 320], active, 25);
            assert_eq!(matches!(change, Change::Start), n == 3);
        }
    }

    #[test]
    fn subthreshold_noise_does_not_hold_open_a_pause() {
        for strong in [false, true] {
            let mut d = detector();
            let mut segment = Segment::streaming();
            for _ in 0..20 {
                segment.update(&[600; 320], true, 65);
            }
            for i in 1..=65 {
                let (score, amp) = if (40..=44).contains(&i) {
                    if strong {
                        (0.92, 0.03)
                    } else {
                        (0.25, 0.0011)
                    }
                } else {
                    (0.0, 0.001)
                };
                let active = d.classify(score, amp, false);
                segment.update(&[30; 320], active, 65);
            }
            assert_eq!(segment.speaking(), strong);
        }
    }

    #[test]
    fn quiet_continuation_on_the_last_pause_frame_stays_in_the_same_stream() {
        let mut d = detector();
        d.floor = 0.003;
        let mut segment = Segment::streaming();
        for _ in 0..20 {
            segment.update(&[600; 320], true, 65);
        }
        for _ in 0..64 {
            segment.update(&[30; 320], d.classify(0., 0.003, false), 65);
        }
        for _ in 0..3 {
            let active = d.classify(0.50, 0.0035, false);
            assert!(matches!(
                segment.update(&[115; 320], active, 65),
                Change::None
            ));
        }
        for _ in 0..64 {
            assert!(matches!(
                segment.update(&[30; 320], false, 65),
                Change::None
            ));
        }
        let Change::End { pcm, silence } = segment.update(&[30; 320], false, 65) else {
            panic!("the extended utterance was not finalized");
        };
        assert_eq!(silence, 65);
        assert_eq!(pcm.iter().filter(|&&sample| sample == 115).count(), 3 * 320);
    }

    #[test]
    fn ordinary_short_speech_keeps_the_original_three_frame_onset() {
        let mut d = detector();
        for after_playback in [false, true] {
            if after_playback {
                d.classify(0., 0., true);
            }
            let mut segment = Segment::default();
            for n in 1..=3 {
                let active = d.classify(0.55, 0.01, false);
                let change = segment.update(&[200; 320], active, 25);
                assert_eq!(matches!(change, Change::Start), n == 3);
            }
        }
    }
}
