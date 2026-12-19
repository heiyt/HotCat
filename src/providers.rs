use super::*;
mod routing;
pub use routing::Route;
use std::io::{BufRead, BufReader, Read};
pub fn field<'a>(v: &'a V, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
pub fn http() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(45))
        .timeout_connect(Duration::from_secs(7))
        .build()
}
fn post(cfg: &V, key: &str) -> R<ureq::Request> {
    let token = field(cfg, &format!("{key}_key")).trim();
    let url = field(cfg, &format!("{key}_url"));
    if url.is_empty() || token.is_empty() {
        return Err(format!("请配置 {key} 接口与密钥").into());
    }
    Ok(http()
        .post(url)
        .set("Authorization", &format!("Bearer {token}")))
}
fn check(r: Result<ureq::Response, ureq::Error>) -> R<ureq::Response> {
    match r {
        Ok(r) if (200..300).contains(&r.status()) => Ok(r),
        Err(ureq::Error::Status(429, _)) => Err("服务商限流或配额不足，请稍后重试".into()),
        Err(ureq::Error::Status(n @ 500..=599, _)) => {
            Err(format!("服务商暂不可用 · HTTP {n}").into())
        }
        Err(ureq::Error::Status(n, _)) => {
            Err(format!("服务返回 HTTP {n}，请检查密钥、模型和配额").into())
        }
        _ => Err("无法连接服务，请检查网络、地址和系统时间".into()),
    }
}
pub fn transcribe(cfg: &V, pcm: &[i16]) -> R<String> {
    let m = field(cfg, "asr_model");
    let mut body=format!("--catboundary\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{m}\r\n--catboundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n").into_bytes();
    body.extend(voice_core::audio::wav(pcm));
    body.extend(b"\r\n--catboundary--\r\n");
    let response = check(
        post(cfg, "asr")?
            .set("Content-Type", "multipart/form-data; boundary=catboundary")
            .send_bytes(&body),
    )?;
    let v: V = serde_json::from_reader(response.into_reader().take(128 * 1024)).map_err(|e| {
        if e.is_eof() {
            "语音识别回复被截断"
        } else {
            "语音识别回复格式无效"
        }
    })?;
    if !v["text"].is_string() {
        return Err("识别服务没有返回文字字段".into());
    }
    Ok(field(&v, "text").trim().into())
}
pub fn synth(cfg: &V, s: &str) -> R<(Vec<i16>, u32)> {
    synth_with_timeout(cfg, s, Duration::from_secs(45))
}
pub fn synth_with_timeout(cfg: &V, s: &str, timeout: Duration) -> R<(Vec<i16>, u32)> {
    let r = check(post(cfg, "tts")?.timeout(timeout).send_json(
        json!({"model":cfg["tts_model"],"input":s,"voice":cfg["speaker"],"response_format":"mp3"}),
    ))?;
    let mut bytes = vec![];
    r.into_reader().take(5_000_001).read_to_end(&mut bytes)?;
    if bytes.len() > 5_000_000 || bytes.is_empty() {
        return Err("合成音频为空或超出单段上限".into());
    }
    Ok(voice_core::audio::decode(bytes)?)
}
#[derive(Default)]
pub struct Reply {
    saw_reasoning: bool,
    pub text: String,
    pub tools: Vec<V>,
}
fn read_events(reader: impl Read, mut token: impl FnMut(&str) -> R<()>) -> R<Reply> {
    // Service metadata repeats on every delta. Limit the wire, a single
    // event and the accumulated tool arguments independently.
    const MAX_WIRE: u64 = 32 * 1024 * 1024;
    const MAX_LINE: u64 = 1024 * 1024;
    const MAX_TOOLS: usize = 1024 * 1024;
    let mut remaining = MAX_WIRE;
    let mut tool_bytes = 0;
    let mut input = BufReader::new(reader);
    let mut line = Vec::new();
    let mut reply = Reply::default();
    let mut finished = false;
    loop {
        line.clear();
        let count = input
            .by_ref()
            .take(remaining.min(MAX_LINE) + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| "模型连接中断或超时，未收到完整回复")? as u64;
        if count == 0 {
            break;
        }
        if count > remaining || count > MAX_LINE {
            return Err("模型响应数据过多，请分段生成或缩短内容".into());
        }
        remaining -= count;
        let Some(payload) = line.strip_prefix(b"data:") else {
            continue;
        };
        let payload = payload.trim_ascii();
        if payload.is_empty() {
            continue;
        }
        if payload == b"[DONE]" {
            finished = true;
            break;
        }
        let v: V = serde_json::from_slice(payload).map_err(|e| {
            if e.is_eof() {
                "模型回复在传输中被截断，本次不完整的操作未执行"
            } else {
                "模型返回的流式数据格式无效，请检查对话接口"
            }
        })?;
        if v.get("error").is_some() {
            if reply.text.is_empty()
                && reply.tools.is_empty()
                && !reply.saw_reasoning
                && routing::billing(&v)
            {
                return Err(routing::Balance.into());
            }
            return Err("模型服务中途返回错误".into());
        }
        let choice = &v["choices"][0];
        let d = &choice["delta"];
        reply.saw_reasoning |= !field(d, "reasoning_content").is_empty();
        let t = field(d, "content");
        if !t.is_empty() {
            token(t)?;
            reply.text.push_str(t)
        }
        if let Some(list) = d["tool_calls"].as_array() {
            for c in list {
                let i = match c.get("index") {
                    Some(i) => i.as_u64().ok_or("错误的工具调用序号")? as usize,
                    None if list.len() == 1 => 0,
                    _ => return Err("并列工具缺少序号".into()),
                };
                if i > 7 {
                    return Err("工具调用过多".into());
                }
                while reply.tools.len() <= i {
                    reply.tools.push(
                        json!({"id":"","type":"function","function":{"name":"","arguments":""}}),
                    )
                }
                let a = &mut reply.tools[i];
                if c["id"].is_string() {
                    if !field(a, "id").is_empty() && a["id"] != c["id"] {
                        return Err("工具调用编号冲突".into());
                    }
                    a["id"] = c["id"].clone()
                }
                for k in ["name", "arguments"] {
                    let part = field(&c["function"], k);
                    tool_bytes += part.len();
                    if tool_bytes > MAX_TOOLS {
                        return Err("模型返回的操作参数过长，请拆分任务".into());
                    }
                    if let V::String(value) = &mut a["function"][k] {
                        value.push_str(part);
                    }
                }
            }
        }
        match field(choice, "finish_reason") {
            "stop" | "tool_calls" => finished = true,
            "length" | "content_filter" => return Err("模型没有生成完整回复".into()),
            _ => {}
        }
    }
    if !finished {
        return Err("模型响应中断".into());
    }
    Ok(reply)
}

