//! Task definitions and atomic state transitions. No network or sensor I/O here.
use super::jobs::{changed, validate};
use super::*;

#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct Plan {
    pub kind: String,
    pub rule: conditions::Rule,
    pub title: String,
    pub text: String,
    pub due: i64,
    pub period: i64,
    pub threshold: i64,
    pub readout: bool,
    pub run_model: bool,
    pub output_name: String,
    pub device: Option<system::Action>,
}
pub struct Work {
    pub revision: i64,
    pub trigger: Option<(conditions::Rule, String)>,
    pub id: i64,
    pub chat: i64,
    pub text: String,
    pub scheduled: bool,
    pub owner_voice: bool,
    pub anchor: i64,
    pub readout: bool,
    pub output_name: String,
    pub device: Option<system::Action>,
}

use conditions::{events::Event, Rule};
fn check_source(rule: Rule, cfg: &V) -> R<()> {
    if matches!(
        rule,
        Rule::Event {
            event: Event::FileAdded
        }
    ) && cfg["files"] != true
    {
        return Err("请先启用工作区，再监听新增文件".into());
    }
    Ok(())
}
impl Work {
    pub fn actor(&self) -> Who {
        if self.owner_voice {
            Who::Owner
        } else {
            Who::Admin
        }
    }
    pub fn check_source(&self, cfg: &V) -> R<()> {
        if let Some((rule, _)) = &self.trigger {
            check_source(*rule, cfg)?;
            if cfg["tools"] != true {
                return Err("工具调用已关闭，未执行自动操作".into());
            }
        }
        Ok(())
    }
}

impl Plan {
    fn device_json(&self) -> R<Option<String>> {
        Ok(self.device.map(|v| serde_json::to_string(&v)).transpose()?)
    }
    fn check(&self, cfg: &V) -> R<()> {
        if self.run_model && (self.kind != "条件触发" || self.device.is_some()) {
            return Err("条件触发只能选择一种动作".into());
        }
        if self.kind == "条件触发" {
            check_source(self.rule, cfg)?;
            if self.run_model && cfg["tools"] != true {
                return Err("请开启工具调用".into());
            }
        }
        if (self.run_model || matches!(self.kind.as_str(), "后台任务" | "定时执行"))
            && self.device.is_none()
            && field(cfg, "chat_key").trim().is_empty()
        {
            return Err("请先配置对话 API Key".into());
        }
        if let Some(action) = self.device {
            if !matches!(self.kind.as_str(), "定时执行" | "条件触发") {
                return Err("系统动作仅用于定时和条件触发".into());
            }
            action.validate(cfg)?;
        }
        if self.title.chars().count() > 120 {
            return Err("任务标题最多 120 字".into());
        }
        if !self.output_name.is_empty() {
            if self.kind != "后台任务" {
                return Err("只有即时后台任务可以新建文件".into());
            }
            workspace::validate_name(&self.output_name)?;
        }
        validate(&self.text, self.due, self.period)?;
        match self.kind.as_str() {
            "后台任务" if self.due == 0 && self.period == 0 => (),
            "提醒" | "定时执行" if self.due > now() => (),
            "条件触发" | "温度监控" if self.due == 0 && self.period == 0 => {
                if self.kind == "温度监控" && self.rule != conditions::Rule::default() {
                    return Err("旧版监控仅支持 CPU 高温".into());
                }
                self.rule.validate(self.threshold)?;
            }
            _ => return Err("任务类型或时间不正确，请选择未来时间".into()),
        }
        Ok(())
    }
}

