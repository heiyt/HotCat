use super::*;
use voice_core::speaker::Speaker;
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Who {
    Admin,
    Owner,
    Guest,
    Unknown,
}
impl Who {
    pub fn personal(self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Owner => "主人",
            Self::Guest => "访客",
            Self::Unknown => "未确认",
            Self::Admin => "本机",
        }
    }
}
fn decide(frames: usize, score: f32) -> Who {
    if frames < 45 || !score.is_finite() {
        Who::Unknown
    } else if score >= 0.48 {
        Who::Owner
    } else if score < 0.28 {
        Who::Guest
    } else {
        Who::Unknown
    }
}
pub fn classify(cfg: &V, net: &Option<Speaker>, sample: &[i16]) -> R<Who> {
    if cfg["identity"] == "open" {
        return Ok(Who::Guest);
    }
    if sample.len() < 14400 {
        return Ok(Who::Unknown);
    }
    let model = net.as_ref().ok_or("未加载声纹")?;
    Ok(decide(sample.len() / 320, model.similarity(sample)?))
}
#[test]
fn short_unknown() {
    assert_eq!(decide(5, 0.9), Who::Unknown);
    assert_eq!(decide(80, 0.36), Who::Unknown);
    assert_eq!(decide(70, 0.8), Who::Owner);
    assert!(!decide(100, 0.13).personal());
    assert!(!Who::Unknown.personal());
}
