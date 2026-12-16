//! Adapted from HotDog src/seed/protocol.rs (Apache-2.0). No access to HotCat storage or tools.
use super::Session;
use crate::R as Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
#[cfg(test)]
use std::net::SocketAddr;
use std::{
    collections::VecDeque,
    io::{ErrorKind, Read, Write},
    net::TcpStream,
    thread,
    time::{Duration, Instant},
};
use tungstenite::{
    client::IntoClientRequest, client_tls_with_config, http::HeaderValue,
    protocol::WebSocketConfig, stream::MaybeTlsStream, Error, HandshakeError, Message, WebSocket,
};
pub(super) trait Peer {
    fn closed(&self) -> bool;
    fn incoming(&mut self) -> Result<Option<Message>>;
    fn emit(&mut self, event: Value) -> Result<()>;
    fn audio(&mut self, pcm: Vec<u8>) -> Result<()>;
}
type Cloud = WebSocket<MaybeTlsStream<TcpStream>>;
#[cfg(not(test))]
const ENDPOINT: &str = "wss://openspeech.bytedance.com/api/v3/duplex/realtime/dialogue";
pub(super) const NETWORK: &str = "Seeduplex 连接中断，请检查网络后重新开始";
const MIC: &str = "麦克风输入中断，请重新开始";
const STEP: Duration = Duration::from_millis(20);

pub(super) fn config(limit: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_frame_size(Some(limit))
        .max_message_size(Some(limit))
        .write_buffer_size(0)
        .max_write_buffer_size(4 * 1024 * 1024)
}

pub(super) fn timed(s: &TcpStream, d: Duration) -> Result<()> {
    s.set_nodelay(true)
        .and_then(|_| s.set_read_timeout(Some(d)))
        .and_then(|_| s.set_write_timeout(Some(d)))
        .map_err(|_| NETWORK.into())
}

fn connect(key: &str, #[cfg(test)] mock: Option<SocketAddr>) -> Result<Cloud> {
    #[cfg(test)]
    let (url, addrs) = if let Some(addr) = mock {
        (
            format!("ws://{addr}/api/v3/duplex/realtime/dialogue"),
            vec![addr],
        )
    } else {
        return Err("测试仅允许本机服务".into());
    };
    #[cfg(not(test))]
    let (url, addrs) = (ENDPOINT, super::super::resolve()?);
    let start = Instant::now();
    let mut stream = None;
    for addr in addrs {
        if start.elapsed() > Duration::from_secs(6) {
            break;
        }
        if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            stream = Some(s);
            break;
        }
    }
    let socket = stream.ok_or("无法连接豆包语音，请检查网络")?;
    timed(&socket, Duration::from_secs(6))?;
    let mut req = url.into_client_request().map_err(|_| NETWORK)?;
    let mut value = HeaderValue::from_str(key).map_err(|_| "请检查豆包语音 API Key 格式")?;
    value.set_sensitive(true);
    req.headers_mut().insert("X-Api-Key", value);
    // Handshake on the pinned service host only. Never follow a Location header.
    let (cloud, _) = client_tls_with_config(req, socket, Some(config(2 * 1024 * 1024)), None)
        .map_err(|e| match e {
            HandshakeError::Failure(Error::Http(r)) => problem(r.status().as_u16() as u64),
            _ => "无法建立 Seeduplex 安全连接，请检查网络和系统时间".into(),
        })?;
    let tcp = match cloud.get_ref() {
        MaybeTlsStream::Rustls(s) => &s.sock,
        MaybeTlsStream::Plain(s) => s,
        _ => return Err(NETWORK.into()),
    };
    tcp.set_nonblocking(true).map_err(|_| NETWORK)?;
    Ok(cloud)
}

fn problem(code: u64) -> String {
    match code {
        401 | 403 => "Seeduplex 鉴权失败，请检查豆包语音 API Key、项目权限及服务开通状态".into(),
        429 => "Seeduplex 已限流，请稍后重试或检查用量配额".into(),
        45000003 => "长时间没有交互，Seeduplex 已结束通话".into(),
        50700000 => "Seeduplex 回复超时，请重新开始".into(),
        0 => "Seeduplex 无法完成对话，请检查密钥、服务开通状态及余额".into(),
        _ => format!("Seeduplex 服务错误（{code}），请检查服务权限和额度后重试"),
    }
}

fn create(prompt: &str, voice: &str) -> Value {
    json!({"type":"session.create","session":{
        "model":"1.2.6.1","instructions":prompt,
        "audio":{"input":{"format":{"type":"pcm","rate":16000}},
             "output":{"format":{"type":"pcm_s16le","rate":24000},
                       "voice":voice}}}})
}

// Tungstenite retains partially written frames on WouldBlock. Never resubmit
// one: flush it while continuing to service the opposite direction.
pub(super) fn written(result: tungstenite::Result<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        _ => Err(NETWORK.into()),
    }
}
pub(super) fn send<S: Read + Write>(ws: &mut WebSocket<S>, event: Value) -> Result<()> {
    written(ws.send(Message::text(event.to_string())))
}
pub(super) fn poll<S: Read + Write>(ws: &mut WebSocket<S>) -> Result<Option<Message>> {
    match ws.read() {
        Ok(message) => Ok(Some(message)),
        Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(None),
        _ => Err(NETWORK.into()),
    }
}

