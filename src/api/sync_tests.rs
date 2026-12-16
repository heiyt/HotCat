//! Exercise the same post-ASR submission, streamed reply and authenticated
//! state snapshot as the live UI. The model is a loopback SSE fixture.
use super::*;
use tiny_http::{Response, Server};

fn state(a: &Arc<App>) -> R<V> {
    request(a, json!({"op":"state"}))
}

struct Fixture {
    app: Arc<App>,
    server: Server,
}
impl Fixture {
    fn new() -> R<Self> {
        let server = Server::http("127.0.0.1:0")?;
        let store = db::Store::open(":memory:".as_ref())?;
        store.patch(&json!({"chat_key":"fixture","chat_url":format!("http://{}",server.server_addr()),"web":true}))?;
        let app = Arc::new(App::new(store, PathBuf::new(), mpsc::sync_channel(1).0));
        Ok(Self { app, server })
    }
    fn exchange(&self, who: Who, text: &str, reply: &str) -> R<V> {
        let a = &self.app;
        let origin = if who == Who::Admin {
            dialog::Origin::Text(Some(a.db().active()?))
        } else {
            dialog::Origin::Voice(a.chat_epoch.load(SeqCst))
        };
        dialog::submit(a, text, who, origin, false)?;
        let mut req = self
            .server
            .recv_timeout(Duration::from_secs(5))?
            .ok_or("缺少模型请求")?;
        let payload: V = serde_json::from_reader(req.as_reader())?;
        let s = state(a)?;
        assert_eq!(s["live"]["busy"], true);
        assert_eq!(
            s["messages"].as_array().unwrap().last().unwrap()["content"],
            text
        );
        let event = json!({"choices":[{"delta":{"content":reply}}]});
        req.respond(Response::from_string(format!(
            "data: {event}\n\ndata: [DONE]\n\n"
        )))?;
        for _ in 0..500 {
            if a.inflight.load(SeqCst) == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(a.inflight.load(SeqCst), 0);
        let s = state(a)?;
        assert_eq!(s["live"]["error"], "");
        assert_eq!(s["live"]["busy"], false);
        assert_eq!(s["live"]["draft"], "");
        assert_eq!(
            s["messages"].as_array().unwrap().last().unwrap()["content"],
            reply
        );
        Ok(payload)
    }
}

#[test]
fn incremental_snapshots_track_guest_changes_and_late_voice() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let rev = a.rev.load(SeqCst);
    a.stop();
    assert_eq!(dialog::submit_voice(a, "过期", Who::Owner, 0, rev)?, 0);
    let first = state(a)?;
    assert_eq!(first["messages"], json!([]));
    let delta = || request(a, json!({"op":"state","since":first["revision"]}));
    let lite = delta()?;
    assert_eq!(lite["unchanged"], true);
    assert!(lite.get("messages").is_none());
    assert!(lite.get("live").is_some());
    a.guest.lock().unwrap().clear();
    assert!(delta()?.get("messages").is_some());
    let second = state(a)?;
    a.db().remember("小猫")?;
    assert_eq!(
        request(a, json!({"op":"state","since":second["revision"]}))?["memories"][0]["text"],
        "小猫"
    );
    Ok(())
}

