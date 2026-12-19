use super::*;
use voice_core::speaker::Speaker;
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Who {
    Admin,
    Owner,
    Guest,
}
impl Who {
    // Normalize legacy labels for display only. Permission checks use Who.
    pub fn display_label(stored: &str) -> &str {
        match stored {
            "未确认" => Self::Guest.label(),
            other => other,
        }
    }
    pub fn personal(self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Owner => "主人",
            Self::Guest => "访客",
            Self::Admin => "本机",
        }
    }
}
const MIN_SAMPLES: usize = 45 * 320;

fn decide(samples: usize, score: f32) -> Who {
    if samples >= MIN_SAMPLES && score.is_finite() && score >= 0.48 {
        Who::Owner
    } else {
        Who::Guest
    }
}

pub fn classify(cfg: &V, net: &Option<Speaker>, sample: &[i16]) -> R<Who> {
    if cfg["identity"] == "open" || sample.len() < MIN_SAMPLES {
        return Ok(Who::Guest);
    }
    let model = net.as_ref().ok_or("未加载声纹")?;
    Ok(decide(sample.len(), model.similarity(sample)?))
}

#[cfg(test)]
pub fn short_voice() -> Who {
    classify(&json!({"identity":"identify"}), &None, &[0; 320]).unwrap()
}

#[test]
fn short_unknown() {
    assert_eq!(decide(5 * 320, 0.9), Who::Guest);
    assert_eq!(decide(80 * 320, 0.36), Who::Guest);
    assert_eq!(decide(70 * 320, 0.8), Who::Owner);
    assert!(!decide(100 * 320, 0.13).personal());
    assert!(!short_voice().personal());
    assert_eq!(decide(MIN_SAMPLES - 1, 1.0), Who::Guest);
    assert_eq!(decide(MIN_SAMPLES, 0.48), Who::Owner);
    for score in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.479] {
        assert_eq!(decide(MIN_SAMPLES, score), Who::Guest);
    }
}
