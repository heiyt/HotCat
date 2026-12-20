//! Exercise the same post-ASR submission, streamed reply and authenticated
//! state snapshot as the live UI. The model is a loopback SSE fixture.
use super::*;
use tiny_http::{Response, Server};

fn state(a: &Arc<App>) -> R<V> {
    request(a, json!({"op":"state"}))
}

#[test]
fn audio_retry_only_while_waiting_without_a_driver_block() -> R<()> {
    let store = db::Store::open(":memory:".as_ref())?;
    store.patch(&json!({"voice":true}))?;
    let (tx, rx) = mpsc::sync_channel(2);
    let app = Arc::new(App::new(store, PathBuf::new(), tx));
    let retry = || request(&app, json!({"op":"retry_audio"}));
    let wait = |driver_wait| {
        app.emit(Event::AudioRetry {
            delay: Duration::from_secs(4),
            driver_wait,
        })
    };
    assert!(retry().is_err());
    app.emit(Event::AudioReset("等待中".into()));
    wait(true);
    assert!(request(&app, json!({"op":"call"})).is_err());
    assert!(retry().is_err());
    assert!(rx.try_recv().is_err());
    wait(false);
    retry()?;
    assert!(
        matches!(rx.try_recv(), Ok(voice::Control::Retry(epoch)) if epoch == app.voice.epoch())
    );
    assert!(retry().is_err());
    wait(false);
    request(&app, json!({"op":"settings","value":{"voice":false}}))?;
    assert!(retry().is_err());
    Ok(())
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
        self.exchange_checked(who, text, reply, reply)
    }
    fn exchange_checked(&self, who: Who, text: &str, reply: &str, expected: &str) -> R<V> {
        let a = &self.app;
        let origin = if who == Who::Admin {
            dialog::Origin::Text(Some(a.db().active()?))
        } else {
            dialog::Origin::Voice(a.sessions.epoch())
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
            expected
        );
        Ok(payload)
    }
}

#[test]
fn personal_context_reaches_owner_voice_but_does_not_cross_a_guest_turn() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    a.db().add_goal("航模测试", "检查尾翼", 3600, "")?;
    a.db().patch(&json!({"reply_style":"gentle"}))?;
    f.exchange_checked(Who::Admin, "你好", "[happy:80]你好呀", "你好呀")?;
    let owner = f.exchange_checked(Who::Owner, "航模测试", "[happy:70]好的", "好的")?;
    let prompt = field(&owner["messages"][0], "content");
    for text in ["检查尾翼", "表达倾向为 happy", "语气温和"] {
        assert!(prompt.contains(text));
    }
    let guest = f.exchange(Who::Guest, "航模测试", "访客答复")?;
    let prompt = field(&guest["messages"][0], "content");
    for text in ["检查尾翼", "表达倾向为", "语气温和"] {
        assert!(!prompt.contains(text));
    }
    assert!(state(a)?["live"]["tone"].is_null());
    let next = f.exchange(Who::Owner, "继续", "好的")?;
    assert!(!field(&next["messages"][0], "content").contains("表达倾向为"));
    Ok(())
}

