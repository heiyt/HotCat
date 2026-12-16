//! A tool notice is UI state, never model dialogue. Publish immediately so an
//! interrupted turn still has a download. Only its own turn can fold it into
//! the final answer, by an internal handle that never comes from the model.
use super::*;

pub struct AttachmentNotice(i64);

impl Store {
    pub(super) fn attach(&self, msg: i64, files: &[V]) -> R<()> {
        if !files.is_empty() {
            self.0.execute(
                "INSERT INTO msg_files(msg,receipts) VALUES(?,?)",
                params![msg, serde_json::to_string(files)?],
            )?;
        }
        Ok(())
    }
    pub fn tool_notice(&self, chat: i64, text: &str, files: &[V]) -> R<AttachmentNotice> {
        let tx = self.0.unchecked_transaction()?;
        let id = self.message(chat, "receipt", text, None)?;
        self.attach(id, files)?;
        tx.commit()?;
        Ok(AttachmentNotice(id))
    }
    pub fn complete_reply(
        &self,
        chat: i64,
        text: &str,
        speaker: Option<Who>,
        web: Option<&sources::Sources>,
        drafts: &[V],
        notices: &[AttachmentNotice],
    ) -> R<()> {
        if notices.is_empty() {
            return self.reply(chat, text, speaker, web, drafts);
        }
        let tx = self.0.unchecked_transaction()?;
        let mut files = Vec::new();
        for notice in notices {
            let raw: String = tx.query_row(
                "SELECT receipts FROM msg_files JOIN msg ON msg.id=msg_files.msg
                WHERE msg.id=? AND msg.chat=? AND msg.role='receipt'",
                params![notice.0, chat],
                |r| r.get(0),
            )?;
            files.extend(serde_json::from_str::<Vec<V>>(&raw)?);
        }
        files.extend_from_slice(drafts);
        self.write_reply(chat, text, speaker, web, &files)?;
        for notice in notices {
            tx.execute(
                "DELETE FROM msg WHERE id=? AND chat=? AND role='receipt'",
                params![notice.0, chat],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[test]
fn only_published_outputs_follow_their_turn() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    let chat = d.start("画一张图", Some(Who::Owner))?;
    let pic = json!({"name":"house.png","sha256":"img"});
    let script = json!({"name":"house.py","sha256":"src"});
    let notices = [d.tool_notice(chat, "已生成图片", std::slice::from_ref(&pic))?];
    // Interruption or failed final commit must not lose the image.
    assert!(d
        .complete_reply(chat + 1, "答复", None, None, &[], &notices)
        .is_err());
    let timeline = d.timeline(chat, 20)?;
    assert_eq!(timeline[1]["files"][0], pic);
    assert_eq!(timeline[1]["role"], "assistant");
    assert_eq!(d.history(chat, 24)?.len(), 1);
    d.complete_reply(
        chat,
        "画好啦",
        Some(Who::Owner),
        None,
        std::slice::from_ref(&script),
        &notices,
    )?;
    let rows = d.timeline(chat, 20)?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["files"], json!([pic, script]));
    assert_eq!(rows[1]["voice"], Who::Owner.label());
    d.tool_notice(chat, "运行日志：不应进入后续聊天", &[])?;
    d.reply(chat, "house.py · 已生成附件", None, None, &[pic])?;
    d.reply(chat, "house.py · 已生成附件", Some(Who::Owner), None, &[])?;
    let anchor = d.last_message()?;
    d.start("再画一张", Some(Who::Owner))?;
    let history = d.history(chat, 2)?;
    assert_eq!(history[0]["content"], "画好啦");
    assert_eq!(history[1]["content"], "再画一张");
    assert_eq!(d.history_until(chat, anchor)?.len(), 2);
    assert_eq!(d.timeline(chat, 20)?.len(), 6);
    Ok(())
}
