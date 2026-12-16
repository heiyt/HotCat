//! Offline streaming Zipformer. Same tokenization, filterbank and time base as the 6.x model.
use pinyin::ToPinyin;
use rten::{Model, NodeId, Value};
use rten_tensor::Tensor;
use rustfft::{num_complex::Complex32, Fft, FftPlanner};
use std::sync::Arc;
type Fallible<T> = Result<T, Box<dyn std::error::Error>>;

pub(crate) struct Filterbank {
    window: Vec<f32>,
    bins: Vec<Vec<(usize, f32)>>,
    fft: Arc<dyn Fft<f32>>,
}
impl Filterbank {
    pub(crate) fn new() -> Self {
        let mel = |hz: f32| (hz / 700.).ln_1p();
        let bins = (1..=80)
            .map(|i| {
                (0..256)
                    .filter_map(|j| {
                        let x = 81. * (mel(j as f32 * 31.25) - mel(20.)) / (mel(8000.) - mel(20.));
                        let w = 1. - (x - i as f32).abs();
                        (w > 0.).then_some((j, w))
                    })
                    .collect()
            })
            .collect();
        let window = (0..400)
            .map(|i| (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 399.).cos()).powf(0.85))
            .collect();
        Self {
            window,
            bins,
            fft: FftPlanner::new().plan_fft_forward(512),
        }
    }
    pub(crate) fn features(&self, pcm: &[i16]) -> Vec<f32> {
        let mut out = Vec::with_capacity(45 * 80);
        let mut scratch = vec![Complex32::default(); self.fft.get_inplace_scratch_len()];
        for raw in pcm.windows(400).step_by(160) {
            let mean = raw.iter().map(|&v| v as f32).sum::<f32>() / 400.;
            let mut data = [Complex32::default(); 512];
            let mut prev = raw[0] as f32 - mean;
            for (i, &v) in raw.iter().enumerate() {
                let x = v as f32 - mean;
                data[i].re = self.window[i] * (x - 0.97 * prev) / 32768.;
                prev = x;
            }
            self.fft.process_with_scratch(&mut data, &mut scratch);
            for row in &self.bins {
                let power = row
                    .iter()
                    .map(|&(i, w)| data[i].norm_sqr() * w)
                    .sum::<f32>();
                out.push(power.max(f32::EPSILON).ln());
            }
        }
        out
    }
}

pub fn validate(word: &str) -> crate::Result<()> {
    if word.is_empty() {
        return Ok(());
    }
    tokens(word).map(|_| ()).map_err(|e| e.to_string())
}
fn tokens(word: &str) -> Fallible<Vec<i32>> {
    if !(2..=8).contains(&word.chars().count()) {
        return Err("唤醒词需为 2–8 个汉字".into());
    }
    let mut ids = vec![];
    for c in word.chars() {
        let s = c.to_pinyin().ok_or("请使用常用汉字作唤醒词")?.with_tone();
        let n = if ["zh", "ch", "sh"].iter().any(|x| s.starts_with(x)) {
            2
        } else if "bpmfdtnlgkhjqxzcsryw".contains(s.chars().next().unwrap()) {
            1
        } else {
            0
        };
        let (a, b) = s.split_at(n);
        for part in [a, b].into_iter().filter(|x| !x.is_empty()) {
            let id = include_str!("../audio/kws-tokens.txt")
                .lines()
                .filter_map(|l| l.split_once(' '))
                .find(|(k, _)| *k == part)
                .ok_or("唤醒词含不支持的发音")?
                .1
                .parse::<i32>()?;
            ids.push(id);
        }
    }
    Ok(ids)
}

pub struct Wake {
    encoder: Model,
    joiner: Model,
    contexts: Vec<f32>,
    inputs: Vec<NodeId>,
    outputs: Vec<NodeId>,
    cache: Vec<Value>,
    word: Vec<i32>,
    limit: f32,
    min: usize,
    paths: Vec<(f32, usize)>,
    pcm: Vec<i16>,
    bank: Filterbank,
}
impl Wake {
    pub fn new(text: &str) -> Fallible<Self> {
        let word = tokens(text)?;
        let n = word.len();
        let chars = text.chars().count();
        let decoder = Model::load_static_slice(include_bytes!("../audio/kws-decoder.onnx"))?;
        let mut pairs = vec![];
        for i in 0..n {
            pairs.push(if i < 2 { 0 } else { word[i - 2] });
            pairs.push(if i < 1 { 0 } else { word[i - 1] });
        }
        let contexts = decoder
            .run_one(Tensor::from_data(&[n, 2], pairs).into(), None)?
            .into_tensor::<f32>()
            .ok_or("唤醒解码失败")?
            .into_data();
        let encoder = Model::load_static_slice(include_bytes!("../audio/kws-encoder.onnx"))?;
        let joiner = Model::load_static_slice(include_bytes!("../audio/kws-joiner.onnx"))?;
        let mut inputs = vec![];
        let mut outputs = vec![];
        let mut cache = vec![];
        let mut add = |name: String, v: Value| -> Fallible<()> {
            inputs.push(encoder.node_id(&name)?);
            outputs.push(encoder.node_id(&format!("new_{name}"))?);
            cache.push(v);
            Ok(())
        };
        for (name, value) in Self::empty_cache() {
            add(name, value)?;
        }
        outputs.push(encoder.node_id("encoder_out")?);
        Ok(Self {
            encoder,
            joiner,
            inputs,
            outputs,
            cache,
            contexts,
            word,
            paths: vec![(f32::NEG_INFINITY, 0); n],
            limit: match chars {
                2 => 0.48,
                3 => 0.72,
                _ => 1.0,
            },
            min: (3 * chars).div_ceil(2),
            pcm: vec![0; 120],
            bank: Filterbank::new(),
        })
    }
    fn empty_cache() -> Vec<(String, Value)> {
        let mut cache = Vec::new();
        let mut add = |name: String, value: Value| cache.push((name, value));
        add(
            "embed_states".into(),
            Tensor::<f32>::zeros(&[1, 128, 3, 19]).into(),
        );
        add("processed_lens".into(), Tensor::<i32>::zeros(&[1]).into());
        for (i, len) in [64, 32, 16, 8, 16, 32].into_iter().enumerate() {
            let h = if i == 3 { 8 } else { 4 };
            add(
                format!("cached_key_{i}"),
                Tensor::<f32>::zeros(&[len, 1, h * 32]).into(),
            );
            add(
                format!("cached_nonlin_attn_{i}"),
                Tensor::<f32>::zeros(&[1, 1, len, 96]).into(),
            );
            for j in 1..=2 {
                add(
                    format!("cached_val{j}_{i}"),
                    Tensor::<f32>::zeros(&[len, 1, h * 12]).into(),
                );
                add(
                    format!("cached_conv{j}_{i}"),
                    Tensor::<f32>::zeros(&[1, 128, if (2..=4).contains(&i) { 7 } else { 15 }])
                        .into(),
                );
            }
        }
        cache
    }

