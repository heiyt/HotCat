//! Non-executable drafts in one private directory. Updates retain the previous inode.
use super::*;
use std::{
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
pub const NAME_LIMIT: usize = 180;
pub fn validate_name(name: &str) -> R<()> {
    if name.trim().is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
        || name.len() > NAME_LIMIT
    {
        return Err("仅支持工作区内单层普通文件".into());
    }
    Ok(())
}
pub fn path(root: &Path, name: &str) -> R<PathBuf> {
    validate_name(name)?;
    ordinary(root.join(name))
}
fn ordinary(p: PathBuf) -> R<PathBuf> {
    match p.symlink_metadata() {
        Ok(m) if !m.is_file() || m.nlink() != 1 => return Err("拒绝链接和特殊文件".into()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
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
    if body.len() > 64_000 {
        return Err("文件过大".into());
    }
    Ok(body)
}
fn version_path(root: &Path, p: &Path) -> R<PathBuf> {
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
    Ok(bin.join(name))
}

// Same-filesystem move without replacing a concurrently created destination.
fn move_new(old: &Path, new: &Path) -> R<()> {
    fs::hard_link(old, new)?;
    if let Err(e) = fs::remove_file(old) {
        fs::remove_file(new)?;
        return Err(e.into());
    }
    Ok(())
}
pub fn change(root: &Path, action: &str, args: &V) -> R<String> {
    let name = field(args, "name");
    let p = path(root, name)?;
    if action == "trash_file" {
        let version = version_path(root, &p)?;
        move_new(&p, &version)?;
        return Ok(format!(
            "已移入回收区 {}",
            version.file_name().unwrap().to_string_lossy()
        ));
    }
    if action == "rename_file" {
        let new = path(root, field(args, "new_name"))?;
        move_new(&p, &new)?;
        return Ok("重命名完成".into());
    }
    let body = args["content"].as_str().ok_or("缺少文件正文")?;
    if body.len() > 64000 {
        return Err("文件过大".into());
    }
    let mut batch = NewFiles::default();
    let saved = match action {
        "save_file" => batch.create(root, name, body)?,
        "update_file" => batch.write(root, name, body.as_bytes(), true)?,
        _ => return Err("未知写入动作".into()),
    };
    batch.commit();
    Ok(saved.to_string())
}

/// Keep the file lock until the caller has committed the SQLite receipts.
/// On failure only remove names still pointing at the inodes created here.
#[derive(Default)]
pub struct NewFiles(Vec<(PathBuf, fs::File)>);

impl Drop for NewFiles {
    fn drop(&mut self) {
        for (path, file) in self.0.drain(..) {
            if let (Ok(current), Ok(saved)) = (path.symlink_metadata(), file.metadata()) {
                if (current.dev(), current.ino()) == (saved.dev(), saved.ino()) {
                    if let Err(e) = fs::remove_file(path) {
                        eprintln!("撤销文件发布失败：{e}");
                    }
                }
            }
        }
    }
}

impl NewFiles {
    pub fn commit(mut self) {
        self.0.clear();
    }
    pub fn create(&mut self, root: &Path, name: &str, body: &str) -> R<V> {
        if body.trim().is_empty() || body.len() > 64_000 {
            return Err("文件正文为空或超过 64 KB，未保存".into());
        }
        self.add(root, name, body.as_bytes())
    }
    pub fn add(&mut self, root: &Path, name: &str, data: &[u8]) -> R<V> {
        self.write(root, name, data, false)
    }
    fn write(&mut self, root: &Path, name: &str, data: &[u8], replace: bool) -> R<V> {
        let p = path(root, name)?;
        if !replace && p.try_exists()? {
            return Err("同名文件已存在，未覆盖，请换一个文件名".into());
        }
        if data.len() > MAX_FILE {
            return Err("附件超过 2 MiB".into());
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
            if !replace {
                fs::hard_link(&tmp, &p)?;
                self.0.push((p, f));
            } else {
                let old = version_path(root, &p)?;
                fs::hard_link(&p, &old)?;
                if let Err(e) = fs::rename(&tmp, &p) {
                    fs::remove_file(old)?;
                    return Err(e.into());
                }
            }
            Ok(())
        })();
        if tmp.exists() {
            fs::remove_file(&tmp)?
        }
        write?;
        // Never acknowledge a staged write. Reopen the published name and verify bytes.
        fs::File::open(root)?.sync_all()?;
        let saved = attachment(root, name)?;
        if saved != data {
            return Err("工作区文件校验失败，请核对文件".into());
        }
        Ok(binary_receipt(name, &saved))
    }
}
pub fn receipt(name: &str, body: &str) -> V {
    binary_receipt(name, body.as_bytes())
}
pub const MAX_FILE: usize = 2 * 1024 * 1024;
pub fn attachment(root: &Path, name: &str) -> R<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path(root, name)?)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err("仅支持普通文件".into());
    }
    let mut buf = Vec::new();
    file.take(MAX_FILE as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > MAX_FILE {
        return Err("附件超过 2 MiB".into());
    }
    Ok(buf)
}
pub fn binary_receipt(name: &str, body: &[u8]) -> V {
    let digest = ring::digest::digest(&ring::digest::SHA256, body);
    let mut hash = String::with_capacity(64);
    use std::fmt::Write as _;
    for byte in digest.as_ref() {
        write!(hash, "{byte:02x}").unwrap();
    }
    json!({"name":name,"bytes":body.len(),"sha256":hash})
}

