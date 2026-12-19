//! Prefer direct write if already permitted. Otherwise ask this user's active
//! graphical session via logind. No privileged helper or permission changes.
use super::*;
use std::os::unix::fs::MetadataExt;

fn session_call(cmd: &mut Command) -> R<String> {
    let out = run_command(cmd)?;
    if !out.status.success() {
        return Err("桌面会话不可用或系统拒绝调节背光".into());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_string())
}
fn session_path() -> R<String> {
    let uid = fs::metadata("/proc/self")?.uid().to_string();
    let sid = session_call(Command::new("loginctl").args([
        "show-user",
        &uid,
        "-p",
        "Display",
        "--value",
    ]))?;
    if sid.is_empty() {
        return Err("没有可调节背光的图形会话".into());
    }
    let session = session_call(Command::new("busctl").args([
        "--system",
        "call",
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "GetSession",
        "s",
        &sid,
    ]))?;
    let path = session
        .split('"')
        .nth(1)
        .filter(|s| s.starts_with("/org/freedesktop/login1/session/"))
        .ok_or("无法定位图形会话")?;
    Ok(path.into())
}
pub(super) fn probe() -> R<String> {
    let root = fs::read_dir("/sys/class/backlight")?
        .next()
        .ok_or("没有检测到背光设备")??
        .path();
    let level = fs::read_to_string(root.join("max_brightness"))?
        .trim()
        .parse::<u32>()?;
    if level == 0 {
        return Err("背光上限无效".into());
    }
    let name = root.join("brightness");
    fs::read_to_string(&name)?;
    if fs::OpenOptions::new().write(true).open(name).is_ok() {
        return Ok("Linux backlight".into());
    }
    session_path()?;
    Ok("login1 会话，执行时确认权限".into())
}
fn set_by_session(device: &str, target: i64) -> R<()> {
    let path = session_path()?;
    session_call(Command::new("busctl").args([
        "--system",
        "call",
        "org.freedesktop.login1",
        &path,
        "org.freedesktop.login1.Session",
        "SetBrightness",
        "ssu",
        "backlight",
        device,
        &target.to_string(),
    ]))?;
    Ok(())
}

pub(super) fn set(v: i64) -> R<String> {
    let device = fs::read_dir("/sys/class/backlight")?
        .next()
        .ok_or("没有可用背光")??;
    let path = device.path();
    let max = fs::read_to_string(path.join("max_brightness"))?
        .trim()
        .parse::<u32>()?;
    if max == 0 {
        return Err("设备亮度上限无效".into());
    }
    let target = (i64::from(max) * v / 100).max(1);
    let brightness = path.join("brightness");
    if let Err(e) = fs::write(&brightness, target.to_string()) {
        if e.kind() != std::io::ErrorKind::PermissionDenied {
            return Err(e.into());
        }
        set_by_session(device.file_name().to_str().ok_or("无效背光设备名")?, target)?;
    }
    for _ in 0..10 {
        if fs::read_to_string(&brightness)?.trim().parse::<i64>()? == target {
            return Ok(format!("亮度 {v}%（{target}/{max}）"));
        }
        thread::sleep(Duration::from_millis(35));
    }
    Err("亮度回读与目标不一致".into())
}