pub(super) fn call(
    session: &Session,
    local: &mut impl Peer,
    #[cfg(test)] mock: Option<SocketAddr>,
) -> Result<()> {
    if local.closed() {
        return Ok(());
    }
    let mut cloud = connect(
        &session.key,
        #[cfg(test)]
        mock,
    )?;
    // A user can hang up while DNS/TLS is pending. In that case no context
    // or audio should leave this process.
    if local.incoming()?.is_some() || local.closed() {
        return Ok(());
    }
    send(&mut cloud, create(&session.prompt, &session.voice))?;
    let result = relay(session, local, &mut cloud);
    if cloud.can_write() && send(&mut cloud, json!({"type":"session.close"})).is_ok() {
        let end = Instant::now() + Duration::from_millis(650);
        while Instant::now() < end {
            if written(cloud.flush()).is_err() {
                break;
            }
            match poll(&mut cloud) {
                Ok(Some(Message::Text(s))) => {
                    if serde_json::from_str::<Value>(&s)
                        .is_ok_and(|v| v["type"] == "session.closed")
                    {
                        break;
                    }
                }
                Err(_) | Ok(Some(Message::Close(_))) => break,
                _ => thread::sleep(Duration::from_millis(5)),
            }
        }
    }
    let _ = cloud.close(None);
    result
}

fn relay(session: &Session, local: &mut impl Peer, cloud: &mut Cloud) -> Result<()> {
    let start = Instant::now();
    let mut turn = Turn::default();
    let mut frames = VecDeque::new();
    let mut next = None;
    let mut last_mic = start;
    let mut ready = false;
    while !local.closed() {
        for _ in 0..16 {
            match local.incoming()? {
                None => break,
                Some(Message::Close(_)) => return Ok(()),
                Some(Message::Text(t)) if t == "close" => return Ok(()),
                Some(Message::Binary(b)) if ready && b.len() == 640 => {
                    last_mic = Instant::now();
                    if frames.len() >= 25 {
                        return Err("录音积压，请重新开始".into());
                    }
                    frames.push_back(b);
                    // Absorb one packet of local scheduling jitter.
                    next.get_or_insert(last_mic + STEP);
                }
                Some(Message::Ping(_) | Message::Pong(_)) => (),
                _ => return Err("录音格式异常".into()),
            }
        }
        let now = Instant::now();
        if !ready && start.elapsed() > Duration::from_secs(10) {
            return Err("Seeduplex 创建会话超时".into());
        }
        if ready && now.duration_since(last_mic) > Duration::from_secs(2) {
            return Err(MIC.into());
        }
        if let Some(due) = next {
            if now >= due {
                // Short dropouts get silence. Never burst-send old speech after
                // sleep or a stalled network connection.
                let frame = frames.pop_front();
                let pcm = frame.as_deref().unwrap_or(&[0u8; 640]);
                send(
                    cloud,
                    json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(pcm)}),
                )?;
                // Real audio devices and the system timer can have different
                // clock rates. Slowly correct sustained drift, never replay a
                // backlog in a burst or accumulate increasing barge-in latency.
                let period = if frames.len() >= 4 {
                    Duration::from_millis(19)
                } else if frame.is_none() {
                    Duration::from_millis(21)
                } else {
                    STEP
                };
                next = Some(if now.duration_since(due) > STEP / 2 {
                    now + period
                } else {
                    due + period
                });
            }
        }
        for _ in 0..24 {
            let msg = match poll(cloud)? {
                Some(Message::Text(s)) => s,
                Some(Message::Close(_)) => return Err(NETWORK.into()),
                Some(_) => continue,
                None => break,
            };
            let v: Value = serde_json::from_str(&msg).map_err(|_| "无法读取 Seeduplex 响应")?;
            match v["type"].as_str().unwrap_or("") {
                "session.created" if !ready => {
                    ready = true;
                    last_mic = Instant::now();
                    local.emit(json!({"type":"ready"}))?;
                }
                "session.closed" => {
                    local.emit(json!({"type":"closed"}))?;
                    return Ok(());
                }
                "error" => {
                    let code = [&v["error"]["code"], &v["code"], &v["status_code"]]
                        .into_iter()
                        .find_map(|n| n.as_u64().or_else(|| n.as_str()?.parse().ok()))
                        .unwrap_or(0);
                    return Err(problem(code).into());
                }
                _ if ready => turn.event(&v, session, local)?,
                _ => (),
            }
        }

        written(cloud.flush())?;
        thread::sleep(Duration::from_millis(3));
    }
    Ok(())
}

