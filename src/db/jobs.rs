use super::*;
#[path = "audit.rs"]
mod audit;

// Migrate the existing table in place so job IDs and scheduled times survive upgrades.
pub(super) fn initialize(c: &Connection) -> R<()> {
    let tx = c.unchecked_transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS jobs(
            id INTEGER PRIMARY KEY AUTOINCREMENT,kind TEXT,txt TEXT,due INTEGER,
            period INTEGER,status TEXT,detail TEXT,title TEXT,rev INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    let migrated: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='rev')",
        [],
        |r| r.get(0),
    )?;
    if !migrated {
        tx.execute_batch(
            "ALTER TABLE jobs ADD COLUMN title TEXT;
             ALTER TABLE jobs ADD COLUMN rev INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='chat_id')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch(
            "ALTER TABLE jobs ADD COLUMN chat_id INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE jobs ADD COLUMN origin TEXT NOT NULL DEFAULT 'web';
            ALTER TABLE jobs ADD COLUMN readout INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE jobs ADD COLUMN threshold INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE jobs ADD COLUMN anchor INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE jobs ADD COLUMN latched INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='output_name')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch(
            "ALTER TABLE jobs ADD COLUMN output_name TEXT NOT NULL DEFAULT '';
            ALTER TABLE jobs ADD COLUMN files TEXT NOT NULL DEFAULT '[]';",
        )?;
    }
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='rule')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch(
            "ALTER TABLE jobs ADD COLUMN rule TEXT NOT NULL DEFAULT '{}';
            ALTER TABLE jobs ADD COLUMN device TEXT;
            ALTER TABLE jobs ADD COLUMN pending INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='run_model')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch(
            "ALTER TABLE jobs ADD COLUMN run_model INTEGER NOT NULL DEFAULT 0;
            DROP TRIGGER IF EXISTS job_changed;",
        )?;
    }
    // Internal rowids remain stable for existing event references. Public task
    // handles are independent 128-bit random values, including on older databases.
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='uid')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch("ALTER TABLE jobs ADD COLUMN uid TEXT;")?;
    }
    tx.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS jobs_uid ON jobs(uid);
        UPDATE jobs SET uid=lower(hex(randomblob(16))) WHERE uid IS NULL;
        CREATE TRIGGER IF NOT EXISTS assign_job_uid AFTER INSERT ON jobs WHEN new.uid IS NULL BEGIN
            UPDATE jobs SET uid=lower(hex(randomblob(16))) WHERE id=new.id;
        END;
        CREATE INDEX IF NOT EXISTS jobs_due ON jobs(status,kind,due);
        CREATE TABLE IF NOT EXISTS job_events(
            id INTEGER PRIMARY KEY, job INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            at INTEGER NOT NULL, status TEXT NOT NULL, detail TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS job_log ON job_events(job,id);
        CREATE TRIGGER IF NOT EXISTS job_created AFTER INSERT ON jobs BEGIN
            INSERT INTO job_events(job,at,status,detail) VALUES(new.id,unixepoch(),new.status,'已创建');
        END;
        CREATE TRIGGER IF NOT EXISTS job_changed AFTER UPDATE ON jobs
        WHEN old.rev<>new.rev OR old.detail<>new.detail OR old.status<>new.status BEGIN
            INSERT INTO job_events(job,at,status,detail) VALUES(new.id,unixepoch(),new.status,
              CASE WHEN new.txt<>old.txt OR new.period<>old.period OR new.threshold<>old.threshold OR new.rule<>old.rule OR new.run_model<>old.run_model OR new.device IS NOT old.device THEN '已编辑任务'
                   WHEN new.title IS NOT old.title THEN '已修改名称'
                   WHEN old.status<>new.status AND new.status='已暂停' THEN '暂停后续触发'
                   WHEN old.status IN ('已暂停','待核实') AND new.status='等待中' THEN '恢复调度'
                   WHEN new.status='已到时' THEN new.txt
                   ELSE coalesce(new.detail,'') END);
            DELETE FROM job_events WHERE job=new.id AND id <=
                (SELECT id FROM job_events WHERE job=new.id ORDER BY id DESC LIMIT 1 OFFSET 48);
        END;")?;
    audit::initialize(&tx)?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='reserved')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch("ALTER TABLE jobs ADD COLUMN reserved INTEGER NOT NULL DEFAULT 0;")?;
    }
    inbox::initialize(&tx)?;
    documents::initialize(&tx)?;
    // Only a claim which never crossed the durable start fence is retryable.
    // Old databases lack that proof, so interrupted legacy jobs stay uncertain.
    tx.execute(
        "UPDATE jobs SET status='等待中',reserved=0,rev=rev+1,
        detail='重启前尚未开始，已安全重新排队'
        WHERE status='执行中' AND reserved=1 AND kind IN ('后台任务','定时执行')
        AND NOT EXISTS(SELECT 1 FROM tool_audit WHERE job=jobs.id AND status='待核实')",
        [],
    )?;
    tx.execute(
        "UPDATE jobs SET status='已暂停',rev=rev+1,
        detail='条件已过期，未执行。恢复后等待新触发'
        WHERE status='执行中' AND reserved=1 AND kind='条件触发'
         AND NOT EXISTS(SELECT 1 FROM tool_audit WHERE job=jobs.id AND status='待核实')",
        [],
    )?;
    tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS condition_time(job INTEGER PRIMARY KEY,rev INTEGER,first INTEGER,last INTEGER);
        DELETE FROM condition_time;")?;
    // Never replay queued events or an interrupted operation. Preserve a held
    // threshold until a fresh sample actually resets it.
    tx.execute(
        "UPDATE jobs SET pending=0,rev=rev+1,detail='重启前的触发已过期，等待下一次触发'
         WHERE pending=1 AND status='等待中'",
        [],
    )?;
    {
        let mut q=tx.prepare("SELECT id,coalesce(nullif(title,''),txt) FROM jobs WHERE status IN ('执行中','取消中','应用中')")?;
        for row in q.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))? {
            let (id, body) = row?;
            inbox::record(&tx, id, "待核实", &body)?;
        }
    }
    tx.execute(
        "UPDATE jobs SET status='待核实',reserved=0,rev=rev+1,pending=0,
         detail='服务中断，请核对已执行的操作。本次不会自动重试。'
         WHERE status IN ('执行中','取消中','应用中')",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn validate(text: &str, due: i64, period: i64) -> R<()> {
    if text.trim().is_empty() || text.len() > 4096 {
        return Err("任务内容为空或过长".into());
    }
    if !(0..=253_402_300_799).contains(&due) {
        return Err("任务时间无效".into());
    }
    if period != 0 && !(60..=31_536_000).contains(&period) {
        return Err("重复间隔应为 1 分钟到 365 天，单次提醒请填 0".into());
    }
    Ok(())
}

