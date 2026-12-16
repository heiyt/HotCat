//! Non-executable drafts in one private directory. Updates retain the previous inode.
use super::*;
use std::{
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
pub fn validate_name(name: &str) -> R<()> {
    if name.trim().is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
        || name.len() > 180
    {
        return Err("仅支持工作区内单层普通文件".into());
    }
    Ok(())
}
pub fn path(root: &Path, name: &str) -> R<PathBuf> {
    validate_name(name)?;
    let p = root.join(name);
    if let Ok(m) = p.symlink_metadata() {
        if !m.is_file() || m.nlink() != 1 {
            return Err("拒绝链接和特殊文件".into());
        }
    }
    Ok(p)
}
pub fn read(root: &Path, name: &str) -> R<String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path(root, name)?)?;
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.len() > 64_000 {
        return Err("仅支持不超过 64 KB 的普通文件".into());
    }
    let mut body = String::new();
    file.take(64_001).read_to_string(&mut body)?;
    Ok(body)
}
fn backup(root: &Path, p: &Path) -> R<String> {
    let bin = root.join(".versions");
    private_dir(&bin)?;
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let name = format!(
        "{}-{}",
        id,
        p.file_name().ok_or("文件名无效")?.to_string_lossy()
    );
    fs::hard_link(p, bin.join(&name))?;
    Ok(name)
}
pub fn change(root: &Path, action: &str, args: &V) -> R<String> {
    let name = field(args, "name");
    let p = path(root, name)?;
    if action == "trash_file" {
        let version = backup(root, &p)?;
        fs::remove_file(&p)?;
        return Ok(format!("已移入回收区 {version}"));
    }
    if action == "rename_file" {
        let new = path(root, field(args, "new_name"))?;
        fs::hard_link(&p, &new)?;
        fs::remove_file(&p)?;
        return Ok("重命名完成".into());
    }
    if action == "save_file" && p.try_exists()? {
        return Err("同名文件已存在，未覆盖，请换一个文件名".into());
    }
    let data = args["content"].as_str().ok_or("缺少文件正文")?.as_bytes();
    if action == "save_file" && field(args, "content").trim().is_empty() {
        return Err("文件正文为空，未保存".into());
    }
    if data.len() > 64000 {
        return Err("文件过大".into());
    }
    let staged = root.join(".staging");
    private_dir(&staged)?;
    let tmp = staged.join(format!(
        "draft-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let write = (|| -> R<()> {
        f.write_all(data)?;
        f.sync_all()?;
        if fs::read(&tmp)? != data {
            return Err("校验失败".into());
        }
        if action == "save_file" {
            fs::hard_link(&tmp, &p)?;
        } else if action == "update_file" {
            let old = backup(root, &p)?;
            if let Err(e) = fs::rename(&tmp, &p) {
                fs::remove_file(root.join(".versions").join(old))?;
                return Err(e.into());
            }
        } else {
            return Err("未知写入动作".into());
        }
        Ok(())
    })();
    if tmp.exists() {
        fs::remove_file(&tmp)?
    }
    write?;
    // Never acknowledge a staged write. Reopen the published name and verify bytes.
    fs::File::open(root)?.sync_all()?;
    let saved = read(root, name)?;
    if saved.as_bytes() != data {
        return Err("工作区文件校验失败，请核对文件".into());
    }
    Ok(receipt(name, &saved).to_string())
}
pub fn receipt(name: &str, body: &str) -> V {
    let digest = ring::digest::digest(&ring::digest::SHA256, body.as_bytes());
    let mut hash = String::with_capacity(64);
    use std::fmt::Write as _;
    for byte in digest.as_ref() {
        write!(hash, "{byte:02x}").unwrap();
    }
    json!({"name":name,"bytes":body.len(),"sha256":hash})
}

pub fn create(root: &Path, name: &str, body: &str) -> R<V> {
    let value = change(root, "save_file", &json!({"name":name,"content":body}))?;
    Ok(serde_json::from_str(&value)?)
}

// Return metadata only. Reading the contents requires a separate authenticated request.
pub fn catalog(root: &Path) -> R<Vec<V>> {
    let mut entries = vec![];
    for e in fs::read_dir(root)? {
        let e = e?;
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if validate_name(&name).is_err() {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        if !m.is_file() || m.nlink() != 1 || m.len() > 64000 {
            continue;
        }
        entries.push(json!({"name":name,"bytes":m.len(),"modified":m.mtime()}));
    }
    entries.sort_by_key(|v| std::cmp::Reverse(v["modified"].as_i64()));
    Ok(entries)
}
pub fn restore(root: &Path, version: &str, name: &str) -> R<()> {
    let old = path(&root.join(".versions"), version)?;
    let target = path(root, name)?;
    fs::hard_link(&old, target)?;
    fs::remove_file(old)?;
    Ok(())
}
pub fn list(root: &Path) -> R<Vec<String>> {
    Ok(fs::read_dir(root)?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .take(200)
        .collect())
}
#[test]
fn filenames() {
    for n in ["", "..", "../../x", "/etc/passwd", ".staging", "dir/name"] {
        assert!(path(Path::new("."), n).is_err())
    }
}