#[test]
fn incremental_snapshots_track_guest_changes_and_late_voice() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let rev = a.sessions.current();
    a.stop();
    assert_eq!(dialog::submit_voice(a, "过期", Who::Owner, 0, rev)?, 0);
    let first = state(a)?;
    assert_eq!(first["messages"], json!([]));
    let delta = || request(a, json!({"op":"state","since":first["revision"]}));
    let lite = delta()?;
    assert_eq!(lite["unchanged"], true);
    assert!(lite.get("messages").is_none());
    assert!(lite["live"]["clock"]["local"].is_string());
    assert!(lite["live"]["clock"].get("synchronized").is_some());
    a.emit(Event::ClockPaused(true));
    assert_eq!(delta()?["live"]["flow"]["clock_paused"], true);
    a.emit(Event::ClockPaused(false));
    assert_eq!(delta()?["live"]["flow"]["clock_paused"], false);
    a.sessions.clear_guest();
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
            assert!(a.voice.queued_text().is_empty());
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
        let said = a.voice.queued_text();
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
    a.sessions.clear_guest();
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
    let q = f.exchange(identity::short_voice(), "短句", "短句回答")?;
    assert_eq!(q["messages"].as_array().unwrap().len(), 6);
    assert_eq!(q["messages"][4]["content"], "再答");
    assert!(!q["messages"].to_string().contains("主人回答"));
    assert!(!q["messages"].to_string().contains("文字回答"));
    a.sessions.clear_guest();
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
    assert_eq!(s["messages"][8]["voice"], "访客");
    assert_eq!(s["messages"][9]["voice"], "访客");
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
fn alternating_owner_voice_and_text_share_only_the_selected_chat() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    a.db().patch(&json!({"tools":false,"auto_memory":false}))?;
    f.exchange(Who::Owner, "项目代号", "月桂")?;
    let first = a.db().active()?;
    let q = f.exchange(Who::Admin, "选颜色", "绿色")?;
    assert_eq!(q["messages"][2]["content"], "月桂");
    let guest = f.exchange(identity::short_voice(), "短问", "另一个答案")?;
    assert_eq!(guest["messages"].as_array().unwrap().len(), 2);
    assert_eq!(state(a)?["live"]["who"], "访客");
    // Old transcripts are displayed as guests without rewriting their source.
    a.db()
        .0
        .execute("UPDATE msg_voice SET speaker='未确认' WHERE private=0", [])?;
    let history = state(a)?;
    assert_eq!(history["messages"][4]["voice"], "访客");
    assert_eq!(history["messages"][5]["voice"], "访客");
    request(a, json!({"op":"select","id":0}))?;
    let other = f.exchange(Who::Admin, "不同聊天", "其他项目")?;
    assert_eq!(other["messages"].as_array().unwrap().len(), 2);
    request(a, json!({"op":"select","id":first}))?;
    let q = f.exchange(Who::Owner, "接着说", "继续")?;
    let lines: Vec<_> = q["messages"]
        .as_array()
        .unwrap()
        .iter()
        .skip(1)
        .map(|m| field(m, "content"))
        .collect();
    assert_eq!(lines, ["项目代号", "月桂", "选颜色", "绿色", "接着说"]);
    assert_eq!(
        a.db().0.query_row(
            "SELECT count(*) FROM msg_voice WHERE speaker='未确认' AND private=0",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    Ok(())
}

#[test]
fn new_chat_drops_temporary_and_late_asr_including_when_no_chat_existed() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    a.db().patch(&json!({"save_guest_voice":false}))?;
    let old = a.sessions.epoch();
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
    let rev = a.sessions.current();
    let epoch = a.voice.epoch();
    request(a, json!({"op":"voice_enter"}))?;
    assert_eq!(a.db().setting()?["voice"], true);
    assert_eq!(a.sessions.current(), rev);
    a.live.lock().unwrap().active = true;
    f.exchange(Who::Guest, "访客第一句", "第一句的回复")?;
    request(a, json!({"op":"voice_enter"}))?;
    assert_eq!(a.voice.epoch(), epoch + 1);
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
    let epoch = a.sessions.epoch();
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
    dialog::record_guest(a, a.sessions.epoch(), "只在内存", "临时")?;
    let st = state(a)?;
    assert_eq!(st["messages"].as_array().unwrap().len(), 4);
    assert_eq!(st["messages"][3]["temporary"], true);
    a.sessions.clear_guest();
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
fn text_queue_keeps_context_and_individual_results() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let send = |text: &str| request(a, json!({"op":"chat","text":text}));
    let first = send("一")?["turn"].clone();
    let rev = state(a)?["revision"].clone();
    let second = send("二")?["turn"].clone();
    let third = send("三")?["turn"].clone();
    let s = request(a, json!({"op":"state","since":rev}))?;
    assert_eq!(s["queued"], json!(["二", "三"]));
    assert_eq!(s["live"]["turn"], first);
    assert_eq!(s["messages"].as_array().unwrap().len(), 1);
    assert_eq!(a.inflight.load(SeqCst), 1);
    let result = |turn: &V| request(a, json!({"op":"chat_result","turn":turn}));
    assert_eq!(result(&second)?["done"], false);
    answer(&f, json!({"content":"答一"}))?;
    let q = answer(&f, json!({"content":"答二"}))?;
    let history = q["messages"].as_array().unwrap();
    assert_eq!(history[history.len() - 2]["content"], "答一");
    assert_eq!(history.last().unwrap()["content"], "二");
    answer(&f, json!({"content":"答三"}))?;
    assert_eq!(done(&f)?["content"], "答三");
    for (id, text) in [(first, "答一"), (second, "答二"), (third, "答三")] {
        assert_eq!(result(&id)?["text"], text);
    }
    assert_eq!(state(a)?["queued"], json!([]));
    Ok(())
}