pub(super) fn changed(rows: usize) -> R<()> {
    if rows != 1 {
        return Err("任务已变化或正在执行，请刷新后重试".into());
    }
    Ok(())
}

impl Store {
    pub fn job(&self, kind: &str, text: &str, due: i64, period: i64) -> R<i64> {
        validate(text, due, period)?;
        self.0.execute(
            "INSERT INTO jobs(kind,txt,due,period,status,detail) VALUES(?,?,?,?,'等待中','')",
            params![kind, text, due, period],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    pub fn edit_job(&self, id: i64, rev: i64, text: &str, schedule: Option<(i64, i64)>) -> R<()> {
        let text = text.trim();
        if let Some((due, period)) = schedule {
            validate(text, due, period)?;
            if due <= now() {
                return Err("请选择未来时间".into());
            }
            changed(self.0.execute(
                "UPDATE jobs SET txt=?,due=?,period=?,detail='',rev=rev+1
                 WHERE id=? AND rev=? AND kind='提醒' AND status IN ('等待中','已暂停')",
                params![text, due, period, id, rev],
            )?)
        } else {
            // A historical label must not replace the instruction the model actually received.
            if text.is_empty() || text.chars().count() > 120 {
                return Err("任务名称请填写 1 到 120 个字".into());
            }
            changed(self.0.execute(
                "UPDATE jobs SET title=?,rev=rev+1
                 WHERE id=? AND rev=? AND status NOT IN ('等待中','已暂停','执行中','取消中','应用中')",
                params![text, id, rev],
            )?)
        }
    }

    pub fn delete_job(&self, id: i64, rev: i64) -> R<()> {
        changed(self.0.execute(
            "DELETE FROM jobs WHERE id=? AND rev=? AND status NOT IN ('执行中','取消中','应用中')
             AND (kind<>'后台任务' OR status<>'等待中')",
            [id, rev],
        )?)
    }

    pub fn cancel_job(&self, id: i64, rev: Option<i64>) -> R<()> {
        // A tool already admitted by begin_tool may have affected the device or
        // files. Keep the job visible until its receipt is durable.
        let tx = self.0.unchecked_transaction()?;
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tool_audit WHERE job=? AND status='执行中')",
            [id],
            |r| r.get(0),
        )?;
        let (status, detail) = if active {
            ("取消中", "停止后续步骤，等待当前操作返回")
        } else {
            ("已取消", "停止后续步骤")
        };
        changed(tx.execute(
            "UPDATE jobs SET status=?1,detail=?2,rev=rev+1,pending=0
             WHERE id=?3 AND status IN ('等待中','执行中','已暂停','待核实') AND (?4 IS NULL OR rev=?4)",
            params![status, detail, id, rev],
        )?)?;
        tx.commit()?;
        Ok(())
    }

