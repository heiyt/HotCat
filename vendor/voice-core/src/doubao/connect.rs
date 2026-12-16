use super::{Cloud, Target, NETWORK};
use crate::Result;
use std::{
    net::{SocketAddr, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use tungstenite::{
    client::IntoClientRequest, client_tls_with_config, http::HeaderValue,
    protocol::WebSocketConfig, stream::MaybeTlsStream, Error, HandshakeError,
};

const PATH: &str = "/api/v3/sauc/bigmodel_async";
const RESOURCE: &str = "volc.seedasr.sauc.duration";
const LIMIT: usize = 512 * 1024;

fn request_id() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| "无法生成豆包流式识别请求编号")?;
    let mut id = format!("{:032x}", u128::from_be_bytes(bytes));
    id.replace_range(12..13, "4");
    id.replace_range(16..17, "8");
    for i in [20, 16, 12, 8] {
        id.insert(i, '-');
    }
    Ok(id)
}

pub(super) fn open(key: &str, cancelled: &AtomicBool, target: Target) -> Result<Cloud> {
    if cancelled.load(Ordering::Acquire) {
        return Err(super::CANCELLED.into());
    }
    let key = key.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("请检查豆包流式识别 API Key".into());
    }
    let (url, addresses) = match target {
        Target::Service(resolve) => (format!("wss://openspeech.bytedance.com{PATH}"), resolve()?),
        #[cfg(any(test, feature = "test-support"))]
        Target::Loopback(addr) => {
            if !addr.ip().is_loopback() {
                return Err("测试只允许本机服务".into());
            }
            (format!("ws://{addr}{PATH}"), vec![addr])
        }
    };

    let socket = dial(addresses, cancelled)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(super::CANCELLED.into());
    }
    let timeout = Some(Duration::from_secs(5));
    socket
        .set_nodelay(true)
        .and_then(|_| socket.set_read_timeout(timeout))
        .and_then(|_| socket.set_write_timeout(timeout))
        .map_err(|_| NETWORK)?;
    let mut request = url.into_client_request().map_err(|_| NETWORK)?;
    let headers = request.headers_mut();
    let mut key = HeaderValue::from_str(key).map_err(|_| "请检查豆包流式识别 API Key")?;
    key.set_sensitive(true);
    let id = HeaderValue::from_str(&request_id()?).map_err(|_| NETWORK)?;
    headers.insert("X-Api-Key", key);
    headers.insert("X-Api-Resource-Id", HeaderValue::from_static(RESOURCE));
    headers.insert("X-Api-Request-Id", id);

    // Keep TLS and Host on the fixed service address. Never follow redirects
    // with an API key or expose response bodies in a connection error.
    let config = WebSocketConfig::default()
        .max_message_size(Some(LIMIT))
        .max_frame_size(Some(LIMIT))
        .write_buffer_size(0)
        .max_write_buffer_size(LIMIT);
    let (cloud, _) =
        client_tls_with_config(request, socket, Some(config), None).map_err(|err| match err {
            HandshakeError::Failure(Error::Http(r)) => handshake_error(&r),
            _ => "无法连接豆包流式识别，请检查网络和系统时间".into(),
        })?;
    let socket = match cloud.get_ref() {
        MaybeTlsStream::Rustls(tls) => &tls.sock,
        MaybeTlsStream::Plain(socket) => socket,
        _ => return Err(NETWORK.into()),
    };
    socket.set_nonblocking(true).map_err(|_| NETWORK)?;
    Ok(cloud)
}

// A rejected handshake can echo credentials or other private data. Only
// classify known errors locally, never display the received text.
fn handshake_error(r: &tungstenite::http::Response<Option<Vec<u8>>>) -> String {
    let code = r.status().as_u16();
    if !matches!(code, 401 | 403) {
        return super::packet::problem(code.into(), super::Silence::WithCode);
    }
    let message = r
        .headers()
        .get("x-api-message")
        .map_or(&[][..], |v| v.as_bytes());
    let body = r.body().as_deref().unwrap_or_default();
    let detail = [message, body].concat().to_ascii_lowercase();
    let text = String::from_utf8_lossy(&detail);
    let contains = |keys: &[&str]| keys.iter().any(|s| text.contains(s));
    let advice = if contains(&[
        "not granted",
        "insufficient_permissions",
        "model_access_denied",
        "resource not authorized",
        "未开通",
    ]) {
        "缺少资源权限，请在密钥所属项目核对流式语音识别 2.0 小时版"
    } else if contains(&[
        "invalid_api_key",
        "missing_api_key",
        "invalid api key",
        "api key is invalid",
        "api key not found",
    ]) {
        "请检查豆包语音 API Key 是否有效"
    } else if contains(&["insufficient balance", "insufficient_balance", "欠费"]) {
        "请检查账户余额和服务状态"
    } else {
        "请检查豆包语音 API Key 和同一项目的流式语音识别 2.0 小时版权限"
    };
    format!("豆包流式识别被拒绝（HTTP {code}），{advice}")
}

fn dial(addresses: Vec<SocketAddr>, cancelled: &AtomicBool) -> Result<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(5);
    for addr in addresses {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || cancelled.load(Ordering::Acquire) {
            break;
        }
        if let Ok(s) = TcpStream::connect_timeout(&addr, remaining.min(Duration::from_secs(2))) {
            return Ok(s);
        }
    }
    Err("无法连接豆包流式识别，请检查网络".into())
}

#[test]
fn rejected_requests_show_safe_diagnostics_only() {
    for (header, body, hint) in [
        ("", "requested resource not granted", "缺少资源权限"),
        ("Invalid API Key", "", "是否有效"),
        ("", "Forbidden", "同一项目"),
    ] {
        let r = tungstenite::http::Response::builder()
            .status(403)
            .header("x-api-message", format!("{header} secret"))
            .body(Some(format!("{body} secret").into_bytes()))
            .unwrap();
        let error = handshake_error(&r);
        assert!(error.contains("403") && error.contains(hint));
        assert!(!error.contains("secret"));
    }
}
