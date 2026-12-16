//! Silero VAD v5: 32 ms analysis hop and 64 samples of context.
use crate::{audio::Frame, Result};
use rten::Model;
use rten_tensor::Tensor;
pub struct Vad {
    net: Model,
    state: rten::Value,
    buffer: Vec<f32>,
    score: f32,
}
impl Vad {
    pub fn new() -> Result<Self> {
        let net = Model::load_static_slice(include_bytes!("../audio/silero-vad.onnx"))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            net,
            state: Tensor::<f32>::zeros(&[2, 1, 128]).into(),
            buffer: vec![0.; 64],
            score: 0.,
        })
    }
    pub fn feed(&mut self, pcm: &Frame) -> Result<f32> {
        self.buffer.extend(pcm.iter().map(|&v| v as f32 / 32768.));
        if self.buffer.len() >= 576 {
            let x = Tensor::from_data(&[1, 576], self.buffer[..576].to_vec());
            self.buffer.drain(..512);
            let rate = Tensor::from_data(&[], vec![16000i32]);
            let [score, state] = self
                .net
                .run_n(
                    vec![
                        (self.net.node_id("input").unwrap(), x.into()),
                        (self.net.node_id("state").unwrap(), (&self.state).into()),
                        (self.net.node_id("sr").unwrap(), rate.into()),
                    ],
                    [
                        self.net.node_id("output").unwrap(),
                        self.net.node_id("stateN").unwrap(),
                    ],
                    None,
                )
                .map_err(|e| e.to_string())?;
            self.state = state;
            self.score = score
                .into_tensor::<f32>()
                .ok_or("人声检测出错")?
                .into_data()[0];
        }
        Ok(self.score)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silence() {
        let mut vad = Vad::new().unwrap();
        for _ in 0..20 {
            assert!(vad.feed(&[0; 320]).unwrap() < 0.3)
        }
    }
}
