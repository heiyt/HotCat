//! Minimal durable receipts. Never persist arguments, results, URLs or error text.
use super::*;

pub(super) fn initialize(db: &Connection) -> R<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS tool_audit(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            chat INTEGER NOT NULL, job INTEGER REFERENCES jobs(id) ON DELETE CASCADE,
            actor TEXT NOT NULL, tool TEXT NOT NULL,
            started INTEGER NOT NULL, ended INTEGER, status TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS tool_job ON tool_audit(job,status);
         CREATE UNIQUE INDEX IF NOT EXISTS tool_active ON tool_audit(job) WHERE status='执行中';
         UPDATE tool_audit SET status='待核实' WHERE status='执行中';",
    )?;
    // Old receipts have no reliable message anchor. Deleting a chat must also
    // clear the anchor before SQLite can reuse a message rowid in another chat.
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tool_audit') WHERE name='user_msg')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch(
            "ALTER TABLE tool_audit ADD COLUMN user_msg INTEGER REFERENCES msg(id) ON DELETE SET NULL;
             ALTER TABLE tool_audit ADD COLUMN reason TEXT;
             CREATE INDEX tool_msg ON tool_audit(user_msg) WHERE user_msg IS NOT NULL;",
        )?;
    }
    Ok(())
}

impl Store {
    pub fn begin_tool(&self, chat: i64, job: i64, who: Who, tool: &str) -> R<i64> {
        self.begin_turn_tool(chat, job, who, tool, None)
    }

    // Call only with a catalog-validated tool name, before doing any I/O. Admission
    // and the job status check share one statement so cancellation cannot slip in.
    pub fn begin_turn_tool(
        &self,
        chat: i64,
        job: i64,
        who: Who,
        tool: &str,
        user_msg: Option<i64>,
    ) -> R<i64> {
        if tool.is_empty()
            || tool.len() > 48
            || !tool.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        {
            return Err("无效的工具名称".into());
        }
        if job > 0 {
            self.0.execute(
                "UPDATE jobs SET reserved=0 WHERE id=? AND reserved=1 AND status='执行中'",
                [job],
            )?;
        }
        let n = self.0.execute(
            "INSERT INTO tool_audit(chat,job,actor,tool,started,status,user_msg)
             SELECT ?1,nullif(?2,0),?3,?4,unixepoch(),'执行中',?5
             WHERE (?2=0 OR EXISTS(SELECT 1 FROM jobs WHERE id=?2 AND status IN ('执行中','应用中')))
               AND (?5 IS NULL OR (?2=0 AND EXISTS(
                   SELECT 1 FROM msg WHERE id=?5 AND chat=?1 AND role='user')))",
            params![chat, job, who.label(), tool, user_msg],
        )?;
        if n != 1 {
            if user_msg.is_some() {
                return Err("原对话已失效，未执行工具".into());
            }
            return Err("任务已停止，未执行工具".into());
        }
        Ok(self.0.last_insert_rowid())
    }

