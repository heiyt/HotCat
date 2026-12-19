//! Persist edges separately from task execution. A held condition fires once.
use super::*;
use crate::{
    conditions::{events::Event, Rule, Transition},
    system::sensors::Readings,
};

impl Store {
    pub fn event_rules(&self) -> R<Vec<(i64, i64, Event)>> {
        let mut q = self.0.prepare(
            "SELECT id,rev,rule FROM jobs WHERE kind='条件触发' AND threshold=0
             AND status='等待中' AND pending=0",
        )?;
        let mut rows = q.query([])?;
        let mut rules = Vec::new();
        while let Some(row) = rows.next()? {
            if let Rule::Event { event } = serde_json::from_str(&row.get::<_, String>(2)?)? {
                rules.push((row.get(0)?, row.get(1)?, event));
            }
        }
        Ok(rules)
    }

    pub fn fire_event(&self, id: i64, rev: i64, event: Event) -> R<Option<String>> {
        if event == Event::FileAdded && self.setting()?["files"] != true {
            return Ok(None);
        }
        let tx = self.0.unchecked_transaction()?;
        let row = tx
            .query_row(
                "UPDATE jobs SET detail=?,pending=(device IS NOT NULL OR run_model),rev=rev+1
             WHERE id=? AND rev=? AND status='等待中' AND pending=0 AND kind='条件触发'
             RETURNING txt,pending",
                params![event.description(), id, rev],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?;
        let notice = match row {
            Some((text, false)) => {
                let body = format!("{text}，{}", event.description());
                inbox::record(&tx, id, "条件触发", &body)?;
                Some(body)
            }
            _ => None,
        };
        tx.commit()?;
        Ok(notice)
    }

    pub fn monitoring(&self) -> R<bool> {
        Ok(self.0.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE kind IN ('条件触发','温度监控') AND status='等待中' AND threshold>0)",[],|r|r.get(0))?)
    }

    pub fn evaluate_conditions(&self, data: &Readings) -> R<Vec<String>> {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        self.sample_at(
            data,
            START
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_secs() as i64,
        )
    }
    fn sample_at(&self, data: &Readings, seconds: i64) -> R<Vec<String>> {
        let tx = self.0.unchecked_transaction()?;
        let mut notices = vec![];
        let rows = {
            let mut q = tx.prepare(
                "SELECT id,txt,threshold,latched,detail,rule,(device IS NOT NULL OR run_model),pending,rev
                FROM jobs WHERE kind IN ('条件触发','温度监控') AND status='等待中' AND threshold>0",
            )?;
            let items = q.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, bool>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, bool>(6)?,
                    r.get::<_, bool>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            })?;
            items.collect::<Result<Vec<_>, _>>()?
        };
        for (id, text, limit, latched, old, raw, needs_worker, pending, rev) in rows {
            let rule: Rule = serde_json::from_str(&raw)?;
            let transition = rule.evaluate(data, limit, latched);
            if rule.hold() > 0 {
                if matches!(transition, Transition::Trigger(_)) {
                    let first:i64=tx.query_row("INSERT INTO condition_time(job,rev,first,last) VALUES(?1,?2,?3,?3)
                        ON CONFLICT(job) DO UPDATE SET first=CASE WHEN rev=?2 AND ?3-last BETWEEN 0 AND 25 THEN first ELSE ?3 END,rev=?2,last=?3 RETURNING first",
                        params![id,rev,seconds],|row|row.get(0))?;
                    if seconds - first < i64::from(rule.hold()) {
                        continue;
                    }
                }
                tx.execute("DELETE FROM condition_time WHERE job=?", [id])?;
            }
            let (next, enqueue, detail) = match transition {
                Transition::Missing(msg) => (latched && !pending, false, msg),
                Transition::Trigger(msg) => {
                    if !needs_worker {
                        let body = format!("{text}，{msg}");
                        inbox::record(&tx, id, "条件触发", &body)?;
                        notices.push(body);
                    }
                    (true, needs_worker, msg)
                }
                Transition::Reset(msg) => (false, false, msg),
                Transition::Stable if old.starts_with("未检测") => {
                    (latched, false, "读数已恢复".into())
                }
                Transition::Stable => continue,
            };
            if latched != next || old != detail || pending != enqueue {
                tx.execute(
                    "UPDATE jobs SET latched=?,pending=?,detail=?,rev=rev+1 WHERE id=?",
                    params![next, enqueue, detail, id],
                )?;
            }
        }
        tx.commit()?;
        Ok(notices)
    }
    #[cfg(test)]
    pub fn temperatures(&self, cpu: Option<f64>) -> R<Vec<String>> {
        self.evaluate_conditions(&Readings {
            cpu,
            ..Readings::default()
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::conditions::{Comparison, Metric};
    #[test]
    fn restart_does_not_replay_queued_or_in_flight_thresholds() -> R<()> {
        for claimed in [false, true] {
            let d = Store::open(":memory:".as_ref())?;
            let plan = Plan {
                kind: "条件触发".into(),
                text: "检查系统".into(),
                threshold: 70,
                device: Some(system::Action::Status),
                ..Plan::default()
            };
            let id = d.create_plan(&plan, 0, "web")?;
            d.temperatures(Some(80.))?;
            if claimed {
                assert_eq!(d.claim(now())?.unwrap().id, id);
            }
            jobs::initialize(&d.0)?;
            if claimed {
                d.switch_plan(id, None, true)?;
            }
            d.temperatures(Some(80.))?;
            assert!(d.claim(now())?.is_none());
            d.temperatures(Some(60.))?;
            d.temperatures(Some(80.))?;
            assert_eq!(d.claim(now())?.unwrap().id, id);
        }
        Ok(())
    }

    #[test]
    fn one_execution_per_edge_and_revocation() -> R<()> {
        let d = Store::open(":memory:".as_ref())?;
        let plan = Plan {
            kind: "条件触发".into(),
            text: "内存提醒".into(),
            threshold: 80,
            rule: Rule::Threshold {
                metric: Metric::Memory,
                comparison: Comparison::Gte,
            },
            device: Some(system::Action::Mute),
            ..Plan::default()
        };
        assert!(d.create_plan(&plan, 0, "voice").is_err());
        d.patch(&json!({"volume":true}))?;
        let id = d.create_plan(&plan, 0, "voice")?;
        let sample = |value| {
            d.evaluate_conditions(&Readings {
                memory: Some(value),
                ..Readings::default()
            })
        };
        sample(78.)?;
        assert!(d.claim(now())?.is_none());
        sample(82.)?;
        let work = d.claim(now())?.unwrap();
        assert_eq!(work.device, plan.device);
        d.patch(&json!({"volume":false}))?;
        d.start_work(&work)?;
        let cfg = d.begin_device(&work)?;
        assert!(work.device.unwrap().validate(&cfg).is_err());
        assert!(d.cancel_job(id, None).is_err());
        assert!(d.finish_job(id, JobOutcome::Failed, "权限已关闭", now())?);
        for value in [90., 79., 81., 75.] {
            sample(value)?;
            assert!(d.claim(now())?.is_none());
        }
        sample(80.)?;
        let next = d.claim(now())?.unwrap();
        assert_eq!(next.id, id);
        d.start_work(&next)?;
        assert!(d.begin_device(&work).is_err());
        d.cancel_job(id, None)?;
        assert!(d.begin_device(&next).is_err());
        Ok(())
    }
}

#[test]
fn combined_thresholds_require_continuous_fresh_samples() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    let rule: Rule = serde_json::from_value(json!({"metric":"cpu","comparison":"gte","hold":20,
        "second":{"metric":"memory","comparison":"lte","threshold":50}}))?;
    d.create_plan(
        &Plan {
            kind: "条件触发".into(),
            threshold: 60,
            text: "温度提醒".into(),
            rule,
            ..Default::default()
        },
        0,
        "web",
    )?;
    let poll = |t, cpu| {
        d.sample_at(
            &Readings {
                cpu,
                memory: Some(30.),
                ..Default::default()
            },
            t,
        )
    };
    for (t, value) in [(0, Some(80.)), (10, None), (20, Some(80.)), (30, Some(80.))] {
        assert!(poll(t, value)?.is_empty());
    }
    assert_eq!(poll(40, Some(80.))?.len(), 1);
    assert!(poll(50, Some(80.))?.is_empty());
    assert!(poll(60, Some(50.))?.is_empty());
    assert!(poll(70, Some(80.))?.is_empty());
    assert!(poll(110, Some(80.))?.is_empty());
    let or: Rule = serde_json::from_value(
        json!({"metric":"cpu","comparison":"gte","hold":0,"any":true,
        "second":{"metric":"memory","comparison":"lte","threshold":50}}),
    )?;
    assert!(matches!(
        or.evaluate(
            &Readings {
                cpu: Some(70.),
                ..Default::default()
            },
            60,
            false
        ),
        Transition::Trigger(_)
    ));
    Ok(())
}
