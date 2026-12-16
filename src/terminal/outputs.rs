//! Treat the entire child output as untrusted, including names and lengths.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
pub type Files = Vec<(String, Vec<u8>)>;
pub fn image(name: &str, data: &[u8]) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    if n.ends_with(".png")
        && data.starts_with(b"\x89PNG\r\n\x1a\n")
        && data.len() >= 33
        && &data[12..16] == b"IHDR"
        && [16, 20]
            .iter()
            .all(|&i| (1..=4096).contains(&u32::from_be_bytes(data[i..i + 4].try_into().unwrap())))
    {
        Some("image/png")
    } else if (n.ends_with(".jpeg") || n.ends_with(".jpg")) && data.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if n.ends_with(".webp") && data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP")
    {
        Some("image/webp")
    } else {
        None
    }
}
pub fn decode(raw: &[u8]) -> R<Files> {
    let values: Vec<(String, String)> = serde_json::from_slice(raw)?;
    if values.len() > 6 {
        return Err("最多生成六个文件".into());
    }
    let mut files = Vec::new();
    for (name, b64) in values {
        files.push((name, STANDARD.decode(b64)?));
    }
    validate(&files)?;
    Ok(files)
}

/// Export only the private outbox of the approved command. A directory diff of
/// the shared workspace also captures concurrent chat, user and job writes.
pub fn collect(root: &std::path::Path) -> R<Files> {
    let mut files = Vec::new();
    for entry in fs::read_dir(root)? {
        if files.len() == 6 {
            return Err("最多生成六个文件".into());
        }
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| "附件名称无效")?;
        let data = workspace::attachment(root, &name)?;
        files.push((name, data));
    }
    validate(&files)?;
    Ok(files)
}
fn validate(files: &Files) -> R<()> {
    let mut total = 0;
    let mut seen = std::collections::HashSet::new();
    for (name, data) in files {
        workspace::validate_name(name)?;
        if name.trim() != name
            || name
                .chars()
                .any(|c| matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
            || !seen.insert(name)
        {
            return Err("附件名称无效或重复".into());
        }
        total += data.len();
        if total > 4 * 1024 * 1024 || data.len() > workspace::MAX_FILE {
            return Err("输出文件超过限制".into());
        }
        let suffix = name
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(suffix.as_str(), "png" | "jpg" | "jpeg" | "webp") && image(name, data).is_none()
        {
            return Err("图片无效或 PNG 边长超过4096".into());
        }
        if matches!(
            suffix.as_str(),
            "py" | "sh" | "bash" | "js" | "html" | "exe" | "bat" | "cmd" | "ps1" | "desktop"
        ) {
            return Err("请用工作区文本工具单独保存程序".into());
        }
    }
    Ok(())
}

fn available_name(root: &std::path::Path, name: &str) -> R<String> {
    if !workspace::path(root, name)?.try_exists()? {
        return Ok(name.to_owned());
    }
    let (stem, ext) = name.rfind('.').map_or((name, ""), |i| name.split_at(i));
    for i in 2..=1000 {
        let suffix = format!("-{i}{ext}");
        let mut prefix = stem;
        while prefix.len() + suffix.len() > workspace::NAME_LIMIT {
            let Some((cut, _)) = prefix.char_indices().next_back() else {
                return Err("文件扩展名过长，无法另存".into());
            };
            prefix = &prefix[..cut];
        }
        let candidate = format!("{prefix}{suffix}");
        if !workspace::path(root, &candidate)?.try_exists()? {
            return Ok(candidate);
        }
    }
    Err("同名文件过多，请先整理工作区".into())
}

// The caller already holds the database lock. Never acquire it below the file lock.
pub fn publish(a: &App, files: Files, record: impl FnOnce(&[V]) -> R<()>) -> R<Vec<V>> {
    let _lock = a.file_lock.lock().unwrap();
    save_batch(&a.files, files, record)
}

fn save_batch(
    root: &std::path::Path,
    files: Files,
    record: impl FnOnce(&[V]) -> R<()>,
) -> R<Vec<V>> {
    let mut batch = workspace::NewFiles::default();
    let mut saved = Vec::with_capacity(files.len());
    for (name, bytes) in files {
        let target = available_name(root, &name)?;
        saved.push(batch.add(root, &target, &bytes)?);
    }
    record(&saved)?;
    batch.commit();
    Ok(saved)
}
#[test]
fn reject_invalid_outputs() {
    for name in [
        "../a.txt",
        ".hidden.txt",
        "wrong.png",
        "a.py",
        "a.html",
        "a.txt ",
    ] {
        assert!(decode(json!([[name, "YQ=="]]).to_string().as_bytes()).is_err());
    }
    assert_eq!(decode(br#"[["a.txt","YQ=="]]"#).unwrap()[0].1, b"a");
}

#[test]
fn file_or_database_failure_retracts_the_whole_batch() -> R<()> {
    let root = workspace::test_root("publish");
    fs::write(root.join("existing"), b"unchanged")?;
    fs::create_dir(root.join("blocked"))?;
    let files = vec![("first".into(), vec![1]), ("blocked".into(), vec![2])];
    assert!(save_batch(&root, files, |_| panic!("partial batch")).is_err());
    assert!(!root.join("first").exists());
    let files = vec![("first".into(), vec![1]), ("existing".into(), vec![2])];
    assert!(save_batch(&root, files, |saved| {
        assert_eq!(saved.len(), 2);
        Err("receipt insert failed".into())
    })
    .is_err());
    assert_eq!(workspace::list(&root)?, ["existing"]);
    assert_eq!(workspace::read(&root, "existing")?, "unchanged");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn collisions_keep_extensions_and_utf8_boundaries() -> R<()> {
    let root = workspace::test_root("names");
    let name = format!("ab{}.csv", "猫".repeat(58));
    fs::write(root.join(&name), b"old")?;
    fs::write(root.join("NOTES"), b"old")?;
    fs::write(root.join("NOTES-2"), b"old")?;
    let files = vec![(name.clone(), vec![1]), ("NOTES".into(), vec![2])];
    let first = save_batch(&root, files.clone(), |_| Ok(()))?;
    let second = save_batch(&root, files, |_| Ok(()))?;
    assert_eq!(first[1]["name"], "NOTES-3");
    assert_eq!(second[1]["name"], "NOTES-4");
    let renamed = field(&second[0], "name");
    assert!(renamed.ends_with("-3.csv") && renamed.len() <= workspace::NAME_LIMIT);
    assert_eq!(workspace::read(&root, &name)?, "old");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn host_only_collects_explicit_artifacts() -> R<()> {
    let root = workspace::test_root("outbox");
    let outbox = root.join(".host-test");
    fs::create_dir(&outbox)?;
    fs::write(root.join("concurrent.txt"), b"unrelated")?;
    assert!(collect(&outbox)?.is_empty());
    fs::write(outbox.join("result.txt"), b"mine")?;
    assert_eq!(
        collect(&outbox)?,
        vec![("result.txt".to_string(), b"mine".to_vec())]
    );
    std::os::unix::fs::symlink(root.join("concurrent.txt"), outbox.join("not-mine"))?;
    assert!(collect(&outbox).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}