#[test]
fn incomplete_stream_cannot_dispatch_partial_calls() {
    let first = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0}]}}]}\r\n\r\n";
    for (tail, reason) in [
        ("data: {\"content\":\"unfinished", "截断"),
        ("data: broken\n\n", "格式无效"),
        ("", "响应中断"),
    ] {
        let err = read_events(format!("{first}{tail}").as_bytes(), |_| Ok(()))
            .err()
            .unwrap();
        assert!(err.to_string().contains(reason));
    }
    let oversized = " ".repeat(1024 * 1024 + 1);
    assert!(read_events(oversized.as_bytes(), |_| Ok(()))
        .err()
        .unwrap()
        .to_string()
        .contains("过多"));
}
#[test]
fn stream_fragments() -> R<()> {
    let mut data = String::new();
    for part in [
        json!({"content":"好"}),
        json!({"tool_calls":[{"index":0,"id":"call","function":{"name":"remember","arguments":"{"}}]}),
        json!({"tool_calls":[{"index":0,"function":{"arguments":"}"}}]}),
    ] {
        data += &format!("data: {}\n\n", json!({"choices":[{"delta":part}]}));
    }
    assert!(read_events(data.as_bytes(), |_| Ok(())).is_err());
    data += "data: [DONE]\n";
    let r = read_events(data.as_bytes(), |_| Ok(()))?;
    assert_eq!(r.text, "好");
    assert_eq!(r.tools[0]["function"]["arguments"], "{}");
    Ok(())
}