#[test]
fn malformed_voice_tool_output_is_never_spoken_or_executed() -> R<()> {
    let raw="<｜｜DSML｜｜calls>\n<｜｜DSML｜｜invoke name=\"volume\"><｜｜DSML｜｜parameter name=\"value\" string=\"false\">-1";
    for valid_retry in [true, false] {
        let f = Fixture::new()?;
        let a = &f.app;
        a.db().patch(&json!({"volume":true}))?;
        let chat = a.db().start("原问题", None)?;
        a.db().reply(chat, raw, None, None, &[])?;
        dialog::submit(
            a,
            "不要静音，调到最小",
            Who::Owner,
            dialog::Origin::Voice(0),
            false,
        )?;
        for step in 0..if valid_retry { 3 } else { 2 } {
            let mut req = f
                .server
                .recv_timeout(Duration::from_secs(4))?
                .ok_or("未发送请求")?;
            let q: V = serde_json::from_reader(req.as_reader())?;
            assert!(!q["messages"]
                .as_array()
                .unwrap()
                .iter()
                .skip(1)
                .any(|m| field(m, "content").contains("DSML")));
            assert!(!state(a)?["messages"].to_string().contains("DSML"));
            assert!(a.tts.queued_text().is_empty());
            let mut body = String::new();
            let mut emit =
                |d: V| body += &format!("data: {}\n\n", json!({"choices":[{"delta":d}]}));
            if step == 0 || !valid_retry {
                for c in raw.chars() {
                    emit(json!({"content":c.to_string()}))
                }
            } else if step == 1 {
                emit(json!({"content":"已经调好了。"}));
                emit(
                    json!({"tool_calls":[{"index":0,"id":"state","function":{"name":"system_info","arguments":"{}"}}]}),
                );
            } else {
                emit(json!({"content":"查询完成。"}))
            }
            body += "data: [DONE]\n\n";
            req.respond(Response::from_string(body))?;
        }
        for _ in 0..500 {
            if a.inflight.load(SeqCst) == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let s = state(a)?;
        assert_eq!(s["live"]["error"], "");
        assert_eq!(s["live"]["busy"], false);
        assert_eq!(
            s["recentTools"].as_array().unwrap().len(),
            usize::from(valid_retry)
        );
        let said = a.tts.queued_text();
        if valid_retry {
            assert_eq!(said, "查询完成。")
        } else {
            assert!(said.contains("没有执行"))
        }
        assert!(!s["messages"].to_string().contains("DSML"));
        assert_eq!(
            s["messages"].as_array().unwrap().last().unwrap()["content"],
            said
        );
    }
    Ok(())
}

#[test]
fn temporary_voice_interleaves_with_text_but_never_enters_history() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    a.db().patch(&json!({"save_guest_voice":false}))?;
    a.db().remember("私人偏好")?;
    let q = f.exchange(Who::Guest, "访客甲", "回复甲")?;
    assert!(!q.to_string().contains("私人偏好"));
    assert_eq!(state(a)?["active"], 0);
    let q = f.exchange(Who::Admin, "私人问题", "私人答案")?;
    assert!(!q.to_string().contains("访客甲"));
    let q = f.exchange(Who::Guest, "访客乙", "回复乙")?;
    assert!(!q.to_string().contains("私人"));
    let s = state(a)?;
    assert_eq!(s["messages"].as_array().unwrap().len(), 6);
    assert_eq!(s["messages"][0]["temporary"], true);
    assert_eq!(s["messages"][2]["content"], "私人问题");
    assert_eq!(s["messages"][4]["voice"], "访客");
    a.guest.lock().unwrap().clear();
    let s = state(a)?;
    assert_eq!(s["messages"].as_array().unwrap().len(), 2);
    assert_eq!(s["messages"][0]["content"], "私人问题");
    Ok(())
}