// Return metadata only. Reading the contents requires a separate authenticated request.
pub fn catalog(root: &Path) -> R<Vec<V>> {
    if !root.symlink_metadata()?.is_dir() {
        return Err("目录不可为链接".into());
    }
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
        if !m.is_file() || m.nlink() != 1 || m.len() > MAX_FILE as u64 {
            continue;
        }
        entries.push(json!({"name":name,"bytes":m.len(),"modified":m.mtime()}));
    }
    entries.sort_by(|a, b| {
        b["modified"]
            .as_i64()
            .cmp(&a["modified"].as_i64())
            .then_with(|| field(a, "name").cmp(field(b, "name")))
    });
    Ok(entries)
}
pub fn restore(root: &Path, version: &str, name: &str) -> R<()> {
    // The timestamp belongs to the version, not to the original name's byte budget.
    let (stamp, original) = version.split_once('-').ok_or("无效的文件版本")?;
    if stamp.is_empty() || stamp.len() > 39 || !stamp.bytes().all(|b| b.is_ascii_digit()) {
        return Err("无效的文件版本".into());
    }
    validate_name(original)?;
    let bin = root.join(".versions");
    private_dir(&bin)?;
    let old = ordinary(bin.join(version))?;
    let target = path(root, name)?;
    move_new(&old, &target)
}
pub fn list(root: &Path) -> R<Vec<String>> {
    if !root.symlink_metadata()?.is_dir() {
        return Err("目录不可为链接".into());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || name.chars().any(char::is_control) {
            continue;
        }
        if entry
            .metadata()
            .is_ok_and(|m| m.is_file() && m.nlink() == 1)
        {
            names.push(name);
        }
    }
    names.sort_unstable_by(|a, b| b.cmp(a));
    names.truncate(200);
    Ok(names)
}
#[test]
fn filenames() {
    for n in ["", "..", "../../x", "/etc/passwd", ".staging", "dir/name"] {
        assert!(path(Path::new("."), n).is_err())
    }
}

#[cfg(test)]
pub fn test_root(tag: &str) -> PathBuf {
    let mut nonce = [0u8; 8];
    getrandom::getrandom(&mut nonce).unwrap();
    let root = std::env::temp_dir().join(format!("hotcat-{tag}-{}", u64::from_ne_bytes(nonce)));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    root
}

#[test]
fn version_round_trip_at_name_limit() -> R<()> {
    let root = test_root("versions");
    let name = "猫".repeat(60);
    change(&root, "save_file", &json!({"name":name, "content":"one"}))?;
    change(&root, "update_file", &json!({"name":name, "content":"two"}))?;
    let versions = list(&root.join(".versions"))?;
    assert_eq!(versions.len(), 1);
    assert!(versions[0].len() > NAME_LIMIT);
    assert!(restore(&root, &versions[0], &name).is_err());
    assert!(restore(&root, "../bad", "old").is_err());
    restore(&root, &versions[0], "old")?;
    assert_eq!(read(&root, "old")?, "one");
    assert_eq!(read(&root, &name)?, "two");
    change(&root, "trash_file", &json!({"name":name}))?;
    let versions = list(&root.join(".versions"))?;
    restore(&root, &versions[0], &name)?;
    assert_eq!(read(&root, &name)?, "two");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rollback_leaves_a_replaced_path_alone() -> R<()> {
    let root = test_root("rollback");
    let mut batch = NewFiles::default();
    batch.create(&root, "first", "one")?;
    batch.create(&root, "next", "two")?;
    fs::write(root.join("other"), "replacement")?;
    fs::rename(root.join("other"), root.join("next"))?;
    drop(batch);
    assert!(!root.join("first").exists());
    assert_eq!(read(&root, "next")?, "replacement");
    fs::remove_dir_all(root)?;
    Ok(())
}
