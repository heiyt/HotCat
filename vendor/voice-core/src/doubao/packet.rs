//! Doubao SAUC v3 uses big-endian lengths and sequence numbers, but PCM16LE
//! audio. We request uncompressed, cumulative JSON results (result_type=full).
use super::Silence;
use crate::Result;
use serde_json::{json, Value};
use tungstenite::Message;

const INVALID: &str = "豆包流式识别返回的数据格式异常";
const SEQUENCE: u8 = 1;
const LAST: u8 = 2;
const EVENT: u8 = 4;

fn header(kind: u8, format: u8, seq: i32, size: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(12 + size);
    let flags = SEQUENCE | if seq < 0 { LAST } else { 0 };
    data.extend([0x11, kind << 4 | flags, format << 4, 0]);
    data.extend(seq.to_be_bytes());
    data.extend((size as u32).to_be_bytes());
    data
}

pub(super) fn start() -> Message {
    let body = json!({
        "user": {"uid": "hotdog"},
        "audio": {"format": "pcm", "codec": "raw", "rate": 16000, "bits": 16, "channel": 1},
        "request": {
            "model_name": "bigmodel", "result_type": "full",
            "enable_nonstream": false, "show_utterances": true,
            "enable_itn": true, "enable_punc": true
        }
    })
    .to_string();
    let mut data = header(1, 1, 1, body.len());
    data.extend_from_slice(body.as_bytes());
    Message::binary(data)
}

pub(super) fn audio(seq: i32, samples: &[i16]) -> Message {
    let mut data = header(2, 0, seq, samples.len() * 2);
    data.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    Message::binary(data)
}

// Do not include the remote message or request headers in user-visible errors.
pub(super) fn problem(code: u32, silence: Silence) -> String {
    let reason = match code {
        401 | 403 => "鉴权失败，请检查豆包语音密钥和流式语音识别 2.0 开通状态",
        429 | 55000031 => "服务繁忙或请求超限，请稍后再试",
        45000001 => "请求参数无效",
        45000002 | 20000003 => match silence {
            Silence::NoSpeech => return crate::NO_SPEECH.into(),
            Silence::WithCode => crate::NO_SPEECH,
        },
        45000081 => "音频上传超时",
        45000091 => "已结束，请重新开始",
        45000151 => "音频格式异常",
        55001010 => "处理超时，请重试",
        _ => "服务请求失败",
    };
    format!("豆包流式识别{reason}（{code}）")
}

fn number(data: &mut &[u8]) -> Result<u32> {
    let (bytes, rest) = data.split_first_chunk::<4>().ok_or(INVALID)?;
    *data = rest;
    Ok(u32::from_be_bytes(*bytes))
}

fn response(data: &[u8], silence: Silence) -> Result<(bool, Value)> {
    let [version, kind, format, _] = *data.first_chunk::<4>().ok_or(INVALID)?;
    let size = usize::from(version & 15) * 4;
    if version >> 4 != 1 || size < 4 || kind & 8 != 0 {
        return Err(INVALID.into());
    }
    let mut body = data.get(size..).ok_or(INVALID)?;
    if kind & SEQUENCE != 0 {
        number(&mut body)?;
    }
    if kind & EVENT != 0 {
        number(&mut body)?;
    }
    if kind >> 4 == 15 {
        return Err(problem(number(&mut body)?, silence));
    }
    if kind >> 4 != 9 || format != 0x10 || number(&mut body)? as usize != body.len() {
        return Err(INVALID.into());
    }
    let json: Value = serde_json::from_slice(body).map_err(|_| INVALID)?;
    if !json.is_object() {
        return Err(INVALID.into());
    }
    if let Some(code) = json.get("code") {
        let code = code
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .or_else(|| code.as_str()?.parse().ok())
            .ok_or(INVALID)?;
        if !matches!(code, 0 | 20000000) {
            return Err(problem(code, silence));
        }
    }
    // The protocol uses the LAST flag, not the sign of the response sequence.
    Ok((kind & LAST != 0, json))
}

pub(super) struct Transcript {
    pub text: String,
    silence: Silence,
}

impl Transcript {
    pub fn new(silence: Silence) -> Self {
        Self {
            text: String::new(),
            silence,
        }
    }

    /// A definite sentence is not the end of the stream. Later cumulative
    /// results supersede it. Never commit an interim hypothesis on disconnect.
    pub fn accept(&mut self, data: &[u8]) -> Result<bool> {
        let (last, body) = response(data, self.silence)?;
        let result = &body["result"];
        let result = result
            .as_array()
            .and_then(|items| items.first())
            .unwrap_or(result);
        if let Some(value) = result.get("text") {
            let text = value.as_str().ok_or(INVALID)?.trim();
            let stable = result["utterances"].as_array().is_some_and(|items| {
                !items.is_empty() && items.iter().all(|u| u["definite"] == true)
            });
            self.text.clear();
            if last || stable {
                if text.chars().nth(3000).is_some() {
                    return Err("消息不能超过 3000 字".into());
                }
                self.text.push_str(text);
            }
        }
        Ok(last)
    }
}