    // A progress update cannot claim a job or change the UI cancellation token.
    pub fn progress(&self, id: i64, revision: i64, detail: &str) -> R<bool> {
        Ok(self.0.execute(
            "UPDATE jobs SET detail=? WHERE id=? AND rev=? AND status='执行中' AND reserved=0",
            params![detail, id, revision],
        )? == 1)
    }
    pub fn running(&self, id: i64, revision: i64) -> R<bool> {
        Ok(self.0.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=? AND rev=? AND status='执行中' AND reserved=0)",
            [id,revision],|r|r.get(0))?)
    }
    pub fn fail_run(&self, id: i64, revision: i64, reason: &str) -> R<bool> {
        // A device claim advances the revision once more at admission.
        let tx = self.0.unchecked_transaction()?;
        let matched: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND
            ((rev=?2 AND status='执行中') OR (rev=?2+1 AND status='应用中')))",
            [id, revision],
            |r| r.get(0),
        )?;
        let saved = matched && self.finish_job(id, JobOutcome::Failed, reason, now())?;
        tx.commit()?;
        Ok(saved)
    }

    pub fn due(&self, time: i64) -> R<Vec<String>> {
        let tx = self.0.unchecked_transaction()?;
        let mut result = vec![];
        let mut q = tx.prepare(
            "SELECT id,txt,due,period FROM jobs
             WHERE kind='提醒' AND status='等待中' AND due<=? ORDER BY due,id LIMIT 32",
        )?;
        let rows = q
            .query_map([time], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(q);
        for (id, t, d, p) in rows {
            if p > 0 {
                tx.execute(
                    "UPDATE jobs SET due=?,detail='已触发',rev=rev+1 WHERE id=?",
                    [time + p - (time - d) % p, id],
                )?;
            } else {
                tx.execute("UPDATE jobs SET status='已到时',rev=rev+1 WHERE id=?", [id])?;
            }
            inbox::record(&tx, id, "提醒", &t)?;
            result.push(t);
        }
        tx.commit()?;
        Ok(result)
    }

    pub fn job_events(&self, id: i64) -> R<Vec<V>> {
        let mut q = self.0.prepare(
            "SELECT at,status,detail FROM job_events WHERE job=? ORDER BY id DESC LIMIT 48",
        )?;
        let rows=q.query_map([id],|r|Ok(json!({"at":r.get::<_,i64>(0)?,"status":r.get::<_,String>(1)?,"detail":r.get::<_,String>(2)?})))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn job_key(&self, id: i64) -> R<String> {
        Ok(self
            .0
            .query_row("SELECT uid FROM jobs WHERE id=?", [id], |r| r.get(0))?)
    }
    pub fn resolve_job(&self, key: &str) -> R<Option<i64>> {
        Ok(self
            .0
            .query_row("SELECT id FROM jobs WHERE uid=?", [key], |r| r.get(0))
            .optional()?)
    }
    pub fn job_title(&self, id: i64) -> R<String> {
        Ok(self.0.query_row(
            "SELECT coalesce(title,''),txt FROM jobs WHERE id=?",
            [id],
            |r| Ok(title(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?)),
        )?)
    }

    pub fn jobs(&self) -> R<Vec<V>> {
        let mut rows=self.list(
            "SELECT json_object('id',uid,'kind',kind,'text',txt,'title',coalesce(title,'' ),
                                'due',due,'period',period,'status',status,'detail',substr(detail,1,800),'rev',rev,
                                'run_model',run_model,'rule',json(rule),'device',json(device),'output_name',output_name,'files',json(files),'threshold',threshold,'readout',readout,'origin',origin,'chat',chat_id,'recoverable',EXISTS(SELECT 1 FROM document_drafts WHERE job=jobs.id) AND status IN ('失败','待核实'))
             FROM jobs WHERE status IN ('等待中','执行中','取消中','已暂停','待核实','应用中') OR id IN (SELECT job FROM document_drafts) OR id IN (SELECT id FROM jobs ORDER BY id DESC LIMIT 100) ORDER BY id DESC",
        )?;
        for row in &mut rows {
            row["title"] = json!(title(field(row, "title"), field(row, "text")));
        }
        Ok(rows)
    }
}

