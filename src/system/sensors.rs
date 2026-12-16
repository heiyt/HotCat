//! Read system data once per tick. Missing or stale measurements never count as zero.
use super::*;

#[derive(Default)]
pub struct Readings {
    pub cpu: Option<f64>,
    pub memory: Option<f64>,
    pub watts: Option<f64>,
    pub milliamps: Option<f64>,
}
impl Readings {
    pub fn sample(board: &V) -> Self {
        let os = info();
        let fresh = board["at"]
            .as_i64()
            .is_some_and(|t| (0..6).contains(&db::now().saturating_sub(t)));
        Self {
            cpu: cpu_temperature(&os),
            memory: memory_used(&os),
            watts: board["watts"].as_f64().filter(|_| fresh),
            milliamps: board["amps"].as_f64().filter(|_| fresh).map(|a| a * 1000.),
        }
    }
    pub fn summary(&self) -> String {
        let fmt = |n: Option<f64>, unit: &str| {
            n.map_or_else(|| "暂无读数".into(), |v| format!("{v:.1}{unit}"))
        };
        format!(
            "CPU 温度 {}，内存占用 {}",
            fmt(self.cpu, " ℃"),
            fmt(self.memory, "%")
        )
    }
}
fn memory_used(os: &V) -> Option<f64> {
    let lines = os["memory"].as_array()?;
    let read = |key: &str| {
        lines
            .iter()
            .filter_map(V::as_str)
            .find_map(|line| line.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<f64>()
            .ok()
    };
    let total = read("MemTotal:")?;
    let available = read("MemAvailable:")?;
    (total > 0.0 && (0.0..=total).contains(&available)).then(|| 100. * (total - available) / total)
}

fn cpu_temperature(info: &V) -> Option<f64> {
    let zones = info["temperature"].as_array()?;
    // Prefer CPU/package zones, then SoC. A battery sensor is not a CPU reading.
    for names in [&["cpu", "package", "x86_pkg", "cluster"][..], &["soc"][..]] {
        let max = zones
            .iter()
            .filter(|s| {
                let zone = field(s, "zone").to_ascii_lowercase();
                names.iter().any(|name| zone.contains(name))
            })
            .filter_map(|s| s["celsius"].as_f64())
            .filter(|t| (-40.0..=150.0).contains(t))
            .reduce(f64::max);
        if max.is_some() {
            return max;
        }
    }
    None
}

#[test]
fn sensor_selection_avoids_battery_and_uses_hottest_cpu() {
    assert_eq!(
        cpu_temperature(&json!({"temperature":[{"zone":"battery","celsius":91}]})),
        None
    );
    assert_eq!(
        cpu_temperature(
            &json!({"temperature":[{"zone":"soc","celsius":89},{"zone":"cpu0","celsius":54},{"zone":"CPU-thermal","celsius":71}]})
        ),
        Some(71.)
    );
}
