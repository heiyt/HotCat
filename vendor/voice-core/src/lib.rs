//! Device audio, local inference and streaming recognition primitives.
//! Applications own credentials, session state, routing, tools and playback policy.
pub mod audio;
mod audio_codec;
pub mod detector;
pub mod doubao;
pub mod segment;
pub mod speaker;
pub mod vad;
pub mod wake;

pub type Result<T> = std::result::Result<T, String>;
pub const STREAM_CHUNK: usize = 3200; // 200 ms at 16 kHz.
pub const NO_SPEECH: &str = "没有识别到语音，请再说一次";

/// Each binary keeps its own device overrides, even when both are installed.
pub trait Profile {
    const INPUT: &'static str;
    const OUTPUT: &'static str;
    const SPEAKER_WAV: &'static str;
}

#[cfg(test)]
struct TestProfile;
#[cfg(test)]
impl Profile for TestProfile {
    const INPUT: &'static str = "TEST_INPUT";
    const OUTPUT: &'static str = "TEST_OUTPUT";
    const SPEAKER_WAV: &'static str = "TEST_SPEAKER_WAV";
}
