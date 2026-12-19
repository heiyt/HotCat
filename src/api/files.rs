//! Authenticated browser access to the same private directory as the file tools.
//! The browser cannot submit a path outside the workspace or upload arbitrary bytes.
use super::*;
use rusqlite::{params, OptionalExtension};

pub(super) fn request(a: &App, op: &str, x: &V) -> R<V> {
    let name = field(x, "name");
    let db = a.db();
    if db.setting()?["files"] != true {
        return Err("请在设置中启用工作区".into());
    }
    if op == "file_save_reply" {
        let chat = x["active"].as_i64().ok_or("缺少聊天")?;
        let msg = x["message"].as_i64().ok_or("缺少消息")?;
        if db.active()? != chat {
            return Err("聊天已切换，请返回原聊天保存".into());
        }
        let body: String =
            db.0.query_row(
                "SELECT txt FROM msg WHERE chat=? AND id=? AND role='assistant'",
                [chat, msg],
                |r| r.get(0),
            )
            .optional()?
            .ok_or("这条回复已不存在")?;
        let body = dialog::history_text(&body);
        let _guard = a.file_lock.lock().unwrap();
        let mut batch = workspace::NewFiles::default();
        let receipt = batch.create(&a.files, name.trim(), body)?;
        db.0.execute(
            "INSERT INTO msg_files(msg,receipts) VALUES(?1,json_array(json(?2)))
            ON CONFLICT(msg) DO UPDATE SET receipts=json_insert(receipts,'$[#]',json(?2))",
            params![msg, receipt.to_string()],
        )?;
        batch.commit();
        return Ok(receipt);
    }
    drop(db);
    let _guard = a.file_lock.lock().unwrap();
    match op {
        "versions" => {
            let p = a.files.join(".versions");
            Ok(json!(if p.try_exists()? {
                workspace::list(&p)?
            } else {
                vec![]
            }))
        }
        "restore" => {
            workspace::restore(&a.files, field(x, "version"), name)?;
            Ok(json!({"ok":true}))
        }
        "file_catalog" => Ok(V::Array(workspace::catalog(&a.files)?)),
        "file_preview" => {
            let body = workspace::attachment(&a.files, name)?;
            let mut info = workspace::binary_receipt(name, &body);
            if x.get("sha256").is_some() && x["sha256"] != info["sha256"] {
                return Err("原文件已变更，请从工作区查看当前版本".into());
            }
            let mime = terminal::outputs::image(name, &body);
            if mime.is_some() || body.contains(&0) || std::str::from_utf8(&body).is_err() {
                let mime = mime.unwrap_or("application/octet-stream");
                use base64::Engine;
                info["mime"] = json!(mime);
                info["base64"] = json!(base64::engine::general_purpose::STANDARD.encode(body));
            } else {
                info["content"] = json!(String::from_utf8(body)?);
            }
            Ok(info)
        }
        _ => Err("未知文件操作".into()),
    }
}
