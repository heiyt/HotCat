//! Display-only state of an active voice call. It never gates the mic or tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Connecting,
    Listening,
    Recognizing,
    Thinking,
    Speaking,
}

impl Phase {
    /// Live speech and recognition preempt an older pending reply. Once playback
    /// starts, a model that is still streaming must not hide the speaker.
    pub(super) fn classic(input: bool, recognizing: bool, replying: bool, playing: bool) -> Self {
        if input {
            Self::Listening
        } else if recognizing {
            Self::Recognizing
        } else if playing {
            Self::Speaking
        } else if replying {
            Self::Thinking
        } else {
            Self::Listening
        }
    }

    // Seeduplex transcribes during speech. There is no separate local ASR wait.
    pub(super) fn realtime(self, event: &str) -> Self {
        match event {
            "record" | "ready" | "idle" => Self::Listening,
            "ask" => Self::Thinking,
            _ => self,
        }
    }
    pub(super) fn with_playback(self, playing: bool) -> Self {
        if playing && self != Self::Connecting {
            Self::Speaking
        } else {
            self
        }
    }
}

#[test]
fn live_voice_phase_uses_audio_and_never_overrides_an_interruption() {
    use Phase::*;
    assert_eq!(Phase::classic(false, false, false, false), Listening);
    assert_eq!(Phase::classic(false, true, true, false), Recognizing);
    assert_eq!(Phase::classic(false, false, true, false), Thinking);
    assert_eq!(Phase::classic(false, false, true, true), Speaking);
    assert_eq!(Phase::classic(true, true, true, true), Listening);
    assert_eq!(Connecting.with_playback(true), Connecting);
    assert_eq!(Connecting.realtime("ready"), Listening);
    assert_eq!(Listening.realtime("ask"), Thinking);
    assert_eq!(Thinking.with_playback(true), Speaking);
    assert_eq!(Thinking.realtime("record").with_playback(false), Listening);
    assert_eq!(Thinking.realtime("idle"), Listening);
}