#[test]
fn saving_voice_changes_visibility_without_elevating_permissions() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    assert_eq!(state(a)?["settings"]["save_guest_voice"], true);
    f.exchange(Who::Admin, "文字提问", "文字回答")?;
    let q = f.exchange(Who::Owner, "主人提问", "主人回答")?;
    assert_eq!(q["messages"][1]["content"], "文字提问");
    let q = f.exchange(Who::Guest, "访客提问", "访客回答")?;
    assert_eq!(q["messages"].as_array().unwrap().len(), 2);
    assert_eq!(q["tools"].as_array().unwrap().len(), 1);
    assert_eq!(q["tools"][0]["function"]["name"], "goodbye");
    let q = f.exchange(Who::Guest, "再问", "再答")?;
    assert_eq!(q["messages"][2]["content"], "访客回答");
    let q = f.exchange(Who::Unknown, "短句", "未确认回答")?;
    assert_eq!(q["messages"].as_array().unwrap().len(), 2);
    a.guest.lock().unwrap().clear();
    let q = f.exchange(Who::Admin, "文字跟进", "结束")?;
    assert_eq!(q["messages"][4]["content"], "主人回答");
    assert_eq!(q["messages"].as_array().unwrap().len(), 6);
    assert!(q["messages"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m.get("voice").is_none() && m.get("id").is_none()));
    let s = state(a)?;
    assert_eq!(s["chats"].as_array().unwrap().len(), 1);
    assert_eq!(s["messages"].as_array().unwrap().len(), 12);
    assert_eq!(s["messages"][3]["voice"], "主人");
    assert_eq!(s["messages"][5]["voice"], "访客");
    assert_eq!(s["messages"][8]["voice"], "未确认");
    assert!(s["messages"][8].get("temporary").is_none());
    request(a, json!({"op":"delete_chat","id":s["active"]}))?;
    assert_eq!(
        a.db()
            .0
            .query_row("SELECT count(*) FROM msg_voice", [], |r| r.get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn new_chat_drops_temporary_and_late_asr_including_when_no_chat_existed() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    a.db().patch(&json!({"save_guest_voice":false}))?;
    let old = a.chat_epoch.load(SeqCst);
    f.exchange(Who::Guest, "临时", "回复")?;
    request(a, json!({"op":"select","id":0}))?;
    dialog::submit(a, "迟到", Who::Owner, dialog::Origin::Voice(old), false)?;
    assert_eq!(a.inflight.load(SeqCst), 0);
    let s = state(a)?;
    assert_eq!(s["messages"], json!([]));
    assert_eq!(s["active"], 0);
    Ok(())
}

#[test]
fn deleting_another_chat_preserves_order_and_stale_clients_cannot_send() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    a.db().patch(&json!({"save_guest_voice":false}))?;
    f.exchange(Who::Admin, "话题甲", "甲回复")?;
    let first = a.db().active()?;
    request(a, json!({"op":"select","id":0}))?;
    f.exchange(Who::Admin, "话题乙", "乙回复")?;
    let second = a.db().active()?;
    request(a, json!({"op":"select","id":first}))?;
    f.exchange(Who::Guest, "临时问题", "临时回复")?;
    for op in ["chat", "task"] {
        assert!(request(a, json!({"op":op,"active":second,"text":"旧页面"})).is_err());
    }
    request(a, json!({"op":"delete_chat","id":second}))?;
    f.exchange(Who::Admin, "新文字", "结束")?;
    let s = state(a)?;
    assert_eq!(s["messages"][2]["content"], "临时问题");
    assert_eq!(s["messages"][3]["content"], "临时回复");
    assert_eq!(s["messages"][4]["content"], "新文字");
    assert_eq!(s["jobs"], json!([]));
    Ok(())
}

#[test]
fn entering_voice_preserves_calls_and_stored_guest_turns() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let rev = a.rev.load(SeqCst);
    let epoch = a.settings.load(SeqCst);
    request(a, json!({"op":"voice_enter"}))?;
    assert_eq!(a.db().setting()?["voice"], true);
    assert_eq!(a.rev.load(SeqCst), rev);
    a.live.lock().unwrap().active = true;
    f.exchange(Who::Guest, "访客第一句", "第一句的回复")?;
    request(a, json!({"op":"voice_enter"}))?;
    assert_eq!(a.settings.load(SeqCst), epoch + 1);
    assert!(a.live.lock().unwrap().active);
    let chat = a.db().active()?;
    request(a, json!({"op":"select","id":0}))?;
    request(a, json!({"op":"select","id":chat}))?;
    let s = state(a)?;
    for i in 0..2 {
        assert_eq!(s["messages"][i]["voice"], "访客");
        assert!(s["messages"][i].get("temporary").is_none());
    }
    assert!(a.db().history(chat, 24)?.is_empty());
    Ok(())
}