    pub fn finish_device(&self, work: &Work, receipt: i64, result: &str) -> R<()> {
        // The success receipt, job state, notification and reply must agree
        // after a restart. Never leave a successful receipt on a running job.
        let tx = self.0.unchecked_transaction()?;
        let matched: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs j JOIN tool_audit a ON j.id=a.job
            WHERE j.id=?1 AND j.rev=?2+1 AND j.status='应用中' AND a.id=?3 AND a.status='执行中')",
            [work.id, work.revision, receipt],
            |r| r.get(0),
        )?;
        if !matched {
            return Err("设备动作记录已变化，请核对结果".into());
        }
        Self::close_receipt(&tx, receipt, "完成", None)?;
        if !self.finish_job(work.id, JobOutcome::Complete, result, now())? {
            return Err("设备动作已经执行，请核对结果".into());
        }
        if work.chat > 0
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM chats WHERE id=?)",
                [work.chat],
                |r| r.get::<_, bool>(0),
            )?
        {
            let title = self.job_title(work.id)?;
            self.write_reply(
                work.chat,
                &format!("《{title}》 · {result}"),
                None,
                None,
                &[],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn finish_tool(&self, id: i64, success: bool) -> R<()> {
        self.finish_turn_tool(
            id,
            if success {
                ToolState::Complete
            } else {
                ToolState::Failed
            },
            None,
        )
    }

    // Only fixed, application-defined failure categories may enter the audit log.
    pub fn finish_turn_tool(
        &self,
        id: i64,
        status: ToolState,
        reason: Option<&'static str>,
    ) -> R<()> {
        let tx = self.0.unchecked_transaction()?;
        let state = status.label();
        Self::close_receipt(&tx, id, state, reason)?;
        tx.commit()?;
        Ok(())
    }

    // A skipped action must never be visible as running, even during a restart.
    pub fn skip_turn_tool(
        &self,
        chat: i64,
        job: i64,
        who: Who,
        tool: &str,
        user_msg: Option<i64>,
        reason: &'static str,
    ) -> R<()> {
        let tx = self.0.unchecked_transaction()?;
        let id = self.begin_turn_tool(chat, job, who, tool, user_msg)?;
        Self::close_receipt(&tx, id, ToolState::Skipped.label(), Some(reason))?;
        tx.commit()?;
        Ok(())
    }

    fn close_receipt(tx: &Connection, id: i64, state: &str, reason: Option<&'static str>) -> R<()> {
        let job: Option<i64> = tx.query_row(
            "UPDATE tool_audit SET status=?1,ended=unixepoch(),reason=CASE WHEN ?1<>'完成' THEN ?3 END
             WHERE id=?2 AND status='执行中'
             RETURNING job",
            params![state, id, reason],
            |r| r.get(0),
        )?;
        if let Some(job) = job {
            tx.execute(
                "INSERT INTO job_events(job,at,status,detail)
                 SELECT job,ended,'工具'||status,tool FROM tool_audit WHERE id=?",
                [id],
            )?;
            tx.execute(
                "UPDATE jobs SET status='已取消',rev=rev+1,detail='已停止后续步骤，请核对已执行的操作'
                 WHERE id=? AND status='取消中'",
                [job],
            )?;
        }
        // Never prune a pending receipt; a slow tool must still be able to finish.
        tx.execute(
            "DELETE FROM tool_audit WHERE id<=(SELECT max(id)-1024 FROM tool_audit)
             AND status<>'执行中'",
            [],
        )?;
        Ok(())
    }

    pub fn recent_tools(&self, limit: usize) -> R<Vec<V>> {
        let mut q = self.0.prepare(
            "SELECT started,ended,actor,tool,status,job IS NOT NULL,user_msg,reason
             FROM tool_audit ORDER BY id DESC LIMIT ?",
        )?;
        let rows = q.query_map([limit.min(100) as i64], |r| {
            let mut event = json!({
                "at": r.get::<_, i64>(0)?, "end": r.get::<_, Option<i64>>(1)?,
                "who": Who::display_label(&r.get::<_, String>(2)?), "tool": r.get::<_, String>(3)?,
                "status": r.get::<_, String>(4)?, "background": r.get::<_, bool>(5)?,
            });
            if let Some(msg) = r.get::<_, Option<i64>>(6)? {
                event["userMsg"] = json!(msg);
            }
            if let Some(reason) = r.get::<_, Option<String>>(7)? {
                event["reason"] = json!(reason);
            }
            Ok(event)
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_receipts_upgrade_without_guessing_a_turn() -> R<()> {
        let d = Store(Connection::open_in_memory()?);
        d.0.execute_batch(
            "CREATE TABLE tool_audit(id INTEGER PRIMARY KEY, chat INTEGER, job INTEGER,
                actor TEXT, tool TEXT, started INTEGER, ended INTEGER, status TEXT);
             INSERT INTO tool_audit VALUES(1,42,NULL,'主人','search',1,NULL,'执行中');",
        )?;
        initialize(&d.0)?;
        initialize(&d.0)?;
        let rows = d.recent_tools(10)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["status"], "待核实");
        assert!(rows[0].get("userMsg").is_none());
        assert!(rows[0].get("reason").is_none());
        Ok(())
    }

    #[test]
    fn turn_receipts_bind_only_to_their_user_message() -> R<()> {
        let d = Store::open(":memory:".as_ref())?;
        let (chat, first) = d.start_turn("私人内容", Some(Who::Owner))?;
        let begin = |msg| d.begin_turn_tool(chat, 0, Who::Owner, "search", Some(msg));
        let done = begin(first)?;
        let failed = begin(first)?;
        d.reply(chat, "回复", None, None, &[])?;
        assert!(begin(d.last_message()?).is_err());
        let (_, second) = d.start_turn("另一轮", None)?;
        let pending = begin(second)?;
        d.finish_turn_tool(done, ToolState::Complete, Some("忽略"))?;
        d.finish_turn_tool(failed, ToolState::Failed, Some("请求超时"))?;
        let rows = d.recent_tools(10)?;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["userMsg"], second);
        assert_eq!(rows[1]["userMsg"], first);
        assert_eq!(rows[2]["userMsg"], first);
        assert_eq!(rows[1]["reason"], "请求超时");
        assert!(rows[2].get("reason").is_none());
        assert!(!json!(rows).to_string().contains("私人内容"));

        d.select(0)?;
        d.0.execute("DELETE FROM chats WHERE id=?", [chat])?;
        let (_, reused) = d.start_turn("新聊天", None)?;
        assert_eq!(reused, first);
        assert!(begin(reused).is_err());
        d.finish_tool(pending, true)?;
        let rows = d.recent_tools(10)?;
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.get("userMsg").is_none()));
        Ok(())
    }

    #[test]
    fn receipts_are_minimal_and_interruption_is_not_success() -> R<()> {
        let d = Store::open(":memory:".as_ref())?;
        assert!(d.begin_tool(0, 0, Who::Owner, "volume -1").is_err());
        let done = d.begin_tool(123, 0, Who::Owner, "volume")?;
        d.finish_tool(done, true)?;
        assert!(d.finish_tool(done, false).is_err());
        let failed = d.begin_tool(123, 0, Who::Admin, "search")?;
        d.finish_tool(failed, false)?;
        let interrupted = d.begin_tool(123, 0, Who::Admin, "host_command")?;
        assert_eq!(d.recent_tools(1)?[0]["status"], "执行中");
        super::super::initialize(&d.0)?;
        let rows = d.recent_tools(3)?;
        assert_eq!(rows[0]["status"], "待核实");
        assert!(rows[0]["end"].is_null());
        assert!(d.finish_tool(interrupted, true).is_err());
        assert_eq!(rows[1]["status"], "失败");
        assert_eq!(rows[2]["status"], "完成");
        assert_eq!(rows[2]["who"], "主人");
        assert_eq!(rows[2]["background"], false);
        assert_eq!(rows[2].as_object().unwrap().len(), 6);
        Ok(())
    }

    #[test]
    fn cancellation_waits_for_the_current_tool_and_bars_the_next() -> R<()> {
        let d = Store::open(":memory:".as_ref())?;
        let job = d.job("后台任务", "测试", 0, 0)?;
        assert!(d.begin_tool(0, job, Who::Admin, "search").is_err());
        assert_eq!(d.claim(now())?.unwrap().id, job);
        let tool = d.begin_tool(0, job, Who::Admin, "search")?;
        d.cancel_job(job, Some(1))?;
        assert_eq!(d.jobs()?[0]["status"], "取消中");
        assert!(d.delete_job(job, 2).is_err());
        assert!(!d.finish_job(job, JobOutcome::Complete, "迟到", now())?);
        assert!(!d.progress(job, 1, "不可撤销取消")?);
        d.finish_tool(tool, true)?;
        assert_eq!(d.jobs()?[0]["status"], "已取消");
        assert_eq!(d.job_events(job)?[1]["status"], "工具完成");
        assert!(d.begin_tool(0, job, Who::Admin, "save_file").is_err());
        assert_eq!(d.recent_tools(1)?[0]["background"], true);
        d.delete_job(job, 3)?;
        assert!(d.recent_tools(1)?.is_empty());
        Ok(())
    }
}
