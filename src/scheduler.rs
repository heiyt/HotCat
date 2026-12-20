//! Local timers and sensor checks never wait for an LLM. At most two background
//! workers run concurrently; foreground turns retain their own cancellation state.
use super::*;
use crate::behavior::Priority;

fn announce(a: &App, text: &str, priority: Priority) {
    let posted = a.behavior.post(&a.db(), text, priority);
    if let Err(e) = posted {
        a.error(e)
    }
}
fn update(a: &App, text: &str) {
    announce(a, text, Priority::Update)
}

pub fn spawn(app: Arc<App>) {
    thread::spawn(move || {
        let mut tick = 0u64;
        let mut events = conditions::events::Watcher::default();
        while !app.stop_service.load(SeqCst) {
            if let Err(e) = poll(&app, tick, &mut events, db::now()) {
                app.error(format!("任务调度异常 · {e}"));
            }
            tick = tick.wrapping_add(1);
            thread::sleep(Duration::from_secs(1));
        }
    });
}

fn poll(a: &Arc<App>, tick: u64, events: &mut conditions::events::Watcher, now: i64) -> R<()> {
    let paused = clock::invalid(now);
    a.emit(Event::ClockPaused(paused));
    if paused {
        return Ok(());
    }
    let due = a.db().due(now)?;
    if !due.is_empty() {
        announce(a, &format!("提醒，{}", due.join("。")), Priority::Reminder);
    }
    // A broken event source must not block unrelated timers and reminders.
    match events.poll(a) {
        Ok(lines) if !lines.is_empty() => update(a, &lines.join("。")),
        Err(e) => a.error(format!("事件采集失败 · {e}")),
        _ => (),
    }
    if tick.is_multiple_of(10) {
        match sample_conditions(a) {
            Ok(lines) if !lines.is_empty() => update(a, &lines.join("。")),
            Err(e) => a.error(format!("条件采集失败 · {e}")),
            _ => (),
        }
    }
    if due.is_empty() && tick.is_multiple_of(3) {
        if let Err(e) = follow_up(a, now) {
            a.error(format!("目标跟进异常 · {e}"));
        }
    }
    if !a.live.lock().unwrap().flow.available() || a.inflight.load(SeqCst) >= 3 {
        return Ok(());
    }
    let next = a.db().claim(now)?;
    if let Some(work) = next {
        let id = work.id;
        let revision = work.revision;
        a.emit(Event::Claimed(id, revision));
        a.inflight.fetch_add(1, SeqCst);
        let app = a.clone();
        if let Err(e) = thread::Builder::new()
            .name(format!("task-{id}"))
            .spawn(move || {
                let res = execute(&app, &work);
                let status = match &res {
                    Ok(r) => r.outcome.label(),
                    Err(_)
                        if app.db().running(id, revision).is_ok_and(|running| !running)
                            && work.device.is_none() =>
                    {
                        "已取消"
                    }
                    Err(_) => "失败",
                };
                app.emit(Event::Finish(Lane::Job(id, revision), status));
                app.inflight.fetch_sub(1, SeqCst);
                let title = job_label(&app, id);
                match res {
                    Ok(r) if r.outcome == db::JobOutcome::Partial => {
                        update(&app, &format!("{title}部分完成，请查看任务详情"))
                    }
                    Ok(r) if work.readout => update(
                        &app,
                        &format!("{title}，{}", r.text.chars().take(300).collect::<String>()),
                    ),
                    Ok(_) if !work.output_name.is_empty() => {
                        update(&app, &format!("{title}已保存到工作区"))
                    }
                    Ok(_) => update(&app, &format!("{title}已完成")),
                    Err(e) => failed(&app, id, revision, &e.to_string()),
                }
            })
        {
            a.emit(Event::Finish(Lane::Job(id, revision), "失败"));
            a.inflight.fetch_sub(1, SeqCst);
            failed(a, id, revision, &e.to_string());
        }
    }
    Ok(())
}

#[test]
fn clock_recovery_resumes_once_and_preserves_unrelated_errors() -> R<()> {
    let store = db::Store::open(":memory:".as_ref())?;
    let due = db::now() + 600;
    store.job("提醒", "校时测试", due, 0)?;
    let app = Arc::new(App::new(store, PathBuf::new(), mpsc::sync_channel(1).0));
    let mut events = conditions::events::Watcher::default();
    poll(&app, 0, &mut events, 1_501_923_605)?;
    assert!(app.live.lock().unwrap().flow.clock_paused);
    assert!(app.live.lock().unwrap().error.is_empty());
    app.error("其他错误");
    let sequence = app.live.lock().unwrap().flow.sequence;
    poll(&app, 1, &mut events, 1_704_067_199)?;
    assert_eq!(app.live.lock().unwrap().flow.sequence, sequence);
    assert!(app.db().inbox()?.is_empty());
    poll(&app, 2, &mut events, due)?;
    poll(&app, 3, &mut events, due + 1)?;
    assert!(!app.live.lock().unwrap().flow.clock_paused);
    assert_eq!(app.live.lock().unwrap().error, "其他错误");
    let inbox = app.db().inbox()?;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["count"], 1);
    Ok(())
}

fn follow_up(a: &App, now: i64) -> R<()> {
    let Ok(_guard) = a.dispatch.try_lock() else {
        return Ok(());
    };
    if a.sessions.busy() || a.inflight.load(SeqCst) > 0 {
        return Ok(());
    }
    {
        let live = a.live.lock().unwrap();
        if live.active
            || live.speaking
            || live.enrolling
            || live.flow.foreground.is_some()
            || !live.flow.jobs.is_empty()
        {
            return Ok(());
        }
    }
    let d = a.db();
    let cfg = d.setting()?;
    if cfg["proactive"] == true
        && behavior::outside_quiet_hours(&d, &cfg)?
        && terminal::host::summary(a).is_null()
        && terminal::summary(a).is_null()
        && d.follow_up(now)?
    {
        a.behavior.post(
            &d,
            "有一个目标等你跟进，请打开任务中心查看。",
            Priority::Update,
        )?;
    }
    Ok(())
}

fn sample_conditions(a: &App) -> R<Vec<String>> {
    if !a.db().monitoring()? {
        return Ok(Vec::new());
    }
    let telemetry = a.live.lock().unwrap().telemetry.clone();
    let sample = system::sensors::Readings::sample(&telemetry);
    a.db().evaluate_conditions(&sample)
}

fn job_label(a: &App, id: i64) -> String {
    a.db()
        .job_title(id)
        .map(|s| format!("《{s}》"))
        .unwrap_or_else(|_| "后台任务".into())
}

fn failed(a: &App, id: i64, revision: i64, reason: &str) {
    let saved = a.db().fail_run(id, revision, reason);
    match saved {
        Ok(true) => announce(
            a,
            &format!("{}执行失败，请查看任务详情", job_label(a, id)),
            Priority::Reminder,
        ),
        Ok(false) => (), // cancelled by the user
        Err(e) => a.error(format!("无法记录任务结果 · {e}")),
    }
}

fn execute(app: &Arc<App>, work: &db::Work) -> R<dialog::Reply> {
    app.db().start_work(work)?;
    let Some(action) = work.device else {
        return dialog::execute_job(app, work);
    };
    tools::devices::execute(app, action, tools::devices::Origin::Task(work)).map(|text| {
        dialog::Reply {
            text,
            outcome: db::JobOutcome::Complete,
        }
    })
}
