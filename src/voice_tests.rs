use super::*;
use tiny_http::{Response, Server};

#[test]
fn only_the_current_retry_can_shorten_backoff() -> R<()> {
    let app = test_app()?;
    let epoch = app.voice.epoch();
    let (tx, rx) = mpsc::sync_channel(4);
    for blocked in [true, false] {
        tx.send(Control::Retry(epoch - 1))?;
        tx.send(Control::Call(epoch))?;
        tx.send(Control::Retry(epoch))?;
        tx.send(Control::Enroll(epoch))?;
        let enroll = await_retry(&app, epoch, &rx, Duration::from_secs(1), blocked);
        assert_eq!(enroll, blocked);
        if !blocked {
            assert!(matches!(rx.try_recv(), Ok(Control::Enroll(_))));
        }
    }
    Ok(())
}

#[test]
fn stale_enrollment_cannot_restore_a_cleared_print() -> R<()> {
    let a = test_app()?;
    let epoch = a.voice.epoch();
    a.voice.generation.fetch_add(1, SeqCst);
    enroll(&a, epoch);
    assert!(!a.live.lock().unwrap().enrolling);
    assert!(save_enrollment(&a, epoch, vec![0.5]).is_err());
    assert_eq!(a.db().setting()?["print"], json!([]));
    assert_eq!(a.db().setting()?["identity"], "open");
    save_enrollment(&a, epoch + 1, vec![0.5])?;
    assert_eq!(a.db().setting()?["print"], json!([0.5]));
    Ok(())
}

fn test_app() -> R<Arc<App>> {
    let d = db::Store::open(":memory:".as_ref())?;
    Ok(Arc::new(App::new(
        d,
        PathBuf::new(),
        mpsc::sync_channel(1).0,
    )))
}

#[test]
fn switching_engines_reuses_audio_and_rejects_stale_call_commands() -> R<()> {
    let a = test_app()?;
    let mut cfg = a.db().setting()?;
    let (tx, rx) = mpsc::sync_channel(4);
    let (audio, played) = Audio::<Cat>::simulated(vec![]);
    let mut device = Some(worker::Device::simulated(audio)?);
    let mut previous = 0;
    for engine in ["classic", "seeduplex", "classic"] {
        let epoch = a.voice.epoch();
        cfg["engine"] = json!(engine);
        tx.send(Control::Call(epoch - 1)).unwrap();
        assert!(command(&rx, epoch).is_none());
        let other = a.clone();
        let switch = thread::spawn(move || {
            for _ in 0..500 {
                if other.live.lock().unwrap().ready {
                    other.voice.generation.fetch_add(1, SeqCst);
                    return true;
                }
                thread::sleep(Duration::from_millis(10));
            }
            other.voice.generation.fetch_add(1, SeqCst);
            false
        });
        device.as_mut().unwrap().enqueue(&[100; 2400], 24000)?;
        assert!(!session(&a, &cfg, epoch, &rx, &mut device)?);
        assert!(switch.join().unwrap());
        assert!(!device.as_ref().unwrap().playing());
        assert!(played.load(SeqCst) > previous);
        previous = played.load(SeqCst);
        let mut live = a.live.lock().unwrap();
        assert!(!live.active);
        behavior::reset_status(&mut live);
    }
    Ok(())
}

#[test]
fn long_spoken_reply_and_goodbye_fit_without_blocking_the_model() -> R<()> {
    let a = test_app()?;
    let rev = a.sessions.current();
    let mut all = String::new();
    for i in 0..160 {
        let line = format!("{i}。{}", "说".repeat(100));
        a.voice.say(rev, &line, "neutral", 0)?;
        all.push_str(&line);
    }
    a.voice.finish(rev)?;
    assert_eq!(a.voice.queued_text(), all);
    assert_eq!(a.voice.pending(), 161);
    let next = a.stop();
    assert!(a.voice.say(rev, "迟到的旧回复", "neutral", 0).is_err());
    assert!(a.voice.finish(rev).is_err());
    assert_eq!(a.voice.pending(), 0);
    a.voice.say(next, "新回复", "happy", 45)?;
    assert_eq!(a.voice.queued_text(), "新回复");
    Ok(())
}

