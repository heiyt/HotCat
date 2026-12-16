use super::*;
fn turn(root: PathBuf) -> R<Turn> {
    let store = db::Store::open(":memory:".as_ref())?;
    let chat = store.start("隔离测试", Some(Who::Owner))?;
    let app = Arc::new(App::new(store, root, mpsc::sync_channel(1).0));
    let rev = app.rev.load(SeqCst);
    app.live.lock().unwrap().turn = rev;
    Ok(Turn {
        app,
        rev,
        who: Who::Owner,
        voice: true,
        chat,
        user_msg: None,
        job: 0,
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
    assert!(!actions.allows("read_file"));
    assert!(!actions.allows("list_files"));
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
fn pure_chat_streams_but_an_uncommitted_action_does_not() -> R<()> {
    let t = turn(PathBuf::new())?;
    let mut action = output::Delivery::default();
    action.push(&t, "已为你调好。", false, true, true)?;
    assert_eq!(t.app.tts.queued_text(), "");
    assert_eq!(t.app.live.lock().unwrap().draft, "");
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
    assert_eq!(t.app.tts.queued_text(), "第一句。第二句。");
    assert_eq!(t.app.live.lock().unwrap().draft, "第一句。第二句。");
    t.app.stop();
    assert!(story.push(&t, "迟到。", false, true, true).is_err());
    assert_eq!(t.app.tts.queued_text(), "");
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