#[test]
fn long_stream_preserves_a_small_file_across_the_old_cutoff() -> R<()> {
    // A short fragment can carry hundreds of bytes of envelope and reasoning.
    let event = |part: &str| {
        let chunk = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":part}}]}}],"model":"m".repeat(200)});
        format!("data: {chunk}\n\n")
    };
    let mut stream = event(r#"{"content":""#);
    let fragment = event("ab");
    let n = (1_998_000 - stream.len()) / fragment.len();
    stream.push_str(&fragment.repeat(n));
    // Align a normal JSON string with byte 2,000,000 (column 233 after "data:").
    let padding = 2_000_000 - stream.len() - "data:".len() - 233;
    stream.push_str(&format!(":{}\n\n", " ".repeat(padding - 3)));
    stream.push_str(&event(r#"完成"}"#));
    stream.push_str("data: [DONE]\n\n");
    let reply = read_events(stream.as_bytes(), |_| Ok(()))?;
    let args: V = serde_json::from_str(field(&reply.tools[0]["function"], "arguments"))?;
    assert_eq!(args["content"], format!("{}完成", "ab".repeat(n)));
    Ok(())
}

// Network threads own only the HTTP payload and a bounded output channel.
// A stalled read can outlive cancellation, never the admission slot for the
// foreground turn. Detached responses have no path to the executor.
#[derive(Default)]
pub struct ModelClient {
    routing: Mutex<routing::State>,
    pending: Arc<AtomicUsize>,
    retries: AtomicU64,
    failures: AtomicU64,
    completed: AtomicU64,
}
struct Permit(Arc<AtomicUsize>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}
enum Part {
    Token(String),
    Transient,
    End(R<Reply>),
}
fn transient(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::Status(502..=504, _) => true,
        ureq::Error::Transport(t) => matches!(
            t.kind(),
            ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed
        ),
        _ => false,
    }
}
impl ModelClient {
    pub fn health(&self) -> V {
        json!({"routing":self.routing.lock().unwrap().health(),"pending":self.pending.load(SeqCst),"retries":self.retries.load(SeqCst),
               "failures":self.failures.load(SeqCst),"completed":self.completed.load(SeqCst)})
    }
    fn start(
        &self,
        route: &Route<'_>,
        msg: &[V],
        tools: &[V],
        timeout: Duration,
        can_retry: bool,
    ) -> R<mpsc::Receiver<Part>> {
        self.pending
            .try_update(SeqCst, SeqCst, |n| (n < 8).then_some(n + 1))
            .map_err(|_| "等待网络结束的请求过多，请稍后再试")?;
        let permit = Permit(self.pending.clone());
        let (send, recv) = mpsc::sync_channel(32);
        let (request, body) = route.build(self, msg, tools)?;
        let request = request.timeout(timeout);
        thread::Builder::new()
            .name("model-http".into())
            .spawn(move || {
                let _permit = permit;
                let response = request.send_json(body);
                if can_retry && response.as_ref().is_err_and(transient) {
                    let _ = send.send(Part::Transient);
                    return;
                }
                let result = routing::checked(response).and_then(|r| {
                    read_events(r.into_reader(), |s| {
                        send.send(Part::Token(s.to_owned()))
                            .map_err(|_| "请求已取消".into())
                    })
                });
                let _ = send.send(Part::End(result));
            })?;
        Ok(recv)
    }
    pub fn stream(
        &self,
        route: &mut Route<'_>,
        msg: &[V],
        tools: &[V],
        mut token: impl FnMut(&str) -> R<()>,
        timeout: Duration,
        current: impl Fn() -> bool,
    ) -> R<Reply> {
        let start = std::time::Instant::now();
        let left = || timeout.saturating_sub(start.elapsed());
        let after_tools = msg.iter().any(|m| m["role"] == "tool");
        // Retry a failed handshake only. Never replay a tool result, a
        // partially streamed reply, an auth/quota error or an expired turn.
        let can_retry = msg.last().is_some_and(|m| m["role"] == "user") && !after_tools;
        if !current() {
            return Err("已取消".into());
        }
        let mut recv = self.start(route, msg, tools, timeout, can_retry)?;
        let mut poll = std::time::Instant::now();
        let result = loop {
            let remaining = left();
            if remaining.is_zero() {
                break Err("模型连接中断或超时，未收到完整回复".into());
            }
            if poll.elapsed() >= Duration::from_millis(80) {
                if !current() {
                    return Err("已取消".into());
                }
                poll = std::time::Instant::now();
            }
            match recv.recv_timeout(remaining.min(Duration::from_millis(80))) {
                Ok(Part::Token(s)) => token(&s)?,
                Ok(Part::Transient) => {
                    if left() <= Duration::from_millis(400) {
                        break Err("模型暂不可用，请稍后再试".into());
                    }
                    for _ in 0..5 {
                        thread::sleep(Duration::from_millis(60));
                        if !current() {
                            return Err("已取消".into());
                        }
                    }
                    let budget = left();
                    if budget.is_zero() {
                        break Err("模型连接超时".into());
                    }
                    recv = self.start(route, msg, tools, budget, false)?;
                    self.retries.fetch_add(1, SeqCst);
                }
                Ok(Part::End(Err(e))) if e.is::<routing::Balance>() => {
                    if !current() {
                        return Err("已取消".into());
                    }
                    if let Err(err) = route.switch(self, after_tools) {
                        break Err(err);
                    }
                    let budget = left();
                    if budget.is_zero() {
                        break Err("模型连接超时".into());
                    }
                    recv = self.start(route, msg, tools, budget, false)?;
                }
                Ok(Part::End(Ok(r))) if route.summary_only && !r.tools.is_empty() => {
                    break Err("切换后的模型只允许汇总，未重复执行工具".into())
                }
                Ok(Part::End(r)) => break r,
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err("模型请求线程已停止".into()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        if !current() {
            return Err("已取消".into());
        }
        if result.is_ok() {
            route.success(self);
            self.completed.fetch_add(1, SeqCst);
        } else {
            self.failures.fetch_add(1, SeqCst);
        }
        result
    }
}

#[test]
fn stalled_provider_has_a_deadline_and_releases_permit() -> R<()> {
    let server = tiny_http::Server::http("127.0.0.1:0")?;
    let cfg = json!({"chat_url":format!("http://{}",server.server_addr()),"chat_key":"fixture"});
    let client = ModelClient::default();
    let result = client.stream(
        &mut client.route(&cfg, ""),
        &[],
        &[],
        |_| Ok(()),
        Duration::from_millis(200),
        || true,
    );
    assert!(result.is_err());
    drop(server);
    for _ in 0..200 {
        if client.pending.load(SeqCst) == 0 {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("超时请求仍占用网络名额".into())
}

#[test]
fn stream_rejects_conflicting_tool_ids_and_bad_indices() {
    for bad in [json!({"index":-1}), json!({"index":0,"id":"different"})] {
        let mut stream = String::new();
        for call in [json!({"index":0,"id":"original"}), bad] {
            let packet = json!({"choices":[{"delta":{"tool_calls":[call]}}]});
            stream += &format!("data: {packet}\n\n");
        }
        stream += "data: [DONE]\n\n";
        assert!(read_events(stream.as_bytes(), |_| Ok(())).is_err());
    }
}
