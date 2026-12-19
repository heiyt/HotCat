use super::*;

impl Turn {
    pub(super) fn commit(
        &self,
        reply: &Reply,
        expression: (&str, u8),
        web: Option<&sources::Sources>,
        mut files: Vec<V>,
        notices: &[db::AttachmentNotice],
        output_name: &str,
    ) -> R<()> {
        let text = reply.text.as_str();
        let outcome = reply.outcome;
        let a = &self.app;
        let _guard = a.dispatch.lock().unwrap();
        let d = a.db();
        if self.job > 0 {
            if !d.running(self.job, self.job_revision)? {
                return Err("任务已取消或已进入下一周期".into());
            }
            if !output_name.is_empty() {
                if !tools::can_create(&d.setting()?, self.who) {
                    return Err("文件权限已关闭，未写入工作区".into());
                }
                d.stage_document(self.job, output_name, text)?;
            }
            // Cancellation, rescheduling and saving the result share a transaction.
            let tx = d.0.unchecked_transaction()?;
            if !d.finish_job(self.job, outcome, text, db::now())? {
                return Err("任务已取消".into());
            }
            // While cancellation and settings changes are excluded, verify the final
            // name on disk before committing either a successful job or chat receipt.
            let _files = (!output_name.is_empty()).then(|| a.file_lock.lock().unwrap());
            let mut batch = workspace::NewFiles::default();
            if !output_name.is_empty() {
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
            a.sessions.guest_reply(&d, self.chat, text, web)?;
        }
        // Keep the database guard until the snapshot has switched from draft to final.
        let message = if self.voice {
            None
        } else {
            Some(d.last_message()?)
        };
        if self.who.personal()
            && outcome == db::JobOutcome::Complete
            && expression.1 > 0
            && d.setting().is_ok_and(|cfg| cfg["tone_continuity"] == true)
        {
            a.emit(Event::Expression(self.rev, expression.0, expression.1));
        }
        a.sessions.committed(self.rev, message);
        Ok(())
    }
}

// Cloud transcription is never an authorized tool request or a private turn.
pub fn record_guest(a: &App, epoch: u64, user: &str, reply: &str) -> R<()> {
    let _guard = a.dispatch.lock().unwrap();
    if epoch != a.sessions.epoch() {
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
        a.sessions.temporary_pair(&d, user, &answer)?;
    }
    Ok(())
}
