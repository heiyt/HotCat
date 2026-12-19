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
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('goals') WHERE name='steps')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        let tx = c.unchecked_transaction()?;
        tx.execute_batch("ALTER TABLE goals ADD COLUMN steps TEXT NOT NULL DEFAULT '[]';
            ALTER TABLE goals ADD COLUMN progress INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE goals ADD COLUMN cadence INTEGER NOT NULL DEFAULT 86400;
            ALTER TABLE goals ADD COLUMN deferred INTEGER NOT NULL DEFAULT 0;
            UPDATE goals SET steps=json_array(next),progress=CASE WHEN state='已完成' THEN 1 ELSE 0 END;")?;
        tx.commit()?;
    }
    Ok(())
}

impl Store {
    pub fn goals(&self) -> R<Vec<V>> {
        self.list(
            "SELECT json_object('id',g.id,'rev',g.rev,'title',g.title,'next',g.next,
            'steps',json(g.steps),'progress',g.progress,'deferred',g.deferred,
            'due',g.due,'state',g.state,'suggestion',g.suggestion,'status',j.status,
            'job',coalesce(nullif(j.title,''),substr(j.txt,1,80)))
            FROM goals g LEFT JOIN jobs j ON g.job=j.id
            ORDER BY g.state='待跟进' DESC,g.state='已完成',g.due,g.id",
        )
    }
    pub fn add_goal(&self, title: &str, next: &str, delay: i64, job: &str) -> R<()> {
        let steps: Vec<_> = next
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !(1..=8).contains(&steps.len()) {
            return Err("请填写 1 到 8 个步骤，每行一步".into());
        }
        for text in std::iter::once(title).chain(steps.iter().copied()) {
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
            "INSERT INTO goals(title,next,due,job,steps,cadence)
             SELECT ?1,?2,?3,?4,?5,?6 WHERE (SELECT count(*) FROM goals)<50",
            params![
                title,
                steps[0],
                now() + delay,
                linked,
                serde_json::to_string(&steps)?,
                delay
            ],
        )?;
        if count != 1 {
            return Err("最多保留 50 个目标，请先清理已完成的目标".into());
        }
        Ok(())
    }
    pub fn goal_action(&self, id: i64, rev: i64, action: &str) -> R<()> {
        let count = match action {
            "advance" => self.0.execute(
                "UPDATE goals SET progress=progress+1,
                    next=json_extract(steps,'$['||(progress+1)||']'), state='进行中',
                    rev=rev+1, due=?1+cadence,suggestion='',deferred=0,job=NULL
                 WHERE id=?2 AND rev=?3 AND state!='已完成' AND progress+1<json_array_length(steps)",
                [now(),id,rev],
            )?,
            "done" => self.0.execute(
                "UPDATE goals SET state='已完成',rev=rev+1,suggestion='',progress=json_array_length(steps)
                 WHERE id=? AND rev=? AND state!='已完成' AND progress+1=json_array_length(steps)",
                [id, rev],
            )?,
            "day" | "week" => {
                let delay = if action == "day" { 86400 } else { 604800 };
                self.0.execute(
                    "UPDATE goals SET state='进行中',due=?,rev=rev+1,suggestion='',deferred=deferred+1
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
                "SELECT g.id,coalesce(j.status,''),g.deferred FROM goals g
            LEFT JOIN jobs j ON g.job=j.id WHERE g.state='进行中' AND g.due<=?1
            AND NOT EXISTS (SELECT 1 FROM followup_clock WHERE last>?1-900 AND last<=?1)
            AND (j.id IS NULL OR j.status IN ('完成','失败','待核实','部分完成','已取消'))
            ORDER BY j.status IN ('待核实','部分完成','失败') DESC,g.due,g.id LIMIT 1",
                [at],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, status, deferred)) = item else {
            return Ok(false);
        };
        let suggestion = match status.as_str() {
            "待核实" => "先核对任务回执和已有产物，避免重复操作。",
            "部分完成" => "对照任务结果，列出还缺的内容。",
            "失败" => "查看任务失败原因，再决定是否重试。",
            "已取消" => "关联任务已取消，确认是否仍需推进。",
            _ if deferred >= 2 => {
                "已经推迟过两次，先确认卡点，试着把当前步骤拆成一件十分钟内能做完的小事。"
            }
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
            let keys = context::keywords(&format!(
                "{} {}",
                field(&item, "title"),
                field(&item, "next")
            ));
            let matches = keys.intersection(&terms).count();
            if list || matches > 0 {
                let context = json!({
                    "目标":item["title"], "下一步":item["next"], "进展":item["state"],
                    "已确认步骤":item["progress"],"总步骤":item["steps"].as_array().map(Vec::len),
                    "推迟次数":item["deferred"], "建议":item["suggestion"], "关联任务状态":item["status"]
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

#[test]
fn old_goals_upgrade_once_and_progress_requires_fresh_confirmation() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.0.execute_batch("DROP TABLE goals;
        CREATE TABLE goals(id INTEGER PRIMARY KEY,rev INTEGER DEFAULT 0,title TEXT,next TEXT,due INTEGER,state TEXT DEFAULT '进行中',suggestion TEXT DEFAULT '',job INTEGER);
        INSERT INTO goals(title,next,due) VALUES('旧计划','装配',1);")?;
    initialize(&d.0)?;
    initialize(&d.0)?;
    assert_eq!(d.goals()?[0]["steps"], json!(["装配"]));
    d.goal_action(1, 0, "done")?;
    d.add_goal("外壳", "绘图\n打印\n试装", 3600, "")?;
    assert!(d.goal_action(2, 0, "done").is_err());
    d.goal_action(2, 0, "advance")?;
    assert!(d.goal_action(2, 0, "advance").is_err());
    let item = &d.goals()?[0];
    assert_eq!(item["progress"], 1);
    assert_eq!(item["next"], "打印");
    assert!(item["due"].as_i64().unwrap() >= now() + 3598);
    d.goal_action(2, 1, "day")?;
    d.goal_action(2, 2, "week")?;
    assert!(d.follow_up(now() + 604900)?);
    assert!(field(&d.goals()?[0], "suggestion").contains("卡点"));
    d.goal_action(2, 4, "advance")?;
    d.goal_action(2, 5, "done")?;
    assert!(d.goal_context("我的目标")?.is_empty());
    Ok(())
}