#[test]
fn natural_task_requests_from_owner_voice_and_text_are_distinct_from_reminders() -> R<()> {
    for (who, name, args, kind) in [
        (
            Who::Owner,
            "schedule",
            json!({"kind":"定时执行","when":"+120","period":86400,"text":"查询设备状态","readout":true}),
            "定时执行",
        ),
        (
            Who::Admin,
            "background",
            json!({"text":"整理资料"}),
            "后台任务",
        ),
        (
            Who::Owner,
            "condition",
            json!({"metric":"memory","comparison":"gte","op":"notify","text":"内存告警","threshold":80}),
            "条件触发",
        ),
        (
            Who::Admin,
            "device_schedule",
            json!({"text":"查询设备","when":"+120","period":0,"op":"status"}),
            "定时执行",
        ),
        (
            Who::Owner,
            "condition",
            json!({"metric":"cpu","comparison":"gte","op":"notify","threshold":70,"text":"CPU 温度较高"}),
            "条件触发",
        ),
        (
            Who::Admin,
            "condition",
            json!({"metric":"board_online","comparison":"event","op":"model","threshold":0,"text":"给我汇总恢复后的状态"}),
            "条件触发",
        ),
        (
            Who::Admin,
            "schedule",
            json!({"kind":"提醒","text":"喝水","when":"+300","period":0,"readout":false}),
            "提醒",
        ),
    ] {
        let f = Fixture::new()?;
        let a = &f.app;
        let origin = if who == Who::Owner {
            dialog::Origin::Voice(0)
        } else {
            dialog::Origin::Text(Some(0))
        };
        dialog::submit(a, "请安排这件事", who, origin, false)?;
        let mut first = f
            .server
            .recv_timeout(Duration::from_secs(4))?
            .ok_or("未请求模型")?;
        let q: V = serde_json::from_reader(first.as_reader())?;
        for n in [
            "background",
            "schedule",
            "condition",
            "device_schedule",
            "jobs",
            "pause_job",
            "resume_job",
        ] {
            assert!(q["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == n));
        }
        let event = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"type":"function","id":"op","function":{"name":name,"arguments":args.to_string()}}]}}]});
        first.respond(Response::from_string(format!(
            "data: {event}\n\ndata: [DONE]\n\n"
        )))?;
        let mut second = f
            .server
            .recv_timeout(Duration::from_secs(4))?
            .ok_or("未获得回执")?;
        let q: V = serde_json::from_reader(second.as_reader())?;
        let receipt: V = serde_json::from_str(field(
            q["messages"].as_array().unwrap().last().unwrap(),
            "content",
        ))?;
        assert_eq!(receipt["kind"], kind);
        if name == "condition" {
            assert_eq!(receipt["time"], "满足条件时");
            assert_eq!(receipt["run_model"], args["op"] == "model");
        }
        let event = json!({"choices":[{"delta":{"content":"已安排"}}]});
        second.respond(Response::from_string(format!(
            "data: {event}\n\ndata: [DONE]\n\n"
        )))?;
        for _ in 0..500 {
            if a.inflight.load(SeqCst) == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let s = state(a)?;
        assert_eq!(s["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(s["jobs"][0]["kind"], kind);
        assert_eq!(s["jobs"][0]["chat"], s["active"]);
        assert_eq!(
            s["jobs"][0]["origin"],
            if who == Who::Owner { "voice" } else { "text" }
        );
        assert_eq!(s["messages"].as_array().unwrap().len(), 2);
        assert_eq!(s["live"]["error"], "");
    }
    Ok(())
}
#[test]
fn voice_creates_without_overwriting_or_reading() -> R<()> {
    let mut f = Fixture::new()?;
    let root =
        std::env::temp_dir().join(format!("hotcat-owner-{}-{}", std::process::id(), db::now()));
    fs::create_dir(&root)?;
    Arc::get_mut(&mut f.app).unwrap().files = root.clone();
    let a = &f.app;
    a.db()
        .patch(&json!({"files":true,"edit":true,"voice_create":true}))?;
    let call = |who, n: &str, body: &str| {
        tools::execute(
            a,
            who,
            true,
            n,
            &json!({"name":"note.txt","content":body}),
            db::now(),
            0,
        )
    };
    assert!(call(Who::Guest, "save_file", "guest").is_err());
    call(Who::Owner, "save_file", "原文")?;
    for op in [
        "save_file",
        "read_file",
        "list_files",
        "update_file",
        "trash_file",
        "rename_file",
    ] {
        assert!(call(Who::Owner, op, "覆盖").is_err());
    }
    a.db().patch(&json!({"voice_read":true}))?;
    assert_eq!(call(Who::Owner, "read_file", "")?, "原文");
    assert!(call(Who::Guest, "read_file", "").is_err());
    assert!(call(Who::Owner, "trash_file", "").is_err());
    a.db().patch(&json!({"voice_create":false}))?;
    assert!(call(Who::Owner, "read_file", "").is_err());
    assert_eq!(fs::read_to_string(root.join("note.txt"))?, "原文");
    fs::remove_file(root.join("note.txt"))?;
    fs::remove_dir(root.join(".staging"))?;
    fs::remove_dir(root)?;
    Ok(())
}
#[test]
fn realtime_always_keeps_turns_out_of_private_history() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let cfg = json!({"engine":"seeduplex","seed_key":"fake-secret","seed_voice":voice::realtime::VOICES[2].0,"save_guest_voice":true});
    request(a, json!({"op":"settings","value":cfg}))?;
    let epoch = a.chat_epoch.load(SeqCst);
    dialog::record_guest(a, epoch, "安排系统操作", "[happy:40]这是访客通话")?;
    let st = state(a)?;
    assert!(request(a, json!({"op":"enroll","consent":true})).is_err());
    assert_eq!(st["settings"]["seed_key"], true);
    assert!(!st.to_string().contains("fake-secret"));
    assert_eq!(st["messages"][0]["voice"], "访客");
    assert_eq!(st["messages"][1]["content"], "这是访客通话");
    assert!(st["jobs"].as_array().unwrap().is_empty());
    assert!(a
        .db()
        .history(st["active"].as_i64().unwrap(), 24)?
        .is_empty());
    request(
        a,
        json!({"op":"settings","value":{"save_guest_voice":false}}),
    )?;
    dialog::record_guest(a, epoch, "过期", "不应出现")?;
    dialog::record_guest(a, a.chat_epoch.load(SeqCst), "只在内存", "临时")?;
    let st = state(a)?;
    assert_eq!(st["messages"].as_array().unwrap().len(), 4);
    assert_eq!(st["messages"][3]["temporary"], true);
    a.guest.lock().unwrap().clear();
    assert_eq!(state(a)?["messages"].as_array().unwrap().len(), 2);
    request(a, json!({"op":"settings","value":{"engine":"classic"}}))?;
    let cfg = a.db().setting()?;
    assert_eq!(cfg["chat_key"], "fixture");
    assert_eq!(cfg["seed_key"], "fake-secret");
    assert!(a
        .db()
        .patch(&json!({"engine":"seeduplex","seed_key":""}))
        .is_err());
    Ok(())
}

