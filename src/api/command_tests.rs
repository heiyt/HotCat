use super::*;

fn pending(a: &App) -> R<V> {
    for _ in 0..300 {
        let view = terminal::host::summary(a);
        if !view.is_null() {
            return Ok(view);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("未出现主机命令确认".into())
}

#[test]
fn an_answered_challenge_can_still_be_revoked_before_launch() -> R<()> {
    let mut f = script_fixture()?;
    let root = workspace::test_root("approval-race");
    Arc::get_mut(&mut f.app).unwrap().files = root.clone();
    let a = &f.app;
    let chat = a.db().start("test", None)?;
    let other = a.clone();
    let worker = thread::spawn(move || {
        terminal::host::run(
            &other,
            chat,
            Who::Admin,
            "true",
            other.sessions.current(),
            None,
        )
        .kind
    });
    let mut view = pending(a)?;
    // Keep the child launch behind dispatch until both events occurred.
    {
        let _guard = a.dispatch.lock().unwrap();
        view["allow"] = json!(true);
        terminal::host::decide(a, &view)?;
        a.access.revoke(false, false, true);
    }
    assert_eq!(worker.join().unwrap(), terminal::host::Kind::Cancelled);
    assert!(terminal::host::summary(a).is_null());
    fs::remove_dir(root)?;
    Ok(())
}

#[test]
#[ignore = "Runs two harmless shell commands under a non-root Linux account with setpriv."]
fn owner_must_confirm_correction_and_only_hears_the_repaired_summary() -> R<()> {
    let mut f = script_fixture()?;
    let root = workspace::test_root("voice-command");
    Arc::get_mut(&mut f.app).unwrap().files = root.clone();
    let a = &f.app;
    let mut cfg = a.db().setting()?;
    cfg["voice"] = json!(true);
    cfg["identity"] = json!("identify");
    a.db().save(&cfg)?;
    submit(&f, "请在临时工作区检查测试文件")?;
    answer(
        &f,
        call("host_command", json!({"command":"test -f missing.txt"})),
    )?;
    let first = pending(a)?;
    let confirm = |v: &V| format!("确认执行{}", field(v, "code"));
    assert!(terminal::host::voice(a, Who::Owner, &confirm(&first)));
    let fix = answer(&f, call("host_command", json!({"command":"test -d ."})))?;
    let tools = fix["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["function"]["name"], "host_command");
    let next = pending(a)?;
    assert_ne!(first["ticket"], next["ticket"]);
    assert!(next["correction"].as_str().unwrap().contains("退出码"));
    assert!(terminal::host::voice(a, Who::Guest, &confirm(&next)));
    assert_eq!(terminal::host::summary(a), next);
    assert!(a.live.lock().unwrap().error.contains("等待主人"));
    assert!(terminal::host::voice(a, Who::Owner, &confirm(&next)));
    let summary = answer(&f, json!({"content":"不应播报。<tool_call>"}))?;
    assert!(summary.get("tools").is_none());
    let clean = "工作目录存在。";
    let retry = answer(&f, json!({"content":clean}))?;
    assert!(retry.get("tools").is_none());
    assert_eq!(done(&f)?["content"], clean);
    let spoken = a.voice.queued_text();
    assert!(!spoken.contains("不应播报") && !spoken.contains("tool_call"));
    assert_eq!(spoken.matches(clean).count(), 1);
    let rows = a.db().recent_tools(4)?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["status"], "完成");
    assert_eq!(rows[1]["status"], "失败");
    assert!(rows[0]["userMsg"].is_i64());
    assert_eq!(rows[0]["userMsg"], rows[1]["userMsg"]);
    fs::remove_dir(root)?;
    Ok(())
}

#[test]
fn partial_voice_batch_keeps_the_summary_and_reports_the_skipped_step() -> R<()> {
    let mut f = script_fixture()?;
    let root = workspace::test_root("partial-voice");
    Arc::get_mut(&mut f.app).unwrap().files = root.clone();
    fs::write(root.join("a.txt"), "A")?;
    submit(&f, "读取文件并保存")?;
    let mut delta = call("read_file", json!({"name":"a.txt"}));
    let mut save =
        call("save_file", json!({"name":"b.txt","content":"B"}))["tool_calls"][0].clone();
    save["index"] = json!(1);
    delta["tool_calls"].as_array_mut().unwrap().push(save);
    answer(&f, delta)?;
    let q = answer(&f, json!({"content":"[chat]文件内容是 A。"}))?;
    assert!(q.get("tools").is_none());
    let msg = done(&f)?;
    let text = field(&msg, "content");
    assert!(text.contains("文件内容是 A") && text.contains("未执行"));
    assert_eq!(text, f.app.voice.queued_text());
    assert!(!root.join("b.txt").exists());
    assert!(terminal::host::summary(&f.app).is_null());
    assert_eq!(f.app.db().recent_tools(2)?[0]["status"], "已跳过");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn broken_arguments_can_be_followed_by_a_plain_explanation() -> R<()> {
    let f = script_fixture()?;
    submit(&f, "检查测试命令")?;
    let mut bad = call("host_command", json!({}));
    bad["tool_calls"][0]["function"]["arguments"] = json!("{");
    answer(&f, bad)?;
    let explanation = "缺少文件名，我还没运行命令。";
    answer(&f, json!({"content":explanation}))?;
    assert_eq!(done(&f)?["content"], explanation);
    assert!(f.app.db().recent_tools(4)?.is_empty());
    assert_eq!(f.app.voice.queued_text(), explanation);
    Ok(())
}
