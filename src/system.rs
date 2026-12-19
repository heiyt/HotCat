//! Linux capabilities shared by direct calls and automations. Never execute model text.
use super::*;
use std::process::{Command, Output, Stdio};
mod backlight;
pub mod capabilities;
pub mod sensors;
mod volume;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Status,
    Volume { value: i64 },
    Mute,
    Unmute,
    Brightness { value: i64 },
}
impl Action {
    pub fn validate(&self, cfg: &V) -> R<()> {
        if cfg["tools"] != true {
            return Err("工具调用已关闭".into());
        }
        if *self != Self::Status && cfg["volume"] != true {
            return Err("音量和亮度控制权限未开启".into());
        }
        self.validate_value()
    }
    pub(crate) fn validate_value(&self) -> R<()> {
        match self {
            Self::Volume { value } if !(0..=80).contains(value) => {
                Err("音量必须在 0 到 80 之间".into())
            }
            Self::Brightness { value } if !(10..=100).contains(value) => {
                Err("亮度必须在 10 到 100 之间".into())
            }
            _ => Ok(()),
        }
    }
    pub fn run(self, cfg: &V) -> R<String> {
        self.validate(cfg)?;
        match self {
            Self::Status => Ok(sensors::Readings::sample(&V::Null).summary()),
            Self::Volume { .. } | Self::Mute | Self::Unmute => volume::apply(self),
            Self::Brightness { value } => backlight::set(value),
        }
    }
}

// Only fixed commands with bounded output. Reap children on timeout.
pub(crate) fn run_command(c: &mut Command) -> R<Output> {
    let mut child = c
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法运行 {} · {e}", c.get_program().to_string_lossy()))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("系统操作超时，请核对设备状态".into())
}

pub fn info() -> V {
    let zones = fs::read_dir("/sys/class/thermal")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            if !e.file_name().to_string_lossy().starts_with("thermal_zone") {
                return None;
            }
            let p = e.path();
            let kind = fs::read_to_string(p.join("type")).ok()?;
            let val = fs::read_to_string(p.join("temp"))
                .ok()?
                .trim()
                .parse::<f32>()
                .ok()?;
            Some(json!({"zone":kind.trim(),"celsius":val/1000.}))
        })
        .collect::<Vec<_>>();
    json!({"disk":capabilities::disk(),"temperature":zones,"memory":fs::read_to_string("/proc/meminfo").unwrap_or_default().lines().take(3).collect::<Vec<_>>(),"uptime":fs::read_to_string("/proc/uptime").unwrap_or_default().split_whitespace().next()})
}

#[test]
fn permission_and_range_are_checked_before_io() {
    let allowed = json!({"volume":true,"tools":true});
    let disabled = json!({"volume":false,"tools":true});
    for a in [
        Action::Mute,
        Action::Unmute,
        Action::Volume { value: 80 },
        Action::Brightness { value: 10 },
    ] {
        assert!(a.validate(&allowed).is_ok());
        assert!(a.run(&disabled).is_err());
    }
    assert!(Action::Volume { value: -1 }.validate(&allowed).is_err());
    assert!(Action::Brightness { value: 5 }.validate(&allowed).is_err());
    assert!(serde_json::from_value::<Action>(json!({"op":"shell"})).is_err());
}