#[test]
fn bounded_queue_never_replays_after_stop_or_chat_change() -> R<()> {
    for op in ["stop", "select"] {
        let f = Fixture::new()?;
        let a = &f.app;
        let send = || request(a, json!({"op":"chat","text":"测试"}));
        send()?;
        let mut pending = V::Null;
        for _ in 0..8 {
            pending = send()?["turn"].clone();
        }
        assert!(send().is_err());
        let req = f
            .server
            .recv_timeout(Duration::from_secs(5))?
            .ok_or("没有模型请求")?;
        request(a, json!({"op":op,"id":0}))?;
        req.respond(Response::from_string("data: [DONE]\n\n"))?;
        assert!(request(a, json!({"op":"chat_result","turn":pending})).is_err());
        assert_eq!(state(a)?["queued"], json!([]));
        assert!(f.server.recv_timeout(Duration::from_millis(200))?.is_none());
        assert_eq!(a.inflight.load(SeqCst), 0);
    }
    Ok(())
}

#[test]
fn interrupted_stream_releases_next_text_turn() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let ticket = request(a, json!({"op":"chat","text":"测试"}))?;
    request(a, json!({"op":"chat","text":"继续"}))?;
    let req = f
        .server
        .recv_timeout(Duration::from_secs(5))?
        .ok_or("没有模型请求")?;
    req.respond(Response::from_string("data: {\"broken\":\""))?;
    answer(&f, json!({"content":"继续成功"}))?;
    assert_eq!(done(&f)?["content"], "继续成功");
    assert!(state(a)?["live"]["queue_warning"]
        .as_str()
        .unwrap()
        .contains("截断"));
    let err = request(a, json!({"op":"chat_result","turn":ticket["turn"]})).unwrap_err();
    assert!(err.to_string().contains("截断"));
    Ok(())
}

