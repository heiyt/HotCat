//! Optional local speaker matching. Never send the reference clip to a provider.
use crate::{
    audio::{self, Frame},
    wake::Filterbank,
};
use crate::{Profile, Result};
use rten::Model;
use rten_tensor::Tensor;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

fn load_model() -> Result<Model> {
    #[cfg(target_os = "android")]
    let result = Model::load_static_slice(include_bytes!("../audio/campplus.onnx"));
    #[cfg(not(target_os = "android"))]
    let result = {
        let file = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("campplus.onnx");
        if !file.is_file() {
            return Err("请将 campplus.onnx 放在程序旁边".into());
        }
        Model::load_file(file)
    };
    result.map_err(|_| "无法加载声纹模型，请检查安装包".into())
}

/// Capture a fresh reference through the same local processing path, without
/// a previous speaker gate. Callers decide how to seal and store the vector.
pub fn enroll<P: Profile>(stopped: impl Fn() -> bool) -> Result<Vec<f32>> {
    if stopped() {
        return Err("录入已取消".into());
    }
    let mut mic = audio::Audio::<P>::open_filtered(None)?;
    enroll_with(|| mic.read(), stopped)
}

/// Accept the same processed frames from a supervised device process.
pub fn enroll_with(
    read: impl FnMut() -> Result<Option<Frame>>,
    stopped: impl Fn() -> bool,
) -> Result<Vec<f32>> {
    let samples = capture_frames(read, &stopped)?;
    let reference = Speaker::empty(load_model()?).embed(&samples)?;
    if stopped() {
        return Err("录入已取消".into());
    }
    Ok(reference)
}

