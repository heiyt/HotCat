//! Shared admission for direct and scheduled Linux actions. Never wait on a
//! previous mixer write or hold the database across a device call.
use super::*;
use std::sync::{MutexGuard, TryLockError};
use system::Action;

#[derive(Default)]
pub struct Controls {
    mixer: Mutex<()>,
    backlight: Mutex<()>,
}

impl Controls {
    fn acquire(&self, action: Action) -> R<Option<MutexGuard<'_, ()>>> {
        let gate = match action {
            Action::Status => return Ok(None),
            Action::Brightness { .. } => &self.backlight,
            Action::Volume { .. } | Action::Mute | Action::Unmute => &self.mixer,
        };
        match gate.try_lock() {
            Ok(guard) => Ok(Some(guard)),
            Err(TryLockError::WouldBlock) => Err("设备正在调节中，本次未执行".into()),
            Err(TryLockError::Poisoned(_)) => Err("设备上次操作异常，请检查实际状态".into()),
        }
    }
}

pub enum Origin<'a> {
    Direct(Who),
    Task(&'a db::Work),
}

pub fn execute(a: &App, action: Action, origin: Origin<'_>) -> R<String> {
    let _guard = a.controls.acquire(action)?;
    let (who, task) = match origin {
        Origin::Direct(who) => (who, None),
        Origin::Task(work) => {
            if work.device != Some(action) {
                return Err("任务动作不一致".into());
            }
            (work.actor(), Some(work))
        }
    };
    let tool = match action {
        Action::Status => "system_info",
        Action::Volume { .. } => "volume",
        Action::Mute => "mute",
        Action::Unmute => "unmute",
        Action::Brightness { .. } => "brightness",
    };
    let (cfg, ticket) = {
        let d = a.db();
        if !who.personal() {
            return Err("访客不能执行系统动作".into());
        }
        if let Some(work) = task {
            let tx = d.0.unchecked_transaction()?;
            let cfg = d.begin_device(work)?;
            work.check_source(&cfg)?;
            action.validate(&cfg)?;
            let receipt = d.begin_tool(work.chat, work.id, who, tool)?;
            tx.commit()?;
            (cfg, Some((work, receipt)))
        } else {
            // Direct tools already have a turn-scoped receipt in dialog::executor.
            (d.setting()?, None)
        }
    };
    let result = action.run(&cfg);
    if let Some((work, receipt)) = ticket {
        let d = a.db();
        match &result {
            Ok(body) => d.finish_device(work, receipt, body)?,
            Err(_) => d.finish_tool(receipt, false)?,
        }
    }
    result
}

#[test]
fn mixer_conflicts_are_rejected_without_blocking_other_capabilities() -> R<()> {
    let controls = Controls::default();
    let held = controls.acquire(Action::Mute)?;
    assert!(controls.acquire(Action::Unmute).is_err());
    assert!(controls.acquire(Action::Volume { value: 20 }).is_err());
    assert!(controls
        .acquire(Action::Brightness { value: 50 })?
        .is_some());
    assert!(controls.acquire(Action::Status)?.is_none());
    drop(held);
    assert!(controls.acquire(Action::Unmute)?.is_some());
    Ok(())
}
