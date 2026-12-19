//! Select one playback route before writing. Never retry a write on another device.
use super::{run_command, Action, R};
use std::{fs, process::Command, sync::Mutex};

const WP: &str = "@DEFAULT_AUDIO_SINK@";
const PA: &str = "@DEFAULT_SINK@";

#[derive(Debug, PartialEq)]
struct Level {
    channels: Vec<u32>,
    muted: Option<bool>,
}

impl Level {
    fn verify(&self, action: Action) -> R<String> {
        let ok = match action {
            Action::Volume { value } => self
                .channels
                .iter()
                .all(|&p| p.abs_diff(value as u32) <= 1 && (p == 0) == (value == 0)),
            Action::Mute => self.muted == Some(true),
            Action::Unmute => self.muted == Some(false),
            _ => false,
        };
        if !ok || self.channels.is_empty() {
            return Err("音量回读与目标不一致，请检查播放设备".into());
        }
        let state = match self.muted {
            Some(true) => "（已静音）",
            Some(false) => "（未静音）",
            None => "",
        };
        Ok(format!("音量 {}%{state}", self.channels[0]))
    }
}

enum Output {
    PipeWire,
    Pulse,
    Alsa {
        card: Option<String>,
        control: &'static str,
    },
}

fn read(cmd: &mut Command) -> R<String> {
    let result = run_command(cmd)?;
    if !result.status.success() {
        return Err("无法查询播放设备".into());
    }
    Ok(String::from_utf8(result.stdout)?)
}

fn wp_level(s: &str) -> Option<Level> {
    let gain = s
        .strip_prefix("Volume:")?
        .split_whitespace()
        .next()?
        .parse::<f32>()
        .ok()?;
    (gain.is_finite() && gain >= 0.).then(|| Level {
        channels: vec![(gain * 100.).round() as u32],
        muted: Some(s.contains("[MUTED]")),
    })
}

fn percentages(s: &str) -> Vec<u32> {
    s.split_whitespace()
        .filter_map(|v| v.trim_matches(['[', ']']).strip_suffix('%')?.parse().ok())
        .collect()
}

fn alsa_level(s: &str) -> Option<Level> {
    let mut channels = Vec::new();
    let mut switches = Vec::new();
    for line in s.lines().filter(|l| l.contains(": Playback ")) {
        channels.extend(percentages(line));
        if line.contains("[on]") || line.contains("[off]") {
            switches.push(line.contains("[off]"));
        }
    }
    let muted = switches
        .first()
        .copied()
        .filter(|v| switches.iter().all(|x| x == v));
    (!channels.is_empty()).then_some(Level { channels, muted })
}

// CPAL may bypass the desktop server entirely. Ignore capture and control descriptors.
fn playback_index(path: &str) -> Option<u32> {
    let (card, device) = path
        .strip_prefix("/dev/snd/pcmC")?
        .strip_suffix('p')?
        .split_once('D')?;
    device.parse::<u32>().ok()?;
    card.parse().ok()
}

fn active_card() -> R<Option<String>> {
    let mut card = None;
    let pid = crate::voice::worker::pid().unwrap_or_else(std::process::id);
    for fd in fs::read_dir(format!("/proc/{pid}/fd"))? {
        let Ok(path) = fs::read_link(fd?.path()) else {
            continue;
        };
        let Some(index) = playback_index(&path.to_string_lossy()) else {
            continue;
        };
        if card.replace(index).is_some_and(|old| old != index) {
            return Err("检测到多个播放设备，无法确定目标声卡".into());
        }
    }
    if pid != crate::voice::worker::pid().unwrap_or_else(std::process::id) {
        return Err("音频设备已重连，请重新确认".into());
    }
    // Use the stable ALSA ID so unplugging USB cannot redirect a later write by index.
    card.map(|i| {
        let id = fs::read_to_string(format!("/proc/asound/card{i}/id"))?;
        Ok(id.trim().to_owned())
    })
    .transpose()
}

impl Output {
    fn select() -> R<Self> {
        let card = active_card()?;
        if card.is_none() {
            for output in [Self::PipeWire, Self::Pulse] {
                if output.level().is_ok() {
                    return Ok(output);
                }
            }
        }
        for control in ["Master", "PCM", "Speaker", "Headphone"] {
            let output = Self::Alsa {
                card: card.clone(),
                control,
            };
            if output.level().is_ok() {
                return Ok(output);
            }
        }
        Err("找不到可调节的播放通道，请检查 wpctl、pactl 或 amixer 和声卡权限".into())
    }

    fn mixer(card: &Option<String>) -> Command {
        let mut c = Command::new("amixer");
        if let Some(id) = card {
            c.args(["-c", id]);
        }
        c
    }

    fn level(&self) -> R<Level> {
        let level = match self {
            Self::PipeWire => wp_level(&read(Command::new("wpctl").args(["get-volume", WP]))?),
            Self::Pulse => {
                let channels =
                    percentages(&read(Command::new("pactl").args(["get-sink-volume", PA]))?);
                let mute = read(Command::new("pactl").args(["get-sink-mute", PA]))?;
                let muted = match mute.trim() {
                    "Mute: yes" => true,
                    "Mute: no" => false,
                    _ => return Err("无法读取静音状态".into()),
                };
                (!channels.is_empty()).then_some(Level {
                    channels,
                    muted: Some(muted),
                })
            }
            Self::Alsa { card, control } => {
                alsa_level(&read(Self::mixer(card).args(["sget", control]))?)
            }
        };
        level.ok_or_else(|| "无法解析播放音量".into())
    }

    fn command(&self, action: Action) -> R<Command> {
        let alsa = matches!(self, Self::Alsa { .. });
        let arg = match action {
            Action::Volume { value: v @ 0..=80 } => format!("{v}%"),
            Action::Mute => if alsa { "mute" } else { "1" }.into(),
            Action::Unmute => if alsa { "unmute" } else { "0" }.into(),
            _ => return Err("无效的音量操作".into()),
        };
        let volume = matches!(action, Action::Volume { .. });
        let mut cmd = match self {
            Self::PipeWire => {
                let mut c = Command::new("wpctl");
                c.args([if volume { "set-volume" } else { "set-mute" }, WP]);
                c
            }
            Self::Pulse => {
                let mut c = Command::new("pactl");
                c.args([
                    if volume {
                        "set-sink-volume"
                    } else {
                        "set-sink-mute"
                    },
                    PA,
                ]);
                c
            }
            Self::Alsa { card, control } => {
                let mut c = Self::mixer(card);
                c.args(["sset", control, "playback"]);
                c
            }
        };
        cmd.arg(arg);
        Ok(cmd)
    }
}

pub(super) fn apply(action: Action) -> R<String> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().map_err(|_| "音量控制不可用")?;
    let output = Output::select()?;
    if !run_command(&mut output.command(action)?)?.status.success() {
        return Err("设置失败，请检查播放通道是否支持音量或静音".into());
    }
    output
        .level()
        .map_err(|_| "已发送音量操作，但无法回读确认")?
        .verify(action)
}

#[cfg(test)]
mod tests;

pub(super) fn probe() -> R<String> {
    let route = Output::select()?;
    Ok(match route {
        Output::PipeWire => "PipeWire".into(),
        Output::Pulse => "PulseAudio".into(),
        Output::Alsa { control, .. } => format!("ALSA {control}"),
    })
}