impl Store {
    pub fn local_time(&self, stamp: i64) -> R<String> {
        Ok(self.0.query_row(
            "SELECT datetime(?, 'unixepoch','localtime')",
            [stamp],
            |r| r.get(0),
        )?)
    }
    pub fn parse_start(&self, when: &str, start: i64) -> R<i64> {
        let when = when.trim();
        if let Some(delay) = when.strip_prefix('+') {
            let secs = delay
                .parse::<i64>()
                .ok()
                .filter(|n| (1..=31536000).contains(n))
                .ok_or("相对时间应为 +秒数")?;
            return Ok(start + secs);
        }
        let normalized = if when.len() == 16 {
            format!("{when}:00")
        } else {
            when.to_string()
        };
        let stamp: Option<i64> =
            self.0
                .query_row("SELECT unixepoch(?,'utc')", [&normalized], |r| r.get(0))?;
        let stamp = stamp.ok_or("请用设备本地时间 YYYY-MM-DD HH:MM")?;
        if self.local_time(stamp)? != normalized {
            return Err("日期或时间无效".into());
        }
        Ok(stamp)
    }
    pub fn create_plan(&self, p: &Plan, chat: i64, origin: &str) -> R<i64> {
        let config = self.setting()?;
        p.check(&config)?;
        if !p.output_name.is_empty()
            && !tools::can_create(
                &config,
                if origin == "voice" {
                    Who::Owner
                } else {
                    Who::Admin
                },
            )
        {
            return Err("当前未授权新建工作区文件".into());
        }
        self.0.execute(
            "INSERT INTO jobs(kind,txt,due,period,status,detail,chat_id,origin,threshold,readout,anchor,title,output_name,rule,device,run_model)
            VALUES(?,?,?,?,'等待中','',?,?,?,?,?,nullif(?,''),?,?,?,?)",
            params![
                p.kind,
                p.text.trim(),
                p.due,
                p.period,
                chat,
                origin,
                p.threshold,
                p.readout,
                if origin=="chat" {self.last_message()?} else {0},
                p.title.trim(),
                p.output_name,
                serde_json::to_string(&p.rule)?,
                p.device_json()?,
                p.run_model,
            ],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    pub fn change_plan(&self, id: i64, rev: i64, p: &Plan) -> R<()> {
        p.check(&self.setting()?)?;
        // Upgrade legacy temperature monitors only when the user edits them.
        // Their uid, pause state and full event history survive the change.
        changed(self.0.execute(
            "UPDATE jobs SET kind=?1,rule=?2,device=?3,run_model=?4,pending=0,
             title=nullif(?5,''),txt=?6,due=?7,period=?8,threshold=?9,readout=?10,
             latched=0,reserved=0,detail='已更新',rev=rev+1
             WHERE id=?11 AND rev=?12 AND kind<>'后台任务'
             AND (kind=?1 OR (kind='温度监控' AND ?1='条件触发'))
             AND status IN ('等待中','已暂停')",
            params![
                p.kind,
                serde_json::to_string(&p.rule)?,
                p.device_json()?,
                p.run_model,
                p.title.trim(),
                p.text.trim(),
                p.due,
                p.period,
                p.threshold,
                p.readout,
                id,
                rev
            ],
        )?)
    }

    pub fn switch_plan(&self, id: i64, rev: Option<i64>, resume: bool) -> R<()> {
        let sql = if resume {
            // Interrupted one-shot actions require explicit recreation, never blind replay.
            "UPDATE jobs SET status='等待中',rev=rev+1,detail='已恢复',pending=0,
             latched=CASE WHEN status='待核实' OR reserved=1 THEN latched ELSE 0 END,reserved=0,
             due=CASE WHEN period>0 AND (due<=?3 OR status='待核实')
                      THEN max(?3,due)+period-(max(?3,due)-due)%period ELSE due END
             WHERE id=?1 AND (?2 IS NULL OR rev=?2) AND
             ((status='已暂停' AND (kind IN ('条件触发','温度监控') OR due>?3 OR period>0))
              OR (status='待核实' AND (period>0 OR kind='条件触发')))"
        } else {
            "UPDATE jobs SET status='已暂停',pending=0,rev=rev+1
             WHERE id=?1 AND (?2 IS NULL OR rev=?2) AND status='等待中' AND kind<>'后台任务'"
        };
        let n = if resume {
            self.0.execute(sql, params![id, rev, now()])?
        } else {
            self.0.execute(sql, params![id, rev])?
        };
        if n == 0 {
            return Err("任务已变化或不可操作，过期的单次任务请先编辑时间".into());
        }
        Ok(())
    }

    pub fn claim(&self, time: i64) -> R<Option<Work>> {
        let tx = self.0.unchecked_transaction()?;
        let job = tx
            .query_row(
                "SELECT id,chat_id,txt,kind,origin,readout,anchor,output_name,device,rule,detail,rev+1
             FROM jobs WHERE status='等待中'
             AND (SELECT count(*) FROM jobs WHERE status IN ('执行中','应用中','取消中'))<2
             AND (pending=1 OR kind='后台任务' OR (kind='定时执行' AND due<=?))
             ORDER BY id LIMIT 1",
                [time],
                |r| {
                    let kind = r.get::<_, String>(3)?;
                    let trigger = if kind == "条件触发" {
                        let rule = serde_json::from_str(&r.get::<_, String>(9)?)
                            .map_err(|_| rusqlite::Error::InvalidQuery)?;
                        Some((rule, r.get(10)?))
                    } else {
                        None
                    };
                    let device = r
                        .get::<_, Option<String>>(8)?
                        .map(|s| serde_json::from_str(&s))
                        .transpose()
                        .map_err(|_| rusqlite::Error::InvalidQuery)?;
                    Ok(Work {
                        revision:r.get(11)?,
                        id: r.get(0)?,
                        chat: r.get(1)?,
                        text: r.get(2)?,
                        scheduled: kind != "后台任务",
                        owner_voice: r.get::<_, String>(4)? == "voice",
                        readout: r.get(5)?,
                        anchor: r.get(6)?,
                        output_name: r.get(7)?,
                        device,
                        trigger,
                    })
                },
            )
            .optional()?;
        if let Some(j) = &job {
            changed(tx.execute("UPDATE jobs SET status='执行中',reserved=1,pending=0,detail='已领取，尚未开始',rev=rev+1 WHERE id=? AND status='等待中'",[j.id])?)?;
        }
        tx.commit()?;
        Ok(job)
    }

    pub fn start_work(&self, work: &Work) -> R<()> {
        changed(self.0.execute(
            "UPDATE jobs SET reserved=0,detail='正在处理'
            WHERE id=? AND rev=? AND status='执行中' AND reserved=1",
            [work.id, work.revision],
        )?)
    }

    pub fn finish_job(&self, id: i64, outcome: JobOutcome, detail: &str, time: i64) -> R<bool> {
        // Chat and device success already share a transaction with the reply.
        let tx = self
            .0
            .is_autocommit()
            .then(|| self.0.unchecked_transaction())
            .transpose()?;
        let state = outcome.label();
        let detail = detail.chars().take(8000).collect::<String>();
        let saved = self.0.execute(
            "UPDATE jobs SET
          detail=CASE WHEN period>0 OR kind='条件触发' THEN ?1||' · '||?2 ELSE ?2 END,
          status=CASE WHEN period>0 OR kind='条件触发' THEN '等待中' ELSE ?1 END,
          due=CASE WHEN period>0 THEN max(?3,due)+period-(max(?3,due)-due)%period ELSE due END,
          rev=rev+1 WHERE id=?4 AND status IN ('执行中','应用中')
          AND NOT EXISTS(SELECT 1 FROM tool_audit WHERE job=?4 AND status='执行中')",
            params![state, detail, time, id],
        )? == 1;
        if saved {
            inbox::record(&self.0, id, state, &self.job_title(id)?)?;
        }
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(saved)
    }

    pub fn begin_device(&self, work: &Work) -> R<V> {
        changed(self.0.execute(
            "UPDATE jobs SET status='应用中',reserved=0,detail='正在应用系统动作',rev=rev+1
            WHERE id=? AND rev=? AND status='执行中' AND reserved=0 AND device IS NOT NULL",
            [work.id, work.revision],
        )?)?;
        self.setting()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manual_background_uses_history_only_through_submit() -> R<()> {
        let db = Store::open(":memory:".as_ref())?;
        db.patch(&json!({"chat_key":"test"}))?;
        let chat = db.start("前文", None)?;
        db.start("整理", None)?;
        db.create_plan(
            &Plan {
                kind: "后台任务".into(),
                text: "整理".into(),
                ..Default::default()
            },
            chat,
            "chat",
        )?;
        db.start("后续私密消息", None)?;
        let work = db.claim(now())?.unwrap();
        let messages = db.history_until(chat, work.anchor)?;
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["content"], "整理");
        Ok(())
    }
    #[test]
    fn recurring_execution_claim_once_and_skip_missed_slots() -> R<()> {
        let db = Store::open(":memory:".as_ref())?;
        db.patch(&json!({"chat_key":"test"}))?;
        let first = now() + 600;
        let p = Plan {
            kind: "定时执行".into(),
            text: "查询".into(),
            due: first,
            period: 3600,
            ..Default::default()
        };
        let id = db.create_plan(&p, 0, "text")?;
        db.switch_plan(id, Some(0), false)?;
        assert!(db.claim(first)?.is_none());
        assert!(db.switch_plan(id, Some(0), true).is_err());
        db.switch_plan(id, Some(1), true)?;
        assert!(db.claim(first - 1)?.is_none());
        assert!(db.due(first)?.is_empty());
        assert_eq!(db.claim(first)?.unwrap().id, id);
        assert!(db.claim(first)?.is_none());
        assert!(db.finish_job(id, JobOutcome::Complete, "结果", first + 7300)?);
        assert_eq!(db.inbox()?[0]["kind"], "完成");
        assert_eq!(db.jobs()?[0]["due"], first + 10800);
        assert_eq!(db.jobs()?[0]["status"], "等待中");
        assert!(db.job_events(id)?[0]["detail"]
            .as_str()
            .unwrap()
            .contains("结果"));
        let next = db.claim(first + 10800)?.unwrap();
        db.cancel_job(next.id, None)?;
        assert!(!db.finish_job(id, JobOutcome::Complete, "迟到", first + 10801)?);
        assert!(db.claim(first + 18000)?.is_none());
        Ok(())
    }
    #[test]
    fn interrupted_schedules_never_repeat_the_consumed_slot() -> R<()> {
        let d = Store::open(":memory:".as_ref())?;
        let first = now() + 3600;
        let plan = Plan {
            kind: "定时执行".into(),
            text: "系统状态".into(),
            due: first,
            period: 600,
            device: Some(system::Action::Status),
            ..Default::default()
        };
        let id = d.create_plan(&plan, 0, "web")?;
        let work = d.claim(first)?.unwrap();
        assert_eq!(work.id, id);
        d.start_work(&work)?;
        d.begin_device(&work)?;
        d.begin_tool(0, id, Who::Admin, "system_info")?;
        jobs::initialize(&d.0)?;
        assert_eq!(d.jobs()?[0]["status"], "待核实");
        assert_eq!(d.recent_tools(1)?[0]["status"], "待核实");
        assert!(d.claim(first + 600)?.is_none());
        assert!(!d.progress(id, work.revision, "迟到")?);
        // Even if the clock moved backwards, resume starts at the next slot.
        d.switch_plan(id, None, true)?;
        assert!(d.claim(first)?.is_none());
        assert_eq!(d.claim(first + 600)?.unwrap().id, id);
        Ok(())
    }

    #[test]
    fn monitor_rearms_only_after_cooling_and_survives_pause() -> R<()> {
        let db = Store::open(":memory:".as_ref())?;
        let p = Plan {
            kind: "温度监控".into(),
            text: "过热".into(),
            threshold: 70,
            ..Default::default()
        };
        let id = db.create_plan(&p, 0, "voice")?;
        assert!(db.monitoring()?);
        assert!(db.temperatures(None)?.is_empty());
        assert_eq!(db.temperatures(Some(70.))?.len(), 1);
        for t in [78., 69., 72., 67.] {
            assert!(db.temperatures(Some(t))?.is_empty());
        }
        assert_eq!(db.temperatures(Some(75.))?.len(), 1);
        db.switch_plan(id, None, false)?;
        assert!(!db.monitoring()?);
        assert!(db.temperatures(Some(88.))?.is_empty());
        db.switch_plan(id, None, true)?;
        assert_eq!(db.temperatures(Some(88.))?.len(), 1);
        assert!(db.claim(now())?.is_none());
        Ok(())
    }
    #[test]
    fn legacy_monitor_can_become_an_event_without_losing_its_identity() -> R<()> {
        let d = Store::open(":memory:".as_ref())?;
        let mut p = Plan {
            kind: "温度监控".into(),
            text: "旧温度".into(),
            threshold: 70,
            ..Default::default()
        };
        let id = d.create_plan(&p, 0, "web")?;
        let key = d.job_key(id)?;
        d.switch_plan(id, Some(0), false)?;
        p.kind = "条件触发".into();
        p.rule = Rule::Event {
            event: Event::FileAdded,
        };
        p.threshold = 0;
        p.run_model = true;
        p.text = "整理设备报告".into();
        assert!(d.change_plan(id, 1, &p).is_err());
        d.patch(&json!({"files":true,"chat_key":"test"}))?;
        d.change_plan(id, 1, &p)?;
        assert_eq!(d.job_key(id)?, key);
        assert!(d.event_rules()?.is_empty());
        d.switch_plan(id, Some(2), true)?;
        assert_eq!(d.event_rules()?, [(id, 3, Event::FileAdded)]);
        d.fire_event(id, 2, Event::FileAdded)?;
        assert!(d.claim(now())?.is_none());
        d.fire_event(id, 3, Event::FileAdded)?;
        let work = d.claim(now())?.unwrap();
        assert!(work.scheduled && work.device.is_none());
        assert_eq!(work.trigger, Some((p.rule, "工作区有新增文件".to_owned())));
        d.patch(&json!({"files":false}))?;
        assert!(work.check_source(&d.setting()?).is_err());
        d.finish_job(id, JobOutcome::Failed, "已关闭", now())?;
        assert_eq!(d.jobs()?[0]["status"], "等待中");
        assert!(d.job_events(id)?.len() > 4);
        Ok(())
    }
    #[test]
    fn local_time_roundtrip_and_invalid_dates() -> R<()> {
        let db = Store::open(":memory:".as_ref())?;
        let n = now();
        assert_eq!(db.parse_start(&db.local_time(n)?, n)?, n);
        assert_eq!(db.parse_start("+300", n)?, n + 300);
        for bad in ["+0", "-1", "明天", "2026-02-31 12:00", "2026-01-05 25:00"] {
            assert!(db.parse_start(bad, n).is_err());
        }
        Ok(())
    }
}

#[test]
fn restart_distinguishes_reservation_from_started_work() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.patch(&json!({"chat_key":"fixture"}))?;
    let id = d.create_plan(
        &Plan {
            kind: "后台任务".into(),
            text: "整理资料".into(),
            ..Default::default()
        },
        0,
        "web",
    )?;
    let old = d.claim(now())?.unwrap();
    assert_eq!(id, old.id);
    jobs::initialize(&d.0)?;
    let work = d.claim(now())?.unwrap();
    assert_eq!(id, work.id);
    assert!(d.start_work(&old).is_err());
    d.start_work(&work)?;
    assert!(d.start_work(&work).is_err());
    jobs::initialize(&d.0)?;
    assert_eq!(d.jobs()?[0]["status"], "待核实");
    assert!(d.claim(now())?.is_none());
    Ok(())
}

#[test]
fn late_progress_cannot_reclaim_or_fail_a_new_period() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.patch(&json!({"chat_key":"fixture"}))?;
    let first = now() + 120;
    let id = d.create_plan(
        &Plan {
            kind: "定时执行".into(),
            text: "汇报".into(),
            due: first,
            period: 600,
            ..Default::default()
        },
        0,
        "web",
    )?;
    assert!(!d.progress(id, 0, "尚未领取")?);
    let old = d.claim(first)?.unwrap();
    assert!(!d.progress(id, old.revision, "尚未开始")?);
    d.start_work(&old)?;
    assert!(d.running(id, old.revision)?);
    assert!(d.progress(id, old.revision, "处理")?);
    assert!(d.finish_job(id, JobOutcome::Complete, "完成", first)?);
    assert!(!d.progress(id, old.revision, "等待下次")?);
    let next = d.claim(first + 600)?.unwrap();
    d.start_work(&next)?;
    assert!(!d.progress(id, old.revision, "旧周期")?);
    assert!(!d.fail_run(id, old.revision, "旧错误")?);
    assert!(d.running(id, next.revision)?);
    assert!(d.fail_run(id, next.revision, "本次失败")?);
    assert_eq!(d.jobs()?[0]["status"], "等待中");
    Ok(())
}

#[test]
fn uncertain_receipt_overrides_conditional_reservation() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    let id = d.job("条件触发", "待核对", 0, 0)?;
    d.0.execute("UPDATE jobs SET status='执行中' WHERE id=?", [id])?;
    d.begin_tool(0, id, Who::Admin, "volume")?;
    // Simulate a conflicting reservation left by an older writer.
    d.0.execute("UPDATE jobs SET reserved=1 WHERE id=?", [id])?;
    jobs::initialize(&d.0)?;
    assert_eq!(d.jobs()?[0]["status"], "待核实");
    assert_eq!(d.inbox()?[0]["kind"], "待核实");
    assert!(d.claim(now())?.is_none());
    Ok(())
}
