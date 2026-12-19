use super::*;
fn turn(root: PathBuf) -> R<Turn> {
    let store = db::Store::open(":memory:".as_ref())?;
    let chat = store.start("隔离测试", Some(Who::Owner))?;
    let app = Arc::new(App::new(store, root, mpsc::sync_channel(1).0));
    let rev = app.sessions.current();
    app.live.lock().unwrap().turn = rev;
    Ok(Turn {
        app,
        rev,
        who: Who::Owner,
        voice: true,
        chat,
        user_msg: None,
        job: 0,
        job_revision: 0,
        scheduled: false,
        start: db::now(),
    })
}

#[test]
fn predeclared_reads_cannot_extend_the_next_step_or_authorize_writes() -> R<()> {
    let t = turn(workspace::test_root("read-batch"))?;
    t.app
        .db()
        .patch(&json!({"tools":true,"files":true,"scripts":true,
        "voice_create":true,"voice_read":true,"host_review":true}))?;
    fs::write(t.app.files.join("one.txt"), "one")?;
    fs::write(t.app.files.join("two.txt"), "two")?;
    let mut actions = executor::Actions::default();
    let read = |name: &str| json!({"name":name});
    assert_eq!(
        actions.call(&t, 0, "read_file", read("one.txt"), true)?,
        "one"
    );
    assert!(actions
        .call(&t, 0, "list_files", json!({}), true)?
        .contains("two.txt"));
    for name in [
        "host_command",
        "request_script",
        "save_file",
        "volume",
        "job_history",
    ] {
        let receipt: V = serde_json::from_str(&actions.call(&t, 0, name, json!({}), true)?)?;
        assert_eq!(receipt["skipped"], true);
        assert_eq!(receipt["ok"], false);
    }
    assert_eq!(
        actions.call(&t, 0, "read_file", read("two.txt"), true)?,
        "two"
    );
    assert!(!actions.planner.allows("read_file"));
    assert!(!actions.planner.allows("list_files"));
    assert!(actions
        .call(&t, 1, "read_file", read("two.txt"), true)?
        .contains("skipped"));
    assert!(terminal::host::summary(&t.app).is_null());
    assert!(terminal::summary(&t.app).is_null());
    assert_eq!(
        t.app
            .db()
            .recent_tools(20)?
            .iter()
            .filter(|v| v["status"] == "已跳过")
            .count(),
        6
    );
    t.app.stop();
    assert!(actions.call(&t, 1, "save_file", json!({}), true).is_err());
    fs::remove_dir_all(&t.app.files)?;
    Ok(())
}

#[test]
fn cached_calls_consume_budget_without_repeating_effects() -> R<()> {
    let t = turn(PathBuf::new())?;
    let mut a = executor::Actions::default();
    for i in 0..24 {
        let r = a.call(
            &t,
            i / 3,
            "remember",
            json!({"text":"样例","explicit":true}),
            false,
        )?;
        assert_eq!(r, "已记住");
    }
    assert!(a
        .call(
            &t,
            8,
            "remember",
            json!({"text":"超额","explicit":true}),
            false
        )
        .is_err());
    assert_eq!(t.app.db().recent_tools(32)?.len(), 1);
    assert_eq!(t.app.db().memories()?[0]["rev"], 0);
    Ok(())
}

#[test]
fn unverified_memory_claim_is_not_spoken() -> R<()> {
    let t = turn(PathBuf::new())?;
    let mut delivery = output::Delivery::default();
    for part in ["[chat:cu", "rious]我已", "经记下来了。"] {
        delivery.push(&t, part, true, true, true)?;
    }
    assert_eq!(t.app.voice.queued_text(), "");
    assert_eq!(delivery.sent, 0);
    assert!(!output::memory_claim("你记住了吗？"));
    assert!(!output::memory_claim("我没有记住。"));
    Ok(())
}

