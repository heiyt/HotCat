//! Linux ARM64 runner for one explicitly reviewed UTF-8 Python snapshot.
//! Never retry outside the namespace. No service directory or project mounts.
use super::*;
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

const MAX_OUTPUT: u64 = 8192;
pub struct ResultText {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

fn isolated() -> R<Command> {
    let status = fs::read_to_string("/proc/self/status")?;
    let uid = status
        .lines()
        .find_map(|s| s.strip_prefix("Uid:"))
        .ok_or("无法确认运行用户")?;
    if uid.split_whitespace().any(|u| u == "0") {
        return Err("请使用普通用户确认脚本".into());
    }
    let mut cmd = Command::new("/usr/bin/setpriv");
    cmd.env_clear().args([
        "--no-new-privs",
        "/usr/bin/bwrap",
        "--unshare-user",
        "--unshare-all",
        "--disable-userns",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--ro-bind",
        "/usr/bin/python3",
        "/usr/bin/python3",
        "--ro-bind",
        "/usr/bin/prlimit",
        "/usr/bin/prlimit",
        "--ro-bind",
        "/dev/null",
        "/dev/null",
    ]);
    // Fedora and Debian ARM64 use different interpreter/library locations.
    if std::path::Path::new("/usr/lib64/ld-linux-aarch64.so.1").exists()
        || std::path::Path::new("/usr/lib64/libc.so.6").exists()
    {
        cmd.args([
            "--ro-bind",
            "/usr/lib64",
            "/usr/lib64",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--ro-bind",
            "/usr/lib/ld-linux-aarch64.so.1",
            "/lib/ld-linux-aarch64.so.1",
        ]);
    } else {
        cmd.args([
            "--ro-bind",
            "/usr/lib",
            "/usr/lib",
            "--symlink",
            "usr/lib",
            "/lib",
        ]);
    }
    cmd.args([
        "--chdir",
        "/",
        "--remount-ro",
        "/",
        "/usr/bin/prlimit",
        "--cpu=2:2",
        "--as=134217728:134217728",
        "--fsize=0:0",
        "--nofile=32:32",
        "--core=0:0",
        "--nproc=0:0",
        "--",
        "/usr/bin/python3",
        "-I",
        "-S",
        "-B",
        "-c",
        "import sys; exec(compile(sys.stdin.buffer.read().decode('utf-8'), '<reviewed>', 'exec'))",
    ]);
    Ok(cmd)
}

fn drain(pipe: impl Read + Send + 'static) -> thread::JoinHandle<std::io::Result<String>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        pipe.take(MAX_OUTPUT + 1).read_to_end(&mut buf)?;
        let cut = buf.len() > MAX_OUTPUT as usize;
        buf.truncate(MAX_OUTPUT as usize);
        let mut text = String::from_utf8_lossy(&buf).into_owned();
        if cut {
            text.push_str("\n[输出已截断]");
        }
        Ok(text)
    })
}

pub fn run(source: String) -> R<ResultText> {
    let mut child = isolated()?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "无法启动隔离环境，未在主机直接运行脚本")?;
    let mut input = child.stdin.take().unwrap();
    let write = thread::spawn(move || input.write_all(source.as_bytes()));
    let stdout = drain(child.stdout.take().unwrap());
    let stderr = drain(child.stderr.take().unwrap());
    let start = Instant::now();
    let exit = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) if start.elapsed() < Duration::from_secs(5) => {
                thread::sleep(Duration::from_millis(20))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result?;
                return Err("隔离脚本超时，已停止".into());
            }
        }
    };
    let sent = write.join().map_err(|_| "脚本传输失败")?;
    if exit.success() {
        sent?;
    }
    Ok(ResultText {
        ok: exit.success(),
        stdout: stdout.join().map_err(|_| "读取脚本输出失败")??,
        stderr: stderr.join().map_err(|_| "读取脚本错误失败")??,
    })
}
