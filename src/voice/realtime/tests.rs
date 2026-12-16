use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::net::TcpListener;

#[test]
fn seed_duplex_audio_barge_in_and_guest_farewell() -> R<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let mut cfg = db::defaults();
    cfg["seed_key"] = json!("separate-voice-key");
    cfg["chat_key"] = json!("must-not-send");
    cfg["seed_voice"] = json!(VOICES[2].0);
    let session = Session::new(&cfg)?;
    let server = thread::spawn(move || {
        let socket = listener.accept().unwrap().0;
        socket
            .set_read_timeout(Some(Duration::from_secs(6)))
            .unwrap();
        let mut ws = tungstenite::accept(socket).unwrap();
        let req = ws.read().unwrap().into_text().unwrap();
        let create: V = serde_json::from_str(&req).unwrap();
        assert_eq!(create["type"], "session.create");
        assert_eq!(create["session"]["audio"]["output"]["voice"], VOICES[2].0);
        assert!(!req.contains("must-not-send"));
        ws.send(Message::text(json!({"type":"session.created"}).to_string()))
            .unwrap();
        let input: V = serde_json::from_str(&ws.read().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(input["type"], "input_audio_buffer.append");
        assert_eq!(
            STANDARD.decode(field(&input, "audio")).unwrap(),
            vec![1u8; 640]
        );
        for event in [
            json!({"type":"conversation.item.input_audio_transcription.completed","transcript":"你好"}),
            json!({"type":"response.output_text.delta","delta":"未说完","response_id":"a"}),
            json!({"type":"response.output_audio.delta","audio":STANDARD.encode([1,0]),"response_id":"a"}),
            json!({"type":"conversation.item.input_audio_transcription.started"}),
            json!({"type":"conversation.item.input_audio_transcription.completed","transcript":"拜拜"}),
            json!({"type":"response.output_audio.done","response_id":"a"}),
            json!({"type":"response.output_text.done","text":"下次再见","response_id":"b"}),
            json!({"type":"response.output_audio.delta","audio":STANDARD.encode([2,0]),"response_id":"b"}),
            json!({"type":"response.output_audio.done","response_id":"b"}),
            json!({"type":"session.closed"}),
        ] {
            ws.send(Message::text(event.to_string())).unwrap();
        }
        // Drain in-flight microphone frames before closing the TCP socket.
        // Otherwise a reset can discard the final turn on slower machines.
        loop {
            let frame = ws.read().unwrap().into_text().unwrap();
            let event: V = serde_json::from_str(&frame).unwrap();
            if event["type"] == "session.close" {
                break;
            }
            assert_eq!(event["type"], "input_audio_buffer.append");
        }
        ws.close(None).unwrap();
    });
    let (tx, mic) = mpsc::sync_channel(1);
    let (out, events) = mpsc::sync_channel(30);
    let mut link = Link {
        mic,
        out,
        stop: Arc::new(AtomicBool::new(false)),
    };
    let worker = thread::spawn(move || protocol::call(&session, &mut link, Some(addr)));
    let mut audio = vec![];
    let mut turns = vec![];
    let mut bye = false;
    while let Ok(event) = events.recv_timeout(Duration::from_secs(6)) {
        match event {
            Event::Audio(b) => audio.push(b),
            Event::State(e) => match field(&e, "type") {
                "ready" => tx.send(Message::binary(vec![1u8; 640]))?,
                "turn" => turns.push(e),
                "done" => bye = e["hangup"] == true,
                _ => (),
            },
            _ => (),
        }
    }
    server.join().unwrap();
    worker.join().unwrap()?;
    assert_eq!(audio, [vec![1, 0], vec![2, 0]]);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["reply"], "");
    assert_eq!(turns[1]["reply"], "下次再见");
    assert!(bye);
    Ok(())
}