#[test]
fn saved_file_survives_interrupted_explanation() -> R<()> {
    let mut f = script_fixture()?;
    let root = workspace::test_root("saved-before-eof");
    Arc::get_mut(&mut f.app).unwrap().files = root.clone();
    request(&f.app, json!({"op":"chat","text":"保存文件"}))?;
    answer(
        &f,
        call("save_file", json!({"name":"report.txt","content":"已完成"})),
    )?;
    let req = f
        .server
        .recv_timeout(Duration::from_secs(5))?
        .ok_or("缺少工具回执")?;
    req.respond(Response::from_string("data: {\"result\":\""))?;
    let line = done(&f)?;
    assert_eq!(line["files"][0]["name"], "report.txt");
    assert!(field(&line, "content").contains("中断"));
    assert_eq!(fs::read_to_string(root.join("report.txt"))?, "已完成");
    fs::remove_dir_all(root)?;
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
    for who in [identity::short_voice(), Who::Guest] {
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
            other.sessions.current(),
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
    let revision = state(a)?["revision"].clone();
    let poll = || request(a, json!({"op":"status","since":revision}));
    let banner = poll()?;
    assert_eq!(banner["unchanged"], true);
    assert_eq!(banner["pendingApproval"], "host");
    assert!(banner.get("hostRequest").is_none());
    assert!(!banner.to_string().contains("printf ok"));
    let spoken = format!("确认执行{}", field(&pending, "code"));
    for who in [Who::Guest, identity::short_voice()] {
        assert!(terminal::host::voice(a, who, &spoken));
        assert_eq!(terminal::host::summary(a), pending);
    }
    assert!(terminal::host::voice(a, Who::Owner, "好的"));
    assert_eq!(terminal::host::summary(a), pending);
    assert!(terminal::host::voice(a, Who::Owner, "取消执行"));
    assert!(worker.join().unwrap().is_err());
    assert_eq!(poll()?.get("pendingApproval"), Some(&V::Null));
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
        a.sessions.epoch(),
        a.sessions.current(),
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

#[test]
fn settings_and_queue_edits_do_not_abort_foreground_text() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let send = |s| request(a, json!({"op":"chat","text":s}));
    let first = send("一")?["turn"].clone();
    let next = send("二")?["turn"].clone();
    let last = send("三")?["turn"].clone();
    let before = state(a)?;
    let epoch = a.voice.epoch();
    request(
        a,
        json!({"op":"settings","value":{"name":"新名字","speaker":"next","serial":"/dev/ttyUSB1"}}),
    )?;
    assert_eq!(epoch, a.voice.epoch());
    assert_eq!(1, a.board.epoch.load(SeqCst));
    request(
        a,
        json!({"op":"settings","value":{"engine":"seeduplex","seed_key":"fixture"}}),
    )?;
    assert_eq!(epoch + 1, a.voice.epoch());
    assert_eq!(state(a)?["live"]["turn"], first);
    assert_eq!(before["queueTurns"], json!([next, last]));
    let edit = json!({"op":"edit_queued","turn":next,"previous":"二","text":"修改"});
    request(a, edit.clone())?;
    assert!(request(a, edit).is_err());
    assert_ne!(before["revision"], state(a)?["revision"]);
    request(a, json!({"op":"cancel_queued","turn":last,"previous":"三"}))?;
    assert!(request(a, json!({"op":"chat_result","turn":last})).is_err());
    answer(&f, json!({"content":"答一"}))?;
    let q = answer(&f, json!({"content":"答二"}))?;
    assert!(q["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("新名字"));
    assert_eq!(
        q["messages"].as_array().unwrap().last().unwrap()["content"],
        "修改"
    );
    assert_eq!(done(&f)?["content"], "答二");
    Ok(())
}

#[test]
fn stopped_model_releases_turn_before_server_responds() -> R<()> {
    let f = Fixture::new()?;
    request(&f.app, json!({"op":"chat","text":"等待"}))?;
    let stalled = f
        .server
        .recv_timeout(Duration::from_secs(3))?
        .ok_or("没有收到请求")?;
    request(&f.app, json!({"op":"stop"}))?;
    for _ in 0..100 {
        if f.app.inflight.load(SeqCst) == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(f.app.inflight.load(SeqCst), 0);
    drop(stalled);
    f.exchange(Who::Admin, "新一轮", "正常")?;
    Ok(())
}

#[test]
fn disabling_notifications_stops_pending_speech_only() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    let configure = |value: V| request(a, json!({"op":"settings","value":value}));
    configure(json!({"voice":true,"notify":true,"tts_key":"fixture"}))?;
    a.behavior
        .post(&a.db(), "任务已完成", behavior::Priority::Update)?;
    let rev = a.sessions.current();
    a.voice.standby(a, rev);
    assert!(a.voice.pending() > 0);
    configure(json!({"notify":false}))?;
    assert_eq!(a.voice.pending(), 0);
    assert_ne!(rev, a.sessions.current());
    assert_eq!(a.live.lock().unwrap().notice, "任务已完成");
    Ok(())
}

#[test]
fn restart_waits_for_previous_listener_and_never_changes_port() -> R<()> {
    let old = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = old.local_addr()?;
    let retiring = thread::spawn(move || {
        thread::sleep(Duration::from_millis(105));
        drop(old);
    });
    let server = listen(&addr.to_string())?;
    retiring.join().unwrap();
    assert_eq!(server.server_addr().to_ip(), Some(addr));
    Ok(())
}

#[test]
fn long_chat_recalls_only_earlier_private_questions_in_the_same_chat() -> R<()> {
    let f = Fixture::new()?;
    let a = &f.app;
    {
        let d = a.db();
        d.patch(&json!({"tools":false}))?;
        d.start("青松项目-其他聊天", None)?;
        d.select(0)?;
        let chat = d.start("青松项目的主色定为苔绿", Some(Who::Owner))?;
        d.reply(chat, "青松项目-模型推测", Some(Who::Owner), None, &[])?;
        d.start("青松项目-访客消息", Some(Who::Guest))?;
        for n in 0..15 {
            d.start(&format!("测试问题{n}"), None)?;
            d.reply(chat, "普通答复", None, None, &[])?;
        }
    }
    let q = f.exchange(Who::Admin, "青松项目的主色是什么", "苔绿")?;
    assert!(q["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("主色定为苔绿"));
    for hidden in ["其他聊天", "访客消息", "模型推测"] {
        assert!(!q.to_string().contains(hidden));
    }
    let guest = f.exchange(Who::Guest, "青松项目的主色是什么", "未找到")?;
    assert!(!guest.to_string().contains("苔绿"));
    Ok(())
}