#[cfg(test)]
fn capture<P: Profile>(mut mic: audio::Audio<P>, stopped: impl Fn() -> bool) -> Result<Vec<i16>> {
    capture_frames(|| mic.read(), stopped)
}
fn capture_frames(
    mut read: impl FnMut() -> Result<Option<Frame>>,
    stopped: impl Fn() -> bool,
) -> Result<Vec<i16>> {
    let mut vad = crate::vad::Vad::new()?;
    let start = Instant::now();
    let mut samples = Vec::with_capacity(64_000);
    let mut voiced = 0;
    while samples.len() < 64_000 {
        if stopped() {
            return Err("录入已取消".into());
        }
        if start.elapsed() > Duration::from_secs(7) {
            return Err("录入超时，请检查麦克风".into());
        }
        if let Some(frame) = read()? {
            if vad.feed(&frame)? > 0.45 {
                voiced += 1;
            }
            samples.extend(frame);
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    if voiced < 75 || audio::power(&samples) < 0.003 {
        return Err("有效语音不足，请靠近麦克风连续说话 4 秒".into());
    }
    Ok(samples)
}

pub struct Speaker {
    model: Model,
    bank: Filterbank,
    reference: Vec<f32>,
    history: VecDeque<Frame>,
    allowed: VecDeque<Frame>,
}
impl Speaker {
    pub fn configured<P: Profile>(reference: Option<Vec<f32>>) -> Result<Option<Self>> {
        if let Some(reference) = reference {
            if reference.len() != 192
                || !(0.99..=1.01).contains(&reference.iter().map(|v| v * v).sum::<f32>())
            {
                return Err("声纹特征无效".into());
            }
            let mut speaker = Self::empty(load_model()?);
            speaker.reference = reference;
            return Ok(Some(speaker));
        }
        Self::from_env::<P>()
    }
    pub fn from_env<P: Profile>() -> Result<Option<Self>> {
        let Some(file) = std::env::var_os(P::SPEAKER_WAV) else {
            return Ok(None);
        };
        if !std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= 2_000_000) {
            return Err("声纹样本文件不可读或过大".into());
        }
        let (pcm, hz) = audio::decode(std::fs::read(file).map_err(|e| e.to_string())?)?;
        if hz != 16000 || !(32000..=128000).contains(&pcm.len()) || audio::power(&pcm) < 0.003 {
            return Err("请提供 2–8 秒、16 kHz 的清晰人声样本".into());
        }
        let mut speaker = Self::empty(load_model()?);
        speaker.reference = speaker.embed(&pcm)?;
        Ok(Some(speaker))
    }
    fn empty(model: Model) -> Self {
        Self {
            model,
            bank: Filterbank::new(),
            reference: vec![],
            history: VecDeque::from(vec![[0; 320]; 15]),
            allowed: VecDeque::new(),
        }
    }
    #[cfg(feature = "test-support")]
    pub fn reference_for_test(file: &std::path::Path, pcm: &[i16]) -> Result<Self> {
        let mut model = Self::empty(Model::load_file(file).map_err(|e| e.to_string())?);
        model.reference = model.embed(pcm)?;
        Ok(model)
    }
    fn embed(&self, samples: &[i16]) -> Result<Vec<f32>> {
        // CAM pools 100 time steps after stride 2. Repeat shorter speech
        // windows to avoid skewing the statistics with artificial silence.
        let padded = samples
            .iter()
            .copied()
            .cycle()
            .take(samples.len().max(32240))
            .collect::<Vec<_>>();
        let mut data = self.bank.features(&padded);
        let n = data.len() / 80;
        if n < 38 {
            return Err("用于声纹比对的语音太短".into());
        }
        let mut mean = [0.; 80];
        for (i, v) in data.iter().enumerate() {
            mean[i % 80] += v / n as f32
        }
        for (i, v) in data.iter_mut().enumerate() {
            *v -= mean[i % 80]
        }
        let out = self
            .model
            .run_one(Tensor::from_data(&[1, n, 80], data).into(), None)
            .map_err(|e| e.to_string())?;
        let mut v = out.into_tensor::<f32>().ok_or("声纹计算失败")?.into_data();
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if v.len() != 192 || !norm.is_finite() || norm < 0.00001 {
            return Err("声纹特征无效".into());
        }
        for y in &mut v {
            *y /= norm
        }
        Ok(v)
    }
    /// HotCat compares complete utterances without muting non-matching frames.
    pub fn similarity(&self, pcm: &[i16]) -> Result<f32> {
        if pcm.is_empty() || self.reference.len() != 192 {
            return Err("声纹样本不足".into());
        }
        Ok(self
            .embed(pcm)?
            .iter()
            .zip(&self.reference)
            .map(|(a, b)| a * b)
            .sum())
    }
    fn matches(&self, pcm: &[i16]) -> Result<bool> {
        if audio::power(pcm) < 0.001 {
            return Ok(false);
        }
        let vector = self.embed(pcm)?;
        Ok(vector
            .iter()
            .zip(&self.reference)
            .map(|(a, b)| a * b)
            .sum::<f32>()
            >= 0.36)
    }
    // 400 ms classified in a one-second context. All frames have equal
    // delay. Unknown blocks stay silent, including during startup.
    pub fn filter(&mut self, frame: Frame) -> Result<Frame> {
        self.history.push_back(frame);
        if self.history.len() == 50 {
            let samples: Vec<_> = self.history.iter().flatten().copied().collect();
            let ok = self.matches(&samples)?;
            self.allowed.extend(
                self.history
                    .range(15..35)
                    .map(|x| if ok { *x } else { [0; 320] }),
            );
            self.history.drain(..20);
        }
        Ok(self.allowed.pop_front().unwrap_or([0; 320]))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_reference_is_rejected_before_model_load() {
        for value in [
            vec![0.0; 191],
            vec![0.0; 192],
            vec![1.0; 192],
            vec![f32::NAN; 192],
            vec![f32::INFINITY; 192],
        ] {
            assert!(
                matches!(Speaker::configured::<crate::TestProfile>(Some(value)), Err(msg) if msg == "声纹特征无效")
            );
        }
    }

    #[test]
    fn enrollment_with_simulated_microphone() {
        let (clip, _) =
            audio::decode(include_bytes!("../tests/voice-fixture.wav").to_vec()).unwrap();
        let mic = |samples| audio::Audio::<crate::TestProfile>::simulated(samples).0;
        assert!(capture(mic(vec![]), || true).unwrap_err().contains("取消"));
        assert!(capture(mic(vec![]), || false).unwrap_err().contains("不足"));
        let samples = capture(mic(clip.repeat(4)), || false).unwrap();
        assert_eq!(samples.len(), 64_000);
        let mut s = Speaker::empty(Model::load_file("audio/campplus.onnx").unwrap());
        s.reference = s.embed(&samples).unwrap();
        assert!(s.matches(&clip).unwrap());
    }
    #[test]
    fn compare() {
        let (mut clip, _) =
            audio::decode(include_bytes!("../tests/voice-fixture.wav").to_vec()).unwrap();
        clip.truncate(16000);
        let mut s = Speaker::empty(Model::load_file("audio/campplus.onnx").unwrap());
        s.reference = s.embed(&clip).unwrap();
        assert!(s.matches(&clip).unwrap());
        assert!(!s.matches(&[0; 16000]).unwrap());
        let mut out = vec![];
        for f in clip.as_chunks::<320>().0 {
            out.push(s.filter(*f).unwrap())
        }
        for _ in 0..34 {
            out.push(s.filter([0; 320]).unwrap())
        }
        assert!(out[..34].iter().flatten().all(|x| *x == 0));
        assert!(out[34..].iter().flatten().any(|x| *x != 0));
        assert!(s.allowed.len() < 20);
    }
}