#[test]
fn console_replies_belong_to_the_requested_turn() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    f.exchange(Who::Admin, "控制台问题", "本轮回复")?;
    let turn = a.live.lock().unwrap().turn;
    let chat = a.db().active()?;
    a.db().reply(chat, "无关的任务结果", None, None, &[])?;
    assert_eq!(
        request(a, json!({"op":"chat_result","turn":turn}))?["text"],
        "本轮回复"
    );
    request(a, json!({"op":"select","id":0}))?;
    assert!(request(a, json!({"op":"chat_result","turn":turn})).is_err());
    Ok(())
}

#[test]
fn scripts_require_a_fresh_matching_review_and_authorized_identity() -> R<()> {
    let mut f = Fixture::new()?;
    let root = std::env::temp_dir().join(format!(
        "hotcat-approval-{}-{}",
        std::process::id(),
        db::now()
    ));
    fs::create_dir(&root)?;
    Arc::get_mut(&mut f.app).unwrap().files = root.clone();
    let a = &f.app;
    let chat = a.db().start("测试", None)?;
    let cfg = a.db().setting()?;
    assert_eq!(cfg["terminal"], false);
    assert_eq!(cfg["scripts"], false);
    assert!(terminal::query("disk;pwd").is_err());
    assert!(terminal::request(a, chat, Who::Admin, "check.py").is_err());
    a.db()
        .patch(&json!({"tools":true,"files":true,"scripts":true,"terminal":true}))?;
    let cfg = a.db().setting()?;
    for who in [Who::Unknown, Who::Guest] {
        assert!(!tools::catalog(&cfg, who, true).iter().any(|t| matches!(
            field(&t["function"], "name"),
            "terminal_query" | "request_script" | "script_status"
        )));
    }
    assert!(!terminal::enabled(&cfg, Who::Owner));
    a.db().patch(&json!({"voice_create":true}))?;
    let path = root.join("check.py");
    fs::write(&path, "print(123)")?;
    let ask = || terminal::request(a, chat, Who::Owner, "check.py");
    let preview = || terminal::local(a, &json!({"op":"script_preview"}));
    let claim = |p: &V| {
        terminal::local(
            a,
            &json!({"op":"script_claim","digest":p["digest"],"ticket":p["ticket"]}),
        )
    };
    assert!(terminal::request(a, chat, Who::Owner, "../check.py").is_err());
    assert!(ask()?.contains("尚未运行"));
    assert!(ask().is_err());
    let first = preview()?;
    assert!(!state(a)?.to_string().contains("print(123)"));
    fs::write(&path, "print(456)")?;
    assert!(claim(&first).is_err());
    ask()?;
    let second = preview()?;
    assert!(claim(&first).is_err());
    assert!(claim(&second).is_ok());
    assert!(claim(&second).is_err());
    terminal::local(
        a,
        &json!({"op":"script_done","ticket":second["ticket"],"success":true}),
    )?;
    ask()?;
    let third = preview()?;
    request(a, json!({"op":"settings","value":{"scripts":false}}))?;
    assert!(claim(&third).is_err());
    fs::remove_file(path)?;
    fs::remove_dir(root)?;
    Ok(())
}

