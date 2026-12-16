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
        let row = self
            .0
            .query_row(
                "UPDATE jobs SET detail=?,pending=(device IS NOT NULL OR run_model),rev=rev+1
             WHERE id=? AND rev=? AND status='等待中' AND pending=0 AND kind='条件触发'
             RETURNING txt,pending",
                params![event.description(), id, rev],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((text, false)) => Some(format!("{text}，{}", event.description())),
            _ => None,
        })
    }

    pub fn monitoring(&self) -> R<bool> {
        Ok(self.0.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE kind IN ('条件触发','温度监控') AND status='等待中' AND threshold>0)",[],|r|r.get(0))?)
    }

    pub fn evaluate_conditions(&self, data: &Readings) -> R<Vec<String>> {
        let tx = self.0.unchecked_transaction()?;
        let mut notices = vec![];
        let rows = {
            let mut q = tx.prepare(
                "SELECT id,txt,threshold,latched,detail,rule,(device IS NOT NULL OR run_model),pending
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
                ))
            })?;
            items.collect::<Result<Vec<_>, _>>()?
        };
        for (id, text, limit, latched, old, raw, needs_worker, pending) in rows {
            let rule: Rule = serde_json::from_str(&raw)?;
            let (next, enqueue, detail) = match rule.evaluate(data, limit, latched) {
                Transition::Missing(msg) => (latched && !pending, false, msg),
                Transition::Trigger(msg) => {
                    if !needs_worker {
                        notices.push(format!("{text}，{msg}"));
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
        let cfg = d.begin_device(id)?;
        assert!(work.device.unwrap().validate(&cfg).is_err());
        assert!(d.cancel_job(id, None).is_err());
        assert!(d.finish_job(id, false, "权限已关闭", now())?);
        for value in [90., 79., 81., 75.] {
            sample(value)?;
            assert!(d.claim(now())?.is_none());
        }
        sample(80.)?;
        assert_eq!(d.claim(now())?.unwrap().id, id);
        d.cancel_job(id, None)?;
        assert!(d.begin_device(id).is_err());
        Ok(())
    }
}