#[test]
fn pure_chat_streams_but_an_uncommitted_action_does_not() -> R<()> {
    let t = turn(PathBuf::new())?;
    let mut action = output::Delivery::default();
    action.push(&t, "已为你调好。", false, true, true)?;
    assert_eq!(t.app.voice.queued_text(), "");
    assert_eq!(t.app.sessions.draft(), "");
    let mut story = output::Delivery::default();
    for part in [
        "[ch",
        "at][play",
        "ful:40]第一句。",
        "第二句。",
        "<｜｜DSML｜｜calls>",
    ] {
        story.push(&t, part, false, true, true)?;
    }
    assert_eq!(t.app.voice.queued_text(), "第一句。第二句。");
    assert_eq!(t.app.sessions.draft(), "第一句。第二句。");
    t.app.stop();
    assert!(story.push(&t, "迟到。", false, true, true).is_err());
    assert_eq!(t.app.voice.queued_text(), "");
    Ok(())
}
#[test]
fn failed_save_never_executes_the_unrelated_old_script() -> R<()> {
    let t = turn(workspace::test_root("script-binding"))?;
    t.app.db().patch(
        &json!({"tools":true,"files":true,"scripts":true,"voice_create":true,"voice_read":true}),
    )?;
    fs::write(t.app.files.join("old.py"), "print('old')")?;
    for auto in [false, true] {
        let mut actions = executor::Actions::default();
        let saved = actions.call(
            &t,
            0,
            "save_file",
            json!({"name":"old.py","content":"print(123)"}),
            auto,
        )?;
        assert!(saved.contains("未完成"));
        let refused = actions.call(&t, 1, "request_script", json!({"name":"old.py"}), auto)?;
        assert!(refused.contains("同名旧文件"));
        assert!(terminal::summary(&t.app).is_null());
    }
    t.app.db().patch(&json!({"voice_read":false}))?;
    let mut actions = executor::Actions::default();
    let req = json!({"name":"test.py"});
    assert!(actions
        .call(&t, 0, "request_script", req.clone(), false)?
        .contains("未授权"));
    actions.call(
        &t,
        1,
        "save_file",
        json!({"name":"test.py","content":"print(123)"}),
        false,
    )?;
    assert!(actions
        .call(&t, 2, "request_script", req, false)?
        .contains("尚未运行"));
    fs::remove_dir_all(&t.app.files)?;
    Ok(())
}

#[test]
fn reminder_claim_is_not_spoken_before_verification() -> R<()> {
    let t = turn(PathBuf::new())?;
    let mut delivery = output::Delivery::default();
    for part in ["[chat]已经设置好", "明早八点的提", "醒了。"] {
        delivery.push(&t, part, true, true, true)?;
    }
    assert_eq!(t.app.voice.queued_text(), "");
    assert_eq!(delivery.sent, 0);
    for text in [
        "提醒已经设置好了吗？",
        "我没有设置提醒。",
        "例如，已设置提醒。",
    ] {
        assert!(output::action_claim(text).is_none());
    }
    Ok(())
}

#[test]
fn effects_are_bound_to_their_actual_target() {
    use receipts::{Ledger, Receipt};
    use tools::registry::Effect::*;
    let mut log = Ledger::default();
    let a = json!({"name":"a.txt"});
    let b = json!({"name":"b.txt"});
    log.record(Receipt::from_result(
        "save_file",
        Write,
        &a,
        &Err("同名".into()),
        false,
        None,
    ));
    log.record(Receipt::from_result(
        "system_info",
        Query,
        &V::Null,
        &Ok("private".into()),
        false,
        None,
    ));
    assert_eq!(log.problem(true).unwrap().0, db::JobOutcome::Failed);
    log.record(Receipt::from_result(
        "save_file",
        Write,
        &b,
        &Ok("{}".into()),
        false,
        None,
    ));
    assert!(log.failed_write("a.txt"));
    let (outcome, text) = log.problem(true).unwrap();
    assert_eq!(outcome, db::JobOutcome::Partial);
    assert!(!text.contains("private"));
    log.record(Receipt::from_result(
        "update_file",
        Write,
        &a,
        &Ok("{}".into()),
        false,
        None,
    ));
    assert!(!log.failed_write("a.txt"));
    assert!(log.problem(true).is_none());
}

#[test]
fn wrong_plan_and_pending_approval_cannot_confirm_execution() {
    use receipts::{Ledger, Receipt};
    use tools::registry::Effect::*;
    let mut log = Ledger::default();
    let scheduled = json!({"kind":"定时执行","title":"检查","time":"08:00"});
    log.record(Receipt::from_result(
        "schedule",
        Plan,
        &V::Null,
        &Ok(scheduled.to_string()),
        false,
        None,
    ));
    assert!(log.verify_claim(Plan, "已设置提醒").contains("没有收到"));
    log.record(Receipt::from_result(
        "request_script",
        Script,
        &V::Null,
        &Ok("尚未运行".into()),
        false,
        None,
    ));
    assert!(log.verify_claim(Script, "已运行脚本").contains("待确认"));
    assert!(!log.has(Script, db::ToolState::Complete));
}
