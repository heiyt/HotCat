//! Authenticated browser access to the same private directory as the file tools.
//! The browser cannot submit a path outside the workspace or upload arbitrary bytes.
use super::*;
use rusqlite::{params, OptionalExtension};

pub(super) fn request(a: &App, op: &str, x: &V) -> R<V> {
    let name = field(x, "name").trim();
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
        let _guard = a.file_lock.lock().unwrap();
        let receipt = workspace::create(&a.files, name, &body)?;
        db.0.execute(
            "INSERT INTO msg_files(msg,receipts) VALUES(?1,json_array(json(?2)))
            ON CONFLICT(msg) DO UPDATE SET receipts=json_insert(receipts,'$[#]',json(?2))",
            params![msg, receipt.to_string()],
        )?;
        return Ok(receipt);
    }
    drop(db);
    let _guard = a.file_lock.lock().unwrap();
    match op {
        "file_catalog" => Ok(V::Array(workspace::catalog(&a.files)?)),
        "file_preview" => {
            let body = workspace::read(&a.files, name)?;
            let mut info = workspace::receipt(name, &body);
            if x.get("sha256").is_some() && x["sha256"] != info["sha256"] {
                return Err("原文件已变更，请从工作区查看当前版本".into());
            }
            info["content"] = json!(body);
            Ok(info)
        }
        _ => Err("未知文件操作".into()),
    }
}
