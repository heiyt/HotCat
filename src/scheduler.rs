//! Local timers and sensor checks never wait for an LLM. At most two background
//! workers run concurrently; foreground turns retain their own cancellation state.
use super::*;

pub fn spawn(app: Arc<App>) {
    thread::spawn(move || {
        let mut tick = 0u64;
        let mut events = conditions::events::Watcher::default();
        while !app.stop_service.load(SeqCst) {
            if let Err(e) = poll(&app, tick, &mut events) {
                app.error(format!("任务调度异常 · {e}"));
            }
            tick = tick.wrapping_add(1);
            thread::sleep(Duration::from_secs(1));
        }
    });
}

fn poll(a: &Arc<App>, tick: u64, events: &mut conditions::events::Watcher) -> R<()> {
    let now = db::now();
    if now < 1_704_067_200 {
        return Err("设备时间异常，请先同步系统时间".into());
    }
    let due = a.db().due(now)?;
    if !due.is_empty() {
        a.notice(&format!("提醒，{}", due.join("。")));
    }
    // A broken event source must not block unrelated timers and reminders.
    match events.poll(a) {
        Ok(lines) if !lines.is_empty() => a.notice(&lines.join("。")),
        Err(e) => a.error(format!("事件采集失败 · {e}")),
        _ => (),
    }
    if tick.is_multiple_of(10) {
        match sample_conditions(a) {
            Ok(lines) if !lines.is_empty() => a.notice(&lines.join("。")),
            Err(e) => a.error(format!("条件采集失败 · {e}")),
            _ => (),
        }
    }
    if a.inflight.load(SeqCst) >= 3 {
        return Ok(());
    }
    let next = a.db().claim(now)?;
    if let Some(work) = next {
        let id = work.id;
        a.inflight.fetch_add(1, SeqCst);
        let app = a.clone();
        if let Err(e) = thread::Builder::new()
            .name(format!("task-{id}"))
            .spawn(move || {
                let res = execute(&app, &work);
                app.inflight.fetch_sub(1, SeqCst);
                let title = job_label(&app, id);
                match res {
                    Ok(text) if work.readout => app.notice(&format!(
                        "{title}，{}",
                        text.chars().take(300).collect::<String>()
                    )),
                    Ok(_) if !work.output_name.is_empty() => {
                        app.notice(&format!("{title}已保存到工作区"))
                    }
                    Ok(_) => app.notice(&format!("{title}已完成")),
                    Err(e) => failed(&app, id, &e.to_string()),
                }
            })
        {
            a.inflight.fetch_sub(1, SeqCst);
            failed(a, id, &e.to_string());
        }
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

fn failed(a: &App, id: i64, reason: &str) {
    let saved = a.db().finish_job(id, false, reason, db::now());
    match saved {
        Ok(true) => a.notice(&format!("{}执行失败，请查看任务详情", job_label(a, id))),
        Ok(false) => (), // cancelled by the user
        Err(e) => a.error(format!("无法记录任务结果 · {e}")),
    }
}

fn execute(app: &Arc<App>, work: &db::Work) -> R<String> {
    let Some(action) = work.device else {
        return dialog::execute_job(app, work);
    };
    // Reserve the irreversible step under the DB lock, then release it before OS I/O.
    let (cfg, receipt) = {
        let d = app.db();
        let cfg = d.begin_device(work.id)?;
        work.check_source(&cfg)?;
        action.validate(&cfg)?;
        let tool = match action {
            system::Action::Status => "system_info",
            system::Action::Volume { .. } => "volume",
            system::Action::Mute => "mute",
            system::Action::Unmute => "unmute",
            system::Action::Brightness { .. } => "brightness",
        };
        let actor = if work.owner_voice {
            Who::Owner
        } else {
            Who::Admin
        };
        (cfg, d.begin_tool(work.chat, work.id, actor, tool)?)
    };
    let outcome = action.run(&cfg);
    let d = app.db();
    d.finish_tool(receipt, outcome.is_ok())?;
    let result = outcome?;
    let tx = d.0.unchecked_transaction()?;
    if !d.finish_job(work.id, true, &result, db::now())? {
        return Err("设备动作已经执行，请核对结果".into());
    }
    if work.chat > 0
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chats WHERE id=?)",
            [work.chat],
            |r| r.get::<_, bool>(0),
        )?
    {
        let title = d.job_title(work.id)?;
        d.write_reply(
            work.chat,
            &format!("《{title}》 · {result}"),
            None,
            None,
            &[],
        )?;
    }
    tx.commit()?;
    Ok(result)
}
