//! Temporary messages belong to the current call, never to private model history.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub struct GuestSession {
    context: Vec<V>,
    pub revision: u64,
    temporary: VecDeque<V>,
}
impl GuestSession {
    pub fn clear(&mut self) {
        self.context.clear();
        self.temporary.clear();
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn reset_context(&mut self) {
        self.context.clear();
    }
    fn show(
        &mut self,
        db: &db::Store,
        who: Who,
        line: &V,
        web: Option<&sources::Sources>,
    ) -> R<()> {
        // Anchor each transient line after the last stored message, including when
        // the first typed message creates a chat partway through a call.
        let mut item = line.clone();
        item["after"] = json!(db.last_message()?);
        item["voice"] = json!(who.label());
        item["temporary"] = json!(true);
        if let Some(web) = web {
            item["web"] = serde_json::to_value(web)?;
        }
        self.temporary.push_back(item);
        self.revision = self.revision.wrapping_add(1);
        if self.temporary.len() > 200 {
            self.temporary.pop_front();
        }
        Ok(())
    }
    pub fn merge(&self, mut messages: Vec<V>) -> Vec<V> {
        if !self.temporary.is_empty() {
            messages.extend(self.temporary.iter().cloned());
            // Stable order keeps the stored anchor first and preserves spoken order.
            messages.sort_by_key(|m| m["id"].as_i64().or_else(|| m["after"].as_i64()));
            messages.drain(..messages.len().saturating_sub(200));
        }
        messages
    }
    pub(super) fn begin(
        &mut self,
        db: &db::Store,
        who: Who,
        text: &str,
        save: bool,
    ) -> R<(i64, Option<i64>, Vec<V>)> {
        let line = json!({"role":"user","content":text});
        let (chat, msg) = if save {
            let (chat, msg) = db.start_turn(text, Some(who))?;
            (chat, Some(msg))
        } else {
            self.show(db, who, &line, None)?;
            (0, None)
        };
        if who == Who::Unknown {
            self.reset_context();
            return Ok((chat, msg, vec![line]));
        }
        self.context.push(line);
        if self.context.len() > 12 {
            self.context.drain(..2);
        }
        Ok((chat, msg, self.context.clone()))
    }
}

impl Turn {
    pub(super) fn commit(
        &self,
        text: &str,
        web: Option<&sources::Sources>,
        mut files: Vec<V>,
        notices: &[db::AttachmentNotice],
        output_name: &str,
    ) -> R<()> {
        let a = &self.app;
        let _guard = a.dispatch.lock().unwrap();
        let d = a.db();
        if self.job > 0 {
            // Cancellation, rescheduling and saving the result share a transaction.
            let tx = d.0.unchecked_transaction()?;
            if !d.finish_job(self.job, true, text, db::now())? {
                return Err("任务已取消".into());
            }
            // While cancellation and settings changes are excluded, verify the final
            // name on disk before committing either a successful job or chat receipt.
            let _files = (!output_name.is_empty()).then(|| a.file_lock.lock().unwrap());
            let mut batch = workspace::NewFiles::default();
            if !output_name.is_empty() {
                if !tools::can_create(&d.setting()?, self.who) {
                    return Err("文件权限已关闭，未写入工作区".into());
                }
                let saved = batch
                    .create(&a.files, output_name, text)
                    .map_err(|e| format!("文件未保存 · {e}"))?;
                files.push(saved);
            }
            if !files.is_empty() {
                tx.execute(
                    "UPDATE jobs SET files=? WHERE id=?",
                    rusqlite::params![serde_json::to_string(&files)?, self.job],
                )?;
            }
            if self.chat > 0
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chats WHERE id=?)",
                    [self.chat],
                    |r| r.get::<_, bool>(0),
                )?
            {
                d.write_reply(self.chat, text, None, web, &files)?;
            }
            tx.commit()?;
            batch.commit();
            return Ok(());
        }
        self.check()?;
        if self.chat > 0 {
            d.complete_reply(
                self.chat,
                text,
                self.voice.then_some(self.who),
                web,
                &files,
                notices,
            )?;
        }
        if !self.who.personal() {
            let mut guest = a.guest.lock().unwrap();
            let line = json!({"role":"assistant","content":text});
            if self.chat == 0 {
                guest.show(&d, self.who, &line, web)?;
            }
            if self.who == Who::Guest {
                guest.context.push(line);
            }
        }
        // A state snapshot should see either the draft or its final bubble, never both.
        let mut live = a.live.lock().unwrap();
        if live.turn == self.rev {
            if !self.voice {
                live.text_reply = Some(d.last_message()?);
            }
            live.draft.clear();
            live.busy = false;
        }
        Ok(())
    }
}

// Cloud transcription is never an authorized tool request or a private turn.
pub fn record_guest(a: &App, epoch: u64, user: &str, reply: &str) -> R<()> {
    let _guard = a.dispatch.lock().unwrap();
    if epoch != a.chat_epoch.load(SeqCst) {
        return Ok(());
    }
    let d = a.db();
    let cfg = d.setting()?;
    if cfg["engine"] != "seeduplex" {
        return Ok(());
    }
    let user = user.trim();
    if user.is_empty() {
        return Ok(());
    }
    let (answer, _, _) = clean(reply, true);
    if cfg["save_guest_voice"] == true {
        let chat = d.start(user, Some(Who::Guest))?;
        if !answer.is_empty() {
            d.reply(chat, &answer, Some(Who::Guest), None, &[])?;
        }
    } else {
        let mut guest = a.guest.lock().unwrap();
        guest.show(&d, Who::Guest, &json!({"role":"user","content":user}), None)?;
        if !answer.is_empty() {
            guest.show(
                &d,
                Who::Guest,
                &json!({"role":"assistant","content":answer}),
                None,
            )?;
        }
    }
    Ok(())
}
