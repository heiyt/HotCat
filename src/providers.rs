use super::*;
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
    let v: V = serde_json::from_reader(response.into_reader().take(128 * 1024))?;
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
    r.into_reader().take(5_000_000).read_to_end(&mut bytes)?;
    Ok(voice_core::audio::decode(bytes)?)
}
#[derive(Default)]
pub struct Reply {
    pub text: String,
    pub tools: Vec<V>,
}
fn read_events(reader: impl Read, mut token: impl FnMut(&str) -> R<()>) -> R<Reply> {
    let mut reply = Reply::default();
    let mut finished = false;
    for line in BufReader::new(reader.take(2_000_000)).lines() {
        let line = line?;
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        if payload.trim() == "[DONE]" {
            finished = true;
            break;
        }
        let v: V = serde_json::from_str(payload)?;
        if v.get("error").is_some() {
            return Err("模型服务中途返回错误".into());
        }
        let choice = &v["choices"][0];
        let d = &choice["delta"];
        let t = field(d, "content");
        if !t.is_empty() {
            token(t)?;
            reply.text.push_str(t)
        }
        if let Some(list) = d["tool_calls"].as_array() {
            for c in list {
                let i = c["index"].as_u64().unwrap_or(0) as usize;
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
                    a["id"] = c["id"].clone()
                }
                for k in ["name", "arguments"] {
                    a["function"][k] = json!(format!(
                        "{}{}",
                        field(&a["function"], k),
                        field(&c["function"], k)
                    ));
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
pub fn chat(cfg: &V, msg: &[V], tools: &[V], token: impl FnMut(&str) -> R<()>) -> R<Reply> {
    chat_with_timeout(cfg, msg, tools, token, Duration::from_secs(45))
}
pub fn chat_with_timeout(
    cfg: &V,
    msg: &[V],
    tools: &[V],
    token: impl FnMut(&str) -> R<()>,
    timeout: Duration,
) -> R<Reply> {
    let mut body = json!({"model":cfg["model"],"messages":msg,"stream":true});
    if !tools.is_empty() {
        body["tools"] = V::Array(tools.to_vec())
    }
    let r = check(post(cfg, "chat")?.timeout(timeout).send_json(body))?;
    read_events(r.into_reader(), token)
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
