//! Goals are user-managed intentions. A linked job supplies evidence, never
//! permission to run more work or to mark a goal complete.
use super::*;

pub(super) fn initialize(c: &Connection) -> R<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS goals(
          id INTEGER PRIMARY KEY AUTOINCREMENT, rev INTEGER NOT NULL DEFAULT 0,
          title TEXT NOT NULL, next TEXT NOT NULL, due INTEGER NOT NULL,
          state TEXT NOT NULL DEFAULT '进行中', suggestion TEXT NOT NULL DEFAULT '',
          job INTEGER REFERENCES jobs(id) ON DELETE SET NULL
         );
         CREATE TABLE IF NOT EXISTS followup_clock(
          id INTEGER PRIMARY KEY CHECK(id=1), last INTEGER NOT NULL
         );",
    )?;
    Ok(())
}

impl Store {
    pub fn goals(&self) -> R<Vec<V>> {
        self.list(
            "SELECT json_object('id',g.id,'rev',g.rev,'title',g.title,'next',g.next,
            'due',g.due,'state',g.state,'suggestion',g.suggestion,'status',j.status,
            'job',coalesce(nullif(j.title,''),substr(j.txt,1,80)))
            FROM goals g LEFT JOIN jobs j ON g.job=j.id
            ORDER BY g.state='待跟进' DESC,g.state='已完成',g.due,g.id",
        )
    }
    pub fn add_goal(&self, title: &str, next: &str, delay: i64, job: &str) -> R<()> {
        for text in [title, next] {
            if text.chars().count() > 120 || memory::validate(text).is_err() {
                return Err("请填写目标和下一步，每项不超过 120 字，不能含密钥".into());
            }
        }
        if !(1..=31_536_000).contains(&delay) {
            return Err("跟进时间须在一年内".into());
        }
        let linked = if job.is_empty() {
            None
        } else {
            Some(
                self.0
                    .query_row(
                        "SELECT id FROM jobs WHERE uid=? AND kind='后台任务'",
                        [job],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                    .ok_or("请选择现有后台任务")?,
            )
        };
        let count = self.0.execute(
            "INSERT INTO goals(title,next,due,job)
             SELECT ?1,?2,?3,?4 WHERE (SELECT count(*) FROM goals)<50",
            params![title, next, now() + delay, linked],
        )?;
        if count != 1 {
            return Err("最多保留 50 个目标，请先清理已完成的目标".into());
        }
        Ok(())
    }
    pub fn goal_action(&self, id: i64, rev: i64, action: &str) -> R<()> {
        let count = match action {
            "done" => self.0.execute(
                "UPDATE goals SET state='已完成',rev=rev+1,suggestion=''
                 WHERE id=? AND rev=? AND state!='已完成'",
                [id, rev],
            )?,
            "day" | "week" => {
                let delay = if action == "day" { 86400 } else { 604800 };
                self.0.execute(
                    "UPDATE goals SET state='进行中',due=?,rev=rev+1,suggestion=''
                     WHERE id=? AND rev=? AND state!='已完成'",
                    [now() + delay, id, rev],
                )?
            }
            "delete" => self
                .0
                .execute("DELETE FROM goals WHERE id=? AND rev=?", [id, rev])?,
            _ => return Err("无效的目标操作".into()),
        };
        if count != 1 {
            return Err("目标已变化，请刷新后再操作".into());
        }
        Ok(())
    }

    // Persist a single decision and its global cooldown in one transaction.
    // If speech fails, the actionable suggestion remains on the task page.
    pub fn follow_up(&self, at: i64) -> R<bool> {
        let tx = self.0.unchecked_transaction()?;
        let item = tx
            .query_row(
                "SELECT g.id,coalesce(j.status,'') FROM goals g
            LEFT JOIN jobs j ON g.job=j.id WHERE g.state='进行中' AND g.due<=?1
            AND NOT EXISTS (SELECT 1 FROM followup_clock WHERE last>?1-900 AND last<=?1)
            AND (j.id IS NULL OR j.status IN ('完成','失败','待核实','部分完成','已取消'))
            ORDER BY j.status IN ('待核实','部分完成','失败') DESC,g.due,g.id LIMIT 1",
                [at],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((id, status)) = item else {
            return Ok(false);
        };
        let suggestion = match status.as_str() {
            "待核实" => "先核对任务回执和已有产物，避免重复操作。",
            "部分完成" => "对照任务结果，列出还缺的内容。",
            "失败" => "查看任务失败原因，再决定是否重试。",
            "已取消" => "关联任务已取消，确认是否仍需推进。",
            "完成" => "检查关联任务的结果，再推进下一步。",
            _ => "到了约定的跟进时间，可以推进下一步了。",
        };
        tx.execute(
            "UPDATE goals SET state='待跟进',suggestion=?,rev=rev+1 WHERE id=?",
            params![suggestion, id],
        )?;
        tx.execute("INSERT OR REPLACE INTO followup_clock VALUES(1,?)", [at])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn goal_context(&self, question: &str) -> R<Vec<V>> {
        let list = ["我的目标", "长期目标", "哪些目标", "待办", "待跟进"]
            .iter()
            .any(|k| question.contains(k));
        let terms = context::keywords(question);
        let mut choices = Vec::new();
        for item in self.goals()? {
            if item["state"] == "已完成" {
                continue;
            }
            let keys = context::keywords(field(&item, "title"));
            let matches = keys.intersection(&terms).count();
            if list || matches > 0 {
                let context = json!({
                    "目标":item["title"], "下一步":item["next"], "进展":item["state"],
                    "建议":item["suggestion"], "关联任务状态":item["status"]
                });
                choices.push((matches, context));
            }
        }
        choices.sort_by_key(|(matches, _)| std::cmp::Reverse(*matches));
        Ok(choices.into_iter().take(3).map(|(_, v)| v).collect())
    }
}

#[test]
fn followup_defers_unfinished_work_and_prioritizes_uncertainty() -> R<()> {
    let d = Store::open(std::path::Path::new(":memory:"))?;
    d.0.execute(
        "INSERT INTO jobs(kind,status,uid) VALUES('后台任务','执行中','example')",
        [],
    )?;
    d.add_goal("芯片打样", "检查焊点", 1, "example")?;
    let at = now() + 10;
    assert!(!d.follow_up(at)?);
    d.add_goal("生日计划", "预订蛋糕", 1, "")?;
    d.0.execute("UPDATE jobs SET status='待核实'", [])?;
    assert!(d.follow_up(at)?);
    let rows = d.goal_context("芯片")?;
    assert_eq!(rows.len(), 1);
    assert!(field(&rows[0], "建议").contains("核对"));
    assert!(!d.follow_up(at + 899)?);
    assert!(d.follow_up(at + 900)?);
    assert!(!d.follow_up(at + 1800)?);
    d.goal_action(1, 1, "done")?;
    assert!(d.goal_context("芯片")?.is_empty());
    assert!(d.goal_action(1, 1, "delete").is_err());
    Ok(())
}
