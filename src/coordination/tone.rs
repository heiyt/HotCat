//! Short-lived conversational expression. No transcript or inferred user traits.
use super::*;
use std::time::Instant;

#[derive(Default)]
pub struct Tone {
    last: Option<(String, u8, Instant)>,
}
impl Tone {
    pub(super) fn observe(&mut self, label: &str, strength: u8, now: Instant) {
        if strength == 0 {
            return;
        }
        if matches!(label, "neutral" | "thinking") {
            self.last = None;
            return;
        }
        let level = match self.get(now) {
            Some((old, level)) if old == label => {
                ((2 * strength.min(100) as u16 + level as u16) / 3) as u8
            }
            _ => strength.min(100),
        };
        self.last = Some((label.into(), level, now));
    }
    pub fn get(&self, now: Instant) -> Option<(&str, u8)> {
        let (name, strength, at) = self.last.as_ref()?;
        let left = 600u64.saturating_sub(now.saturating_duration_since(*at).as_secs());
        let remaining = (left * u64::from(*strength) / 600) as u8;
        (remaining > 0).then_some((name, remaining))
    }
}
impl Live {
    pub fn tone_hint(&self) -> String {
        let Some((name, value)) = self.tone.get(Instant::now()) else {
            return String::new();
        };
        format!(" 你上一轮的表达倾向为 {name}，剩余强度 {value}/100。可自然承接，以本次话题为准，不据此推断用户情绪。")
    }
}
#[test]
fn fades_smoothly_and_rejects_stale_expressions() {
    let mut l = Live::default();
    l.reduce(Event::Advance(1, Some(false)));
    let now = Instant::now();
    l.tone.observe("happy", 80, now);
    assert_eq!(
        l.tone.get(now + Duration::from_secs(300)),
        Some(("happy", 40))
    );
    assert_eq!(l.tone.get(now + Duration::from_secs(600)), None);
    l.reduce(Event::Advance(2, Some(false)));
    assert!(!l.reduce(Event::Expression(1, "sad", 100)));
    assert!(l.tone_hint().contains("happy"));
    l.reduce(Event::ForgetTone);
    assert!(!l.reduce(Event::Expression(2, "happy", 80)));
    assert!(l.tone_hint().is_empty());
}