// Server transcription.started is the barge-in signal. The server owns
// endpointing. Do not send a second cancel that could cut off the next reply.
#[derive(Default)]
struct Turn {
    user: String,
    reply: String,
    recording: bool,
    // None until the first audio packet. Text may finish after playback starts.
    audio_mood: Option<&'static str>,
    response: String,
    retired: VecDeque<String>,
}
impl Turn {
    fn retire(&mut self) {
        if !self.response.is_empty() {
            self.retired.push_back(std::mem::take(&mut self.response));
            if self.retired.len() > 16 {
                self.retired.pop_front();
            }
        }
        self.recording = false;
        self.audio_mood = None;
        self.user.clear();
        self.reply.clear();
    }
    fn update_mood(&mut self, local: &mut impl Peer) -> Result<()> {
        let mood = super::seed_mood(&self.user, &self.reply);
        if self.audio_mood != Some(mood) {
            local.emit(json!({"type":"mood","value":mood}))?;
            self.audio_mood = Some(mood);
        }
        Ok(())
    }
    fn save(
        &mut self,
        session: &Session,
        local: &mut impl Peer,
        interrupted: bool,
    ) -> Result<bool> {
        // The synthesis transcript can be well ahead of the speaker. Don't
        // claim that an interrupted, unfinished answer was delivered.
        let reply = if interrupted { "" } else { &self.reply };
        let mut hangup = false;
        if !self.user.is_empty() || !reply.is_empty() {
            hangup = !interrupted && super::farewell::seed(&self.user, reply, &session.name);
            local.emit(json!({"type":"turn","user":self.user,"reply":reply}))?;
        }
        self.retire();
        Ok(hangup)
    }
    fn event(&mut self, v: &Value, session: &Session, local: &mut impl Peer) -> Result<()> {
        let kind = v["type"].as_str().unwrap_or("");
        let field = |k: &str| v[k].as_str().unwrap_or("");
        let delta = ["delta", "text", "transcript", "content"]
            .into_iter()
            .map(field)
            .find(|s| !s.is_empty())
            .unwrap_or("");
        if kind.starts_with("conversation.") && delta.len() > 16000 {
            return Err("实时响应分片过长".into());
        }
        if let Some(stage) = kind.strip_prefix("conversation.item.input_audio_transcription.") {
            // A provider can start a new transcript with a partial result.
            // Retire the old response *before* replacing its user text, just
            // as on an explicit "started" event. Repeated starts are harmless.
            let pending_reply =
                self.audio_mood.is_some() || !self.reply.is_empty() || !self.response.is_empty();
            if !self.recording && matches!(stage, "started" | "delta") {
                local.emit(json!({"type":"record"}))?;
                if pending_reply || !self.user.is_empty() {
                    self.save(session, local, true)?;
                }
                self.recording = true;
            }
            match stage {
                "delta" => {
                    // Interim ASR hypotheses can revise the entire phrase.
                    if !delta.is_empty() {
                        self.user = delta.to_owned()
                    }
                }
                "completed" => {
                    self.recording = false;
                    if !field("transcript").is_empty() {
                        self.user = field("transcript").to_owned()
                    } else if !delta.is_empty() {
                        self.user = delta.to_owned()
                    }
                    local.emit(json!({"type":"ask"}))?;
                }
                "failed" => {
                    self.retire();
                    local.emit(json!({"type":"idle"}))?;
                }
                _ => (),
            }
            return Ok(());
        }
        if !kind.starts_with("response.") || self.recording {
            return Ok(());
        }
        let id = field("response_id");
        if !id.is_empty() && self.retired.iter().any(|r| r == id) {
            return Ok(());
        }
        if (kind.starts_with("response.output_") || kind == "response.canceled") && !id.is_empty() {
            if self.response.is_empty() {
                self.response = id.to_owned();
            } else if id != self.response {
                return Ok(());
            }
        }
        match kind {
            "response.output_text.delta" => self.reply.push_str(delta),
            "response.output_text.done" => {
                if !delta.is_empty() {
                    self.reply = delta.to_owned()
                }
            }
            "response.output_audio.delta" => {
                let encoded = if field("audio").is_empty() {
                    field("delta")
                } else {
                    field("audio")
                };
                if encoded.is_empty() {
                    return Ok(());
                }
                let bytes = STANDARD
                    .decode(encoded)
                    .map_err(|_| "豆包返回了无效的音频")?;
                if bytes.len() % 2 != 0 {
                    return Err("豆包音频分片不完整".into());
                }
                if self.audio_mood.is_none() {
                    self.update_mood(local)?;
                }
                local.audio(bytes)?;
            }
            "response.output_audio.done" => {
                if let Some(code) = v["status_code"]
                    .as_u64()
                    .filter(|c| *c >= 40000000 || (400..600).contains(c))
                {
                    return Err(problem(code).into());
                }
                let hangup = self.save(session, local, false)?;
                local.emit(json!({"type":"done","hangup":hangup}))?;
            }
            "response.canceled" => {
                local.emit(json!({"type":"idle"}))?;
                self.save(session, local, true)?;
            }
            // response.done reports usage. Audio may still be playing.
            _ => (),
        }
        if self.reply.len() > 64000 {
            return Err("语音回复过长".into());
        }
        if kind == "response.output_text.done" && self.audio_mood.is_some() {
            self.update_mood(local)?;
        }
        Ok(())
    }
}
