//! Loopback-only helpers shared by the native integration suites.
use serde_json::{json, Value};
use std::{
    net::{TcpListener, TcpStream},
    time::Duration,
};
use tungstenite::{
    handshake::server::{Request, Response},
    Message, WebSocket,
};

pub fn response(seq: i32, body: Value) -> Vec<u8> {
    let body = body.to_string();
    let mut data = vec![0x11, if seq < 0 { 0x93 } else { 0x91 }, 0x10, 0];
    data.extend(seq.to_be_bytes());
    data.extend((body.len() as u32).to_be_bytes());
    data.extend(body.as_bytes());
    data
}

pub fn server(listener: TcpListener) -> WebSocket<TcpStream> {
    let (socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut ws = tungstenite::accept_hdr(socket, |request: &Request, reply: Response| {
        assert_eq!(request.uri().path(), "/api/v3/sauc/bigmodel_async");
        assert_eq!(request.headers()["X-Api-Key"], "test-only");
        assert_eq!(
            request.headers()["X-Api-Resource-Id"],
            "volc.seedasr.sauc.duration"
        );
        assert_eq!(request.headers()["X-Api-Request-Id"].len(), 36);
        assert!(!request.headers().contains_key("X-Api-Sequence"));
        assert!(!request.headers().contains_key("X-Api-Connect-Id"));
        Ok(reply)
    })
    .unwrap();
    let init = ws.read().unwrap().into_data();
    assert_eq!(&init[..8], &[0x11, 0x11, 0x10, 0, 0, 0, 0, 1]);
    let body: Value = serde_json::from_slice(&init[12..]).unwrap();
    assert_eq!(body["request"]["result_type"], "full");
    assert_eq!(body["audio"]["format"], "pcm");
    ws.send(Message::binary(response(1, json!({})))).unwrap();
    ws
}