    /// Start an independent audio stream, keeping the loaded models and keyword.
    pub fn reset(&mut self) {
        self.cache = Self::empty_cache().into_iter().map(|(_, v)| v).collect();
        self.paths.fill((f32::NEG_INFINITY, 0));
        self.pcm.clear();
        self.pcm.resize(120, 0);
    }
    pub fn feed(&mut self, frame: &[i16; 320]) -> Fallible<bool> {
        self.pcm.extend(frame);
        if self.pcm.len() < 7440 {
            return Ok(false);
        }
        let x = self.bank.features(&self.pcm[..7440]);
        self.pcm.drain(..5120);
        let mut inputs: Vec<_> = self
            .inputs
            .iter()
            .copied()
            .zip(self.cache.drain(..).map(Into::into))
            .collect();
        inputs.push((
            self.encoder.node_id("x")?,
            Tensor::from_data(&[1, 45, 80], x).into(),
        ));
        self.cache = self.encoder.run(inputs, &self.outputs, None)?;
        let data = self
            .cache
            .pop()
            .unwrap()
            .into_tensor::<f32>()
            .ok_or("唤醒编码失败")?
            .into_data();
        let n = self.word.len();
        let t = data.len() / 320;
        if self.contexts.len() != n * 320 || data.len() != t * 320 || t == 0 {
            return Err("模型维度错误".into());
        }
        let left = data
            .as_chunks::<320>()
            .0
            .iter()
            .flat_map(|v| v.repeat(n))
            .collect::<Vec<_>>();
        let tensor = |v: Vec<f32>| Tensor::from_data(&[n * t, 320], v).into();
        let [logit] = self.joiner.run_n(
            vec![
                (self.joiner.node_id("encoder_out")?, tensor(left)),
                (
                    self.joiner.node_id("decoder_out")?,
                    tensor(self.contexts.repeat(t)),
                ),
            ],
            [self.joiner.node_id("logit")?],
            None,
        )?;
        let logits = logit
            .into_tensor::<f32>()
            .ok_or("唤醒打分失败")?
            .into_data();
        Ok(logits.chunks_exact(n * 197).any(|x| self.scan(x)))
    }
    fn scan(&mut self, logits: &[f32]) -> bool {
        self.paths[0] = (0., 0);
        let n = self.word.len();
        let mut next = vec![(f32::NEG_INFINITY, 0); n];
        for (i, (score, age)) in self.paths.iter().copied().enumerate() {
            if !score.is_finite() || age > n * 4 + 8 {
                continue;
            }
            let row = &logits[i * 197..(i + 1) * 197];
            let best = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let norm = best + row.iter().map(|v| (v - best).exp()).sum::<f32>().ln();
            let stay = score + row[0] - norm;
            if stay > next[i].0 {
                next[i] = (stay, age + 1)
            }
            let p = row[self.word[i] as usize] - norm;
            if p < -8. {
                continue;
            }
            if i + 1 == n {
                // A valid path must span enough audio to cover the syllables.
                if age + 1 >= self.min && -(score + p) / n as f32 <= self.limit {
                    return true;
                }
            } else if score + p > next[i + 1].0 {
                next[i + 1] = (score + p, age + 1)
            }
        }
        self.paths = next;
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_model() {
        assert!(tokens("xx").is_err());
        let mut w = Wake::new("你好热狗").unwrap();
        for _ in 0..64 {
            assert!(!w.feed(&[0; 320]).unwrap())
        }
        w.reset();
        assert_eq!(w.pcm.len(), 120);
        assert!(w.paths.iter().all(|p| p.0 == f32::NEG_INFINITY));
        for &id in &w.word.clone() {
            let mut logits = vec![-30.; 197 * w.word.len()];
            for row in logits.as_chunks_mut::<197>().0 {
                row[id as usize] = 0.;
            }
            if w.scan(&logits) {
                return;
            }
        }
        panic!("missed exact keyword")
    }
}
