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
    pub files: outputs::Files,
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
    let libs = std::env::current_exe()?.with_file_name("plot-libs");
    if libs.is_dir() {
        cmd.arg("--ro-bind").arg(libs).arg("/plot");
    }
    if std::path::Path::new("/usr/share/fonts").is_dir() {
        cmd.args(["--ro-bind", "/usr/share/fonts", "/usr/share/fonts"]);
    }
    cmd.args([
        "--size",
        "33554432",
        "--tmpfs",
        "/out",
        "--setenv",
        "HOME",
        "/out",
        "--setenv",
        "TMPDIR",
        "/out",
        "--setenv",
        "MPLCONFIGDIR",
        "/out/.mpl",
        "--setenv",
        "MPLBACKEND",
        "Agg",
        "--setenv",
        "OPENBLAS_NUM_THREADS",
        "1",
        "--setenv",
        "OMP_NUM_THREADS",
        "1",
        "--chdir",
        "/out",
        "--remount-ro",
        "/",
        "/usr/bin/prlimit",
        "--cpu=9:9",
        "--as=402653184:402653184",
        "--fsize=2097152:2097152",
        "--nofile=32:32",
        "--core=0:0",
        "--nproc=0:0",
        "--",
        "/usr/bin/python3",
        "-I",
        "-S",
        "-B",
        "-c",
        include_str!("runner.py"),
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

pub fn run(a: &App, source: String, inputs: bool, current: impl Fn() -> bool) -> R<ResultText> {
    let cancelled = || !current() || a.stop_service.load(SeqCst);
    use base64::{engine::general_purpose::STANDARD, Engine};
    // Copy visible regular files only. No host path is writable or mounted.
    let mut data = Vec::new();
    if inputs {
        let _lock = a.file_lock.lock().unwrap();
        let mut total = 0;
        let entries = workspace::catalog(&a.files)?;
        if entries.len() > 200 {
            return Err("工作区输入超过 200 个文件，请先整理文件".into());
        }
        for entry in entries {
            let name = field(&entry, "name");
            let bytes = workspace::attachment(&a.files, name)?;
            total += bytes.len();
            if total > 16 * 1024 * 1024 {
                return Err("工作区输入超过16 MiB，请先整理文件".into());
            }
            data.push((name.to_owned(), STANDARD.encode(bytes)));
        }
    }
    let payload = serde_json::to_vec(&(source, data))?;
    let mut command = isolated()?;
    let guard = a.dispatch.lock().unwrap();
    if cancelled() {
        return Err("隔离脚本已取消，未启动".into());
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "无法启动隔离环境，未在主机直接运行脚本")?;
    drop(guard);
    let mut input = child.stdin.take().unwrap();
    let write = thread::spawn(move || input.write_all(&payload));
    let output = child.stdout.take().unwrap();
    let stdout = thread::spawn(move || {
        let mut buf = Vec::new();
        output
            .take(6 * 1024 * 1024 + 1)
            .read_to_end(&mut buf)
            .map(|_| buf)
    });
    let stderr = drain(child.stderr.take().unwrap());
    let start = Instant::now();
    let exit = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) if !cancelled() && start.elapsed() < Duration::from_secs(10) => {
                thread::sleep(Duration::from_millis(20))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result?;
                if cancelled() {
                    return Err("权限已变更或脚本已取消，未导出文件".into());
                }
                return Err("隔离脚本超时，已停止".into());
            }
        }
    };
    let sent = write.join().map_err(|_| "脚本传输失败")?;
    if exit.success() {
        sent?;
    }
    let raw = stdout.join().map_err(|_| "读取脚本输出失败")??;
    let marker = b"\0HOTCAT\0";
    let mut stdout = raw.as_slice();
    let mut files = vec![];
    if exit.success() {
        let pos = raw
            .windows(marker.len())
            .rposition(|s| s == marker)
            .ok_or("脚本未正常返回，未导出文件")?;
        files = outputs::decode(&raw[pos + marker.len()..])?;
        stdout = &raw[..pos];
    }
    let mut error_text = stderr.join().map_err(|_| "读取脚本错误失败")??;
    if !exit.success() && error_text.is_empty() {
        error_text = format!("隔离进程异常退出（{exit}），请检查资源限制")
    }
    Ok(ResultText {
        files,
        ok: exit.success(),
        stdout: String::from_utf8_lossy(&stdout[..stdout.len().min(MAX_OUTPUT as usize)])
            .into_owned(),
        stderr: error_text,
    })
}