// Offline fallback for legacy tasks, manual forms and missing model titles.
fn title(explicit: &str, text: &str) -> String {
    if !explicit.trim().is_empty() {
        return explicit.trim().to_owned();
    }
    let mut subject = text.trim();
    for prefix in ["请", "麻烦", "你", "在后台", "帮我", "在后台", "提醒我"] {
        if let Some(rest) = subject
            .strip_prefix(prefix)
            .filter(|s| !s.trim().is_empty())
        {
            subject = rest.trim_start();
        }
    }
    let summary = subject
        .split(['。', '！', '？', '；', '\n'])
        .find(|s| !s.trim().is_empty())
        .unwrap_or(subject);
    summary.trim().chars().take(24).collect()
}

#[test]
fn concise_titles() {
    assert_eq!(
        title("", "请帮我在后台整理科技新闻。写成文档"),
        "整理科技新闻"
    );
    assert_eq!(title("每日新闻", "整理资料"), "每日新闻");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_jobs_upgrade_in_place_once() -> R<()> {
        let s = Store(Connection::open_in_memory()?);
        s.0.execute_batch(
            "CREATE TABLE jobs(id INTEGER PRIMARY KEY AUTOINCREMENT,kind TEXT,txt TEXT,
                               due INTEGER,period INTEGER,status TEXT,detail TEXT);
             INSERT INTO jobs VALUES(1,'提醒','喝水',500,60,'等待中',''),
                                    (2,'后台任务','整理','0',0,'执行中','准备中');",
        )?;
        initialize(&s.0)?;
        let previous = s.job_key(1)?;
        initialize(&s.0)?;
        assert_eq!(s.job_key(1)?, previous);
        assert_eq!(s.resolve_job(&previous)?, Some(1));
        assert_eq!(s.resolve_job("1")?, None);
        assert_ne!(previous, s.job_key(2)?);
        let jobs = s.jobs()?;
        assert_eq!(jobs[0]["status"], "待核实");
        assert_eq!(s.inbox()?[0]["kind"], "待核实");
        assert_eq!(jobs[0]["rev"], 1);
        assert_eq!(jobs[1]["title"], "喝水");
        assert_eq!(jobs[1]["rev"], 0);
        assert_eq!(s.due(500)?, ["喝水"]);
        assert_eq!(s.jobs()?[1]["due"], 560);
        Ok(())
    }

    #[test]
    fn identical_titles_have_distinct_persistent_keys() -> R<()> {
        let s = Store::open(":memory:".as_ref())?;
        let a = s.job("提醒", "喝水", now() + 3600, 0)?;
        let b = s.job("提醒", "喝水", now() + 3600, 0)?;
        let key = s.job_key(a)?;
        assert_eq!(key.len(), 32);
        assert_ne!(key, s.job_key(b)?);
        s.edit_job(a, 0, "喝水时间", Some((now() + 7200, 0)))?;
        assert_eq!(s.job_key(a)?, key);
        assert_eq!(s.jobs()?[1]["id"], key);
        Ok(())
    }
    #[test]
    fn reminder_edits_replace_the_schedule_and_reject_stale_requests() -> R<()> {
        let s = Store::open(":memory:".as_ref())?;
        let start = now() + 3600;
        let id = s.job("提醒", "原提醒", start, 0)?;
        for schedule in [None, Some((0, 60)), Some((start, 59))] {
            assert!(s.edit_job(id, 0, "修改", schedule).is_err());
        }
        assert!(s.edit_job(id, 0, " ", Some((start, 0))).is_err());
        s.edit_job(id, 0, "新提醒", Some((start + 900, 60)))?;
        assert!(s.edit_job(id, 0, "旧修改", Some((start, 0))).is_err());
        assert!(s.cancel_job(id, Some(0)).is_err());
        assert!(s.delete_job(id, 0).is_err());
        assert!(s.due(start)?.is_empty());
        assert_eq!(s.due(start + 900)?, ["新提醒"]);
        assert_eq!(s.jobs()?[0]["due"], start + 960);
        assert!(s.delete_job(id, 1).is_err());
        s.delete_job(id, 2)?;
        assert!(s.due(start + 960)?.is_empty());
        assert!(s.jobs()?.is_empty());
        Ok(())
    }

    #[test]
    fn cancellation_and_deletion_win_against_late_worker_updates() -> R<()> {
        let s = Store::open(":memory:".as_ref())?;
        let id = s.job("后台任务", "原指令", 0, 0)?;
        let work = s.claim(now())?.unwrap();
        assert_eq!(work.id, id);
        s.start_work(&work)?;
        assert!(s.progress(id, work.revision, "准备中")?);
        assert!(s.progress(id, work.revision, "步骤一")?);
        assert!(s.edit_job(id, 1, "名称", None).is_err());
        assert!(s.delete_job(id, 1).is_err());
        s.cancel_job(id, Some(1))?;
        assert!(!s.progress(id, work.revision, "迟到的结果")?);
        assert!(s
            .edit_job(id, 2, "意外重启", Some((now() + 3600, 0)))
            .is_err());
        assert!(s.edit_job(id, 2, &"字".repeat(121), None).is_err());
        s.edit_job(id, 2, "名称", None)?;
        let job = &s.jobs()?[0];
        assert_eq!(job["text"], "原指令");
        assert_eq!(job["title"], "名称");
        assert_eq!(job["status"], "已取消");
        assert_eq!(job["detail"], "停止后续步骤");
        s.delete_job(id, 3)?;
        assert!(!s.progress(id, work.revision, "迟到的结果")?);
        assert!(s.jobs()?.is_empty());
        Ok(())
    }
}
