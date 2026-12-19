//! Save the final model output before publishing a background document.
//! A restart never replays tools or automatically recreates a missing file.
use super::*;
use std::path::Path;

pub(super) fn initialize(c: &Connection) -> R<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS document_drafts(
            job INTEGER PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
            body TEXT NOT NULL CHECK(length(CAST(body AS BLOB)) BETWEEN 1 AND 64000));
         CREATE TRIGGER IF NOT EXISTS discard_document AFTER UPDATE OF status ON jobs
         WHEN new.status IN ('完成','已取消') BEGIN
            DELETE FROM document_drafts WHERE job=new.id;
         END;",
    )?;
    Ok(())
}

impl Store {
    pub fn stage_document(&self, id: i64, name: &str, body: &str) -> R<()> {
        if body.trim().is_empty() || body.len() > 64000 {
            return Err("文件正文为空或超过 64 KB，未保存".into());
        }
        jobs::changed(self.0.execute(
            "INSERT INTO document_drafts(job,body)
             SELECT id,?3 FROM jobs WHERE id=?1 AND kind='后台任务' AND status='执行中'
               AND output_name=?2 AND output_name<>'' AND device IS NULL AND reserved=0
               AND NOT EXISTS(SELECT 1 FROM tool_audit WHERE job=?1 AND status IN ('执行中','待核实'))",
            params![id,name,body])?)
    }

    // Caller holds the DB guard, then the file lock, like Turn::commit.
    pub fn recover_document(&self, id: i64, rev: i64, root: &Path) -> R<()> {
        let tx = self.0.unchecked_transaction()?;
        let (name,body,chat,origin):(String,String,i64,String)=tx.query_row(
            "SELECT output_name,body,chat_id,origin FROM jobs JOIN document_drafts ON job=jobs.id
             WHERE id=?1 AND rev=?2 AND kind='后台任务' AND status IN ('失败','待核实')
               AND output_name<>'' AND device IS NULL AND files='[]'
               AND NOT EXISTS(SELECT 1 FROM tool_audit WHERE job=?1 AND status IN ('执行中','待核实'))",
            params![id,rev],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?
            .ok_or("没有可恢复的文档或任务已变化，请刷新核对")?;
        let who = match origin.as_str() {
            "voice" => Who::Owner,
            "web" | "chat" | "text" => Who::Admin,
            _ => return Err("无法确认原任务权限".into()),
        };
        let cfg = self.setting()?;
        if !tools::can_create(&cfg, who) {
            return Err("原任务的工作区写入权限已关闭".into());
        }
        let mut batch = workspace::NewFiles::default();
        let receipt = if workspace::path(root, &name)?.try_exists()? {
            if !tools::permissions::workspace_input(&cfg, who) {
                return Err("缺少核对原文件的读取权限".into());
            }
            if workspace::read(root, &name)? != body {
                return Err("同名文件内容不同，未覆盖。请先核对工作区。".into());
            }
            workspace::receipt(&name, &body)
        } else {
            batch.create(root, &name, &body)?
        };
        let files = [receipt];
        jobs::changed(tx.execute(
            "UPDATE jobs SET status='执行中',detail='手动恢复已生成文档',files=? WHERE id=?",
            params![serde_json::to_string(&files)?, id],
        )?)?;
        if !self.finish_job(id, JobOutcome::Complete, &body, now())? {
            return Err("未能恢复文档记录".into());
        }
        if chat > 0
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM chats WHERE id=?)",
                [chat],
                |r| r.get::<_, bool>(0),
            )?
        {
            self.write_reply(chat, &body, None, None, &files)?;
        }
        tx.commit()?;
        batch.commit();
        Ok(())
    }
}

#[test]
fn restart_reconciles_only_verified_document_without_replay() -> R<()> {
    use std::os::unix::fs::MetadataExt;
    let root = workspace::test_root("document-restore");
    let path = root.join("test.md");
    let d = Store::open(":memory:".as_ref())?;
    d.patch(&json!({"files":true,"voice_create":true,"chat_key":"test"}))?;
    let chat = d.start("文档", None)?;
    let id = d.create_plan(
        &Plan {
            kind: "后台任务".into(),
            text: "整理".into(),
            output_name: "test.md".into(),
            ..Default::default()
        },
        chat,
        "voice",
    )?;
    let work = d.claim(now())?.unwrap();
    assert_eq!(work.id, id);
    d.start_work(&work)?;
    d.stage_document(id, "test.md", "内容")?;
    jobs::initialize(&d.0)?;
    let job = d.jobs()?.remove(0);
    let rev = job["rev"].as_i64().unwrap();
    assert_eq!(job["status"], "待核实");
    assert_eq!(job["recoverable"], 1);
    assert!(d.claim(now())?.is_none());
    d.patch(&json!({"voice_create":false}))?;
    assert!(d.recover_document(id, rev, &root).is_err());
    assert!(!path.exists());
    d.patch(&json!({"voice_create":true,"voice_read":false}))?;
    fs::write(&path, "内容")?;
    assert!(d.recover_document(id, rev, &root).is_err());
    d.patch(&json!({"voice_read":true}))?;
    fs::write(&path, "其他内容")?;
    assert!(d.recover_document(id, rev, &root).is_err());
    assert_eq!(fs::read_to_string(&path)?, "其他内容");
    fs::write(&path, "内容")?;
    let inode = path.metadata()?.ino();
    d.recover_document(id, rev, &root)?;
    assert_eq!(path.metadata()?.ino(), inode);
    assert!(d.recover_document(id, rev, &root).is_err());
    assert_eq!(d.timeline(chat, 10)?.len(), 2);
    assert_eq!(d.jobs()?[0]["status"], "完成");
    assert_eq!(
        d.0.query_row("SELECT count(*) FROM document_drafts", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
