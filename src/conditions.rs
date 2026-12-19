//! Pure threshold rules. No database, network, device writes or model calls.
pub mod events;
use crate::{system::sensors::Readings, R};
use events::Event;
use serde::{Deserialize, Serialize};

#[derive(Default, Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    #[default]
    Cpu,
    Memory,
    Watts,
    Milliamps,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    #[default]
    Gte,
    Lte,
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Rule {
    Combined {
        metric: Metric,
        comparison: Comparison,
        hold: u32,
        #[serde(default)]
        any: bool,
        #[serde(default)]
        second: Option<Clause>,
    },
    Event {
        event: Event,
    },
    Threshold {
        #[serde(default)]
        metric: Metric,
        #[serde(default)]
        comparison: Comparison,
    },
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Clause {
    metric: Metric,
    comparison: Comparison,
    threshold: i64,
}
impl Clause {
    fn rule(self) -> Rule {
        Rule::Threshold {
            metric: self.metric,
            comparison: self.comparison,
        }
    }
}

impl Default for Rule {
    fn default() -> Self {
        Self::Threshold {
            metric: Metric::Cpu,
            comparison: Comparison::Gte,
        }
    }
}

pub enum Transition {
    Missing(String),
    Trigger(String),
    Reset(String),
    Stable,
}

impl Rule {
    pub fn hold(&self) -> u32 {
        match self {
            Self::Combined { hold, .. } => *hold,
            _ => 0,
        }
    }
    pub fn validate(&self, threshold: i64) -> R<()> {
        if let Self::Combined {
            metric,
            comparison,
            second,
            hold,
            any,
        } = *self
        {
            if hold > 86400 || (any && second.is_none()) {
                return Err("请核对持续秒数和第二个条件".into());
            }
            if let Some(extra) = second {
                extra.rule().validate(extra.threshold)?;
            }
            return Self::Threshold { metric, comparison }.validate(threshold);
        }
        let Self::Threshold { metric, .. } = self else {
            return if threshold == 0 {
                Ok(())
            } else {
                Err("事件触发无需阈值".into())
            };
        };
        let valid = match metric {
            Metric::Cpu => 1..=125,
            Metric::Memory => 1..=100,
            Metric::Watts => 1..=10000,
            Metric::Milliamps => 1..=100000,
        };
        if !valid.contains(&threshold) {
            return Err("阈值超出当前指标范围".into());
        }
        Ok(())
    }
    pub fn evaluate(&self, data: &Readings, threshold: i64, latched: bool) -> Transition {
        if let Self::Combined {
            metric,
            comparison,
            second,
            any,
            ..
        } = *self
        {
            let a = Self::Threshold { metric, comparison }.evaluate(data, threshold, latched);
            let Some(extra) = second else { return a };
            let b = extra.rule().evaluate(data, extra.threshold, latched);
            use Transition::*;
            // For AND, either side leaving its hysteresis band rearms the
            // group. OR requires both to leave. Missing is never a reset.
            return match (a, b) {
                (Trigger(x), Trigger(y)) | (Reset(x), Reset(y)) => {
                    let msg = format!("{x}，{y}");
                    if latched {
                        Reset(msg)
                    } else {
                        Trigger(msg)
                    }
                }
                (Trigger(msg), _) | (_, Trigger(msg)) if any => Trigger(msg),
                (Reset(msg), _) | (_, Reset(msg)) if !any => Reset(msg),
                (Missing(msg), _) | (_, Missing(msg)) => Missing(msg),
                _ => Stable,
            };
        }
        let Self::Threshold { metric, comparison } = *self else {
            return Transition::Stable;
        };
        let (value, name, unit, gap) = match metric {
            Metric::Cpu => (data.cpu, "CPU 温度", "℃", 3.0),
            Metric::Memory => (data.memory, "内存占用", "%", 3.0),
            Metric::Watts => (data.watts, "整机功率", "W", 0.5),
            Metric::Milliamps => (data.milliamps, "整机电流", "mA", 50.0),
        };
        let Some(n) = value.filter(|v| v.is_finite()) else {
            return Transition::Missing(format!("未检测到{name}，等待有效读数"));
        };
        let t = threshold as f64;
        let (hit, reset, op) = match comparison {
            Comparison::Gte => (
                n >= t,
                n <= (t - gap).max(if metric == Metric::Cpu { -40. } else { 0. }),
                "≥",
            ),
            Comparison::Lte => (
                n <= t,
                n >= (t + gap).min(if metric == Metric::Memory {
                    100.
                } else {
                    f64::MAX
                }),
                "≤",
            ),
        };
        if !latched && hit {
            Transition::Trigger(format!(
                "{name} {n:.1} {unit}，条件 {op} {threshold} {unit}"
            ))
        } else if latched && reset && !hit {
            Transition::Reset(format!("{name}已恢复至 {n:.1} {unit}"))
        } else {
            Transition::Stable
        }
    }
}
#[test]
fn missing_sensor_and_hysteresis() {
    let r = Rule::Threshold {
        metric: Metric::Milliamps,
        comparison: Comparison::Lte,
    };
    let mut data = Readings::default();
    assert!(matches!(
        r.evaluate(&data, 250, false),
        Transition::Missing(_)
    ));
    data.milliamps = Some(240.);
    assert!(matches!(
        r.evaluate(&data, 250, false),
        Transition::Trigger(_)
    ));
    data.milliamps = Some(268.);
    assert!(matches!(r.evaluate(&data, 250, true), Transition::Stable));
    data.milliamps = Some(301.);
    assert!(matches!(r.evaluate(&data, 250, true), Transition::Reset(_)));
}