#[test]
fn owner_only_may_speak_the_current_approval() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let mut cfg = a.db().setting()?;
    for key in ["files", "voice", "scripts", "host_review"] {
        cfg[key] = json!(true)
    }
    cfg["identity"] = json!("identify");
    a.db().save(&cfg)?;
    let chat = a.db().start("test", None)?;
    let other = a.clone();
    let worker = thread::spawn(move || {
        terminal::host::ask(
            &other,
            chat,
            Who::Admin,
            "printf ok",
            other.rev.load(SeqCst),
        )
    });
    for _ in 0..100 {
        if !terminal::host::summary(a).is_null() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let pending = terminal::host::summary(a);
    assert_eq!(field(&pending, "code").len(), 6);
    let spoken = format!("确认执行{}", field(&pending, "code"));
    for who in [Who::Guest, Who::Unknown] {
        assert!(terminal::host::voice(a, who, &spoken));
        assert_eq!(terminal::host::summary(a), pending);
    }
    assert!(terminal::host::voice(a, Who::Owner, "好的"));
    assert_eq!(terminal::host::summary(a), pending);
    assert!(terminal::host::voice(a, Who::Owner, "取消执行"));
    assert!(worker.join().unwrap().is_err());
    assert!(!terminal::host::voice(a, Who::Owner, &spoken));
    Ok(())
}

// Shared voice fixtures at the boundary immediately after recognition.
fn answer(f: &Fixture, delta: V) -> R<V> {
    let mut req = f
        .server
        .recv_timeout(Duration::from_secs(12))?
        .ok_or("模型未继续")?;
    let body: V = serde_json::from_reader(req.as_reader())?;
    let packet = json!({"choices":[{"delta":delta}]});
    req.respond(Response::from_string(format!(
        "data: {packet}\n\ndata: [DONE]\n\n"
    )))?;
    Ok(body)
}
fn submit(f: &Fixture, text: &str) -> R<()> {
    let a = &f.app;
    let rev = dialog::submit_voice(
        a,
        text,
        Who::Owner,
        a.chat_epoch.load(SeqCst),
        a.rev.load(SeqCst),
    )?;
    assert_ne!(rev, 0);
    Ok(())
}
fn done(f: &Fixture) -> R<V> {
    let a = &f.app;
    for _ in 0..500 {
        if a.inflight.load(SeqCst) == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let s = state(a)?;
    assert_eq!(s["live"]["busy"], false);
    assert_eq!(s["live"]["error"], "");
    Ok(s["messages"].as_array().unwrap().last().unwrap().clone())
}
fn script_fixture() -> R<Fixture> {
    let f = Fixture::new()?;
    f.app.db().patch(
        &json!({"tools":true,"scripts":true,"files":true,"host_review":true,
        "script_mode":"auto","voice_create":true,"voice_read":true}),
    )?;
    Ok(f)
}
fn call(n: &str, args: V) -> V {
    json!({"tool_calls":[{"index":0,"id":n,"type":"function","function":{"name":n,"arguments":args.to_string()}}]})
}

#[path = "command_tests.rs"]
mod command_tests;
#[path = "drawing_tests.rs"]
mod drawing_tests;