#[test]
fn cancelling_asr_while_sending_a_full_stream_drops_the_socket() -> R<()> {
    let (tx, _rx) = mpsc::sync_channel(1);
    let (_done, reply) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let mut stream = Stream {
        tx,
        reply,
        stop: stop.clone(),
        failed: false,
    };
    stream.push(vec![0; 3200]);
    let polls = AtomicUsize::new(0);
    let result = stream.finish(vec![0; 3200], || polls.fetch_add(1, SeqCst) < 2);
    assert_eq!(result.unwrap_err().to_string(), "识别已取消");
    assert!(stop.load(SeqCst));
    Ok(())
}

fn request(server: &Server) -> R<tiny_http::Request> {
    Ok(server
        .recv_timeout(Duration::from_secs(3))?
        .ok_or("未收到请求")?)
}

#[test]
fn late_transcript_cannot_cancel_a_text_turn_but_fresh_speech_can_interrupt() -> R<()> {
    let a = test_app()?;
    let server = Server::http("127.0.0.1:0")?;
    a.db().patch(
        &json!({"chat_url":format!("http://{}",server.server_addr()),
        "chat_key":"fixture"}),
    )?;
    let epoch = a.sessions.epoch();
    let recorded = a.sessions.current();
    let typed = dialog::submit(
        &a,
        "文字提问",
        Who::Admin,
        dialog::Origin::Text(None),
        false,
    )?;
    let delayed = request(&server)?;
    assert_eq!(a.sessions.epoch(), epoch);
    assert_eq!(
        dialog::submit_voice(&a, "旧录音", Who::Owner, epoch, recorded)?,
        0
    );
    assert_eq!(a.sessions.current(), typed);
    assert!(a.sessions.busy());
    let spoken = dialog::submit_voice(&a, "新的补充", Who::Owner, epoch, typed)?;
    assert!(spoken > typed);
    let mut next = request(&server)?;
    let payload: V = serde_json::from_reader(next.as_reader())?;
    assert_eq!(
        payload["messages"].as_array().unwrap().last().unwrap()["content"],
        "新的补充"
    );
    assert!(!payload["messages"].to_string().contains("旧录音"));
    let reply = |text: &str| {
        let chunk = json!({"choices":[{"delta":{"content":text}}]});
        Response::from_string(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    };
    next.respond(reply("新的答复。"))?;
    delayed.respond(reply("过期答复。"))?;
    let until = Instant::now() + Duration::from_secs(3);
    while a.inflight.load(SeqCst) > 0 && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(a.inflight.load(SeqCst), 0);
    assert_eq!(a.sessions.current(), spoken);
    assert_eq!(a.voice.queued_text(), "新的答复。");
    Ok(())
}

#[test]
fn hung_up_asr_does_not_block_or_contaminate_next_call() -> R<()> {
    let server = Server::http("127.0.0.1:0")?;
    let cfg = json!({"asr_url":format!("http://{}",server.server_addr()),
        "asr":"file","asr_key":"fixture","identity":"open"});
    let mut asr = Recognizer::new(cfg, None);
    let utterance = || Utterance {
        audio: vec![0; 1600],
        sample: vec![],
        stream: None,
    };
    asr.submit(utterance())?;
    let slow = request(&server)?;
    asr.submit(utterance())?; // Still queued behind the delayed old request.
    asr.reset();
    asr.submit(utterance())?;
    let next = request(&server)?;
    next.respond(Response::from_string(r#"{"text":"新通话"}"#))?;
    let timeout = Instant::now() + Duration::from_secs(3);
    let result = loop {
        if let Some(value) = asr.take() {
            break value?;
        }
        assert!(Instant::now() < timeout);
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(result, (Who::Guest, "新通话".into()));
    assert_eq!(asr.pending, 0);
    slow.respond(Response::from_string(r#"{"text":"旧通话"}"#))?;
    assert!(server.recv_timeout(Duration::from_millis(100))?.is_none());
    assert!(asr.take().is_none());
    Ok(())
}

fn await_clip(a: &App) -> R<Clip> {
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if let Some(clip) = a.voice.take() {
            return Ok(clip);
        }
        thread::sleep(Duration::from_millis(5));
    }
    Err("未生成朗读片段".into())
}

#[test]
fn cancelled_synthesis_does_not_block_new_speech_or_drop_notifications() -> R<()> {
    let a = test_app()?;
    let server = Server::http("127.0.0.1:0")?;
    a.db().patch(&json!({"voice":true,"notify":true,
        "tts_url":format!("http://{}",server.server_addr()),"tts_key":"fixture"}))?;
    let voice = a.voice.clone();
    let worker = thread::spawn(move || voice.synthesize());
    let rev = a.sessions.current();
    a.voice.say(rev, "旧回复", "neutral", 0)?;
    let slow = request(&server)?;
    a.live.lock().unwrap().active = true;
    a.behavior
        .post(&a.db(), "提醒甲", behavior::Priority::Update)?;
    a.behavior
        .post(&a.db(), "提醒乙", behavior::Priority::Update)?;
    assert_eq!(a.voice.pending(), 1);
    let rev = a.stop();
    a.voice.say(rev, "新回复", "happy", 50)?;
    a.voice.finish(rev)?;
    let wav = || Response::from_data(voice_core::audio::wav(&[130; 1600]));
    request(&server)?.respond(wav())?;
    let clip = await_clip(&a)?;
    assert_eq!(clip.speech.text, "新回复");
    assert_eq!(clip.sound?.1, 16000);
    assert!(await_clip(&a)?.speech.text.is_empty());
    assert_eq!(a.voice.pending(), 0);
    slow.respond(wav())?;
    a.live.lock().unwrap().active = false;
    a.voice.standby(&a, rev);
    let interrupted = request(&server)?;
    let rev = a.stop();
    interrupted.respond(wav())?;
    for expected in ["提醒甲", "提醒乙"] {
        a.voice.standby(&a, rev);
        request(&server)?.respond(wav())?;
        let clip = await_clip(&a)?;
        assert_eq!(clip.speech.text, expected);
        assert_eq!(clip.speech.rev, rev);
        assert!(clip.sound.is_ok());
    }
    a.voice.standby(&a, rev);
    assert_eq!(a.voice.pending(), 0);
    assert!(a.voice.take().is_none());
    a.stop_service.store(true, SeqCst);
    worker.join().unwrap();
    Ok(())
}

#[test]
fn no_deferred_speech_when_voice_or_notifications_are_off_or_realtime() -> R<()> {
    let a = test_app()?;
    for settings in [
        json!({"voice":false,"tts_key":"fixture"}),
        json!({"voice":true,"notify":false}),
        json!({"engine":"seeduplex","notify":true,"seed_key":"fixture"}),
        json!({"engine":"classic","tts_key":""}),
    ] {
        a.db().patch(&settings)?;
        a.behavior
            .post(&a.db(), "只在网页显示", behavior::Priority::Update)?;
        a.voice.standby(&a, a.sessions.current());
        assert_eq!(a.voice.pending(), 0);
        assert_eq!(a.live.lock().unwrap().notice, "只在网页显示");
    }
    Ok(())
}

#[test]
fn keyword_and_doubao_loopback() -> R<()> {
    use voice_core::doubao::test_support::{response, server};
    Wake::new("你好热猫").map_err(|e| e.to_string())?;
    let sock = std::net::TcpListener::bind("127.0.0.1:0")?;
    let target = doubao::Target::Loopback(sock.local_addr()?);
    let online = thread::spawn(move || {
        let mut ws = server(sock);
        let mut bytes = 0;
        loop {
            let packet = ws.read().unwrap().into_data();
            let seq = i32::from_be_bytes(packet[4..8].try_into().unwrap());
            bytes += packet.len() - 12;
            if seq < 0 {
                ws.send(tungstenite::Message::binary(response(
                    -3,
                    json!({"result":{"text":"热猫"}}),
                )))
                .unwrap();
                break;
            }
            ws.send(tungstenite::Message::binary(response(
                seq,
                json!({"result":{"text":"热"}}),
            )))
            .unwrap();
        }
        bytes
    });
    let mut s = Stream::connect(&json!({"asr_key":"test-only"}), target);
    s.push(vec![1; 3200]);
    assert_eq!(s.finish(vec![2; 3200], || true)?, "热猫");
    assert_eq!(online.join().unwrap(), 12800);
    Ok(())
}
#[test]
fn pause_and_resume_no_loss() -> R<()> {
    let (mut audio, count) = Audio::<Cat>::simulated(vec![]);
    audio.enqueue(&[123; 16000], 16000)?;
    let pending = audio.pause_reply();
    assert!(!audio.playing());
    audio.resume_reply(pending);
    let deadline = Instant::now() + Duration::from_secs(4);
    while audio.playing() && Instant::now() < deadline {
        let _ = audio.read()?;
        thread::sleep(Duration::from_millis(2))
    }
    assert_eq!(count.load(SeqCst), 24000);
    Ok(())
}
#[test]
fn cam_reference_only() -> R<()> {
    let (pcm, _) = voice_core::audio::decode(
        include_bytes!("../vendor/voice-core/tests/voice-fixture.wav").to_vec(),
    )?;
    let local = PathBuf::from("vendor/voice-core/audio/campplus.onnx");
    let path = if local.is_file() {
        local
    } else {
        std::env::current_exe()?.with_file_name("campplus.onnx")
    };
    let net = Some(Speaker::reference_for_test(&path, &pcm)?);
    let cfg = json!({"identity":"identify"});
    assert_eq!(identity::classify(&cfg, &net, &pcm)?, Who::Owner);
    assert_eq!(identity::classify(&cfg, &net, &pcm[..320])?, Who::Guest);
    assert_eq!(
        identity::classify(&json!({"identity":"open"}), &net, &pcm)?,
        Who::Guest
    );
    Ok(())
}

#[test]
fn hangup_discards_speaker_tail_and_starts_a_fresh_wake_window() -> R<()> {
    let mut wake = Wake::new("你好热猫").map_err(|e| e.to_string())?;
    for _ in 0..38 {
        let _ = wake.feed(&[100; 320]).map_err(|e| e.to_string())?;
    }
    let mut guard = WakeGuard::default();
    assert!(guard.listen(false));
    for _ in 0..2 {
        guard.after_hangup(&mut wake);
        assert!(!guard.listen(true));
        for _ in 0..30 {
            assert!(!guard.listen(false));
        }
        assert!(guard.listen(false));
        for _ in 0..50 {
            assert!(!wake.feed(&[0; 320]).map_err(|e| e.to_string())?);
        }
    }
    Ok(())
}

#[test]
fn failure_in_a_story_stops_later_segments_without_blocking_next_turn() -> R<()> {
    let a = test_app()?;
    let server = Server::http("127.0.0.1:0")?;
    a.db()
        .patch(&json!({"tts_url":format!("http://{}",server.server_addr()),"tts_key":"fixture"}))?;
    let voice = a.voice.clone();
    let worker = thread::spawn(move || voice.synthesize());
    let rev = a.sessions.current();
    a.voice.say(rev, &"故事".repeat(200), "neutral", 0)?;
    request(&server)?.respond(Response::from_data(voice_core::audio::wav(&[30; 1600])))?;
    request(&server)?.respond(Response::empty(502))?;
    assert!(await_clip(&a)?.sound.is_ok());
    assert!(await_clip(&a)?
        .sound
        .unwrap_err()
        .to_string()
        .contains("第 2 段"));
    a.voice.say(rev, "尾段", "happy", 20)?;
    assert_eq!(a.voice.pending(), 0);
    assert!(server.recv_timeout(Duration::from_millis(100))?.is_none());
    let next = a.stop();
    a.voice.say(next, "新一轮", "neutral", 0)?;
    request(&server)?.respond(Response::from_data(voice_core::audio::wav(&[30; 1600])))?;
    assert_eq!(await_clip(&a)?.speech.text, "新一轮");
    a.stop_service.store(true, SeqCst);
    worker.join().unwrap();
    Ok(())
}
