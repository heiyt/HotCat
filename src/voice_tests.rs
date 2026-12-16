use super::*;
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
    assert_eq!(s.finish(vec![2; 3200])?, "热猫");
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
    assert_eq!(identity::classify(&cfg, &net, &pcm[..320])?, Who::Unknown);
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
