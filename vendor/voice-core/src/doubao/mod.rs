//! One SAUC WebSocket per utterance. The caller owns the capture clock,
//! cancellation and the deadline for the entire task, including DNS.
mod connect;
mod packet;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tests;

use crate::{Result, STREAM_CHUNK as CHUNK};
use std::{
    io::ErrorKind,
    net::{SocketAddr, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::{stream::MaybeTlsStream, Error, Message, WebSocket};

type Cloud = WebSocket<MaybeTlsStream<TcpStream>>;
const NETWORK: &str = "豆包流式识别连接中断，请重试";
const CANCELLED: &str = "豆包流式识别已取消";
const FRAME: usize = 320;

pub enum Input {
    Audio(Vec<i16>),
    Finish,
}

/// Apps supply their existing DNS resolver. TLS always uses the service host.
pub enum Target {
    Service(fn() -> Result<Vec<SocketAddr>>),
    #[cfg(any(test, feature = "test-support"))]
    Loopback(SocketAddr),
}

/// Some callers use a no-speech result to resume interrupted playback.
/// Others report the provider code to the caller.
#[derive(Clone, Copy)]
pub enum Silence {
    NoSpeech,
    WithCode,
}

pub fn recognize(
    target: Target,
    silence: Silence,
    key: &str,
    input: Receiver<Input>,
    cancelled: &AtomicBool,
) -> Result<String> {
    let ws = connect::open(key, cancelled, target)?;
    stream(ws, input, cancelled, silence)
}

// Tungstenite buffers an incomplete frame on WouldBlock. Flush it later;
// re-sending the message would duplicate audio.
fn send(ws: &mut Cloud, message: Message) -> Result<()> {
    match ws.send(message) {
        Ok(()) => Ok(()),
        Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        _ => Err(NETWORK.into()),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Opening,
    Sending,
    Finishing,
}

impl Phase {
    fn timeout(self) -> Duration {
        Duration::from_secs(match self {
            Self::Opening => 5,
            Self::Sending => 3,
            Self::Finishing => 7,
        })
    }
}

struct Upload {
    buffer: Vec<i16>,
    sequence: i32,
    next: Instant,
}

impl Upload {
    fn new() -> Self {
        Self {
            buffer: Vec::with_capacity(CHUNK + FRAME),
            sequence: 2, // The configuration request was number 1.
            next: Instant::now(),
        }
    }

    // Each successful write advances the caller's watchdog. Only a Finish
    // from the capture loop can complete a turn, never an empty channel.
    fn poll(&mut self, ws: &mut Cloud, input: &Receiver<Input>) -> Result<Option<Phase>> {
        if self.buffer.len() < CHUNK {
            match input.try_recv() {
                Ok(Input::Audio(samples)) => {
                    if samples.is_empty() || samples.len() > CHUNK {
                        return Err("豆包流式识别音频分包异常".into());
                    }
                    self.buffer.extend(samples);
                }
                Ok(Input::Finish) => {
                    if self.buffer.is_empty() {
                        return Err(crate::NO_SPEECH.into());
                    }
                    send(ws, packet::audio(-self.sequence, &self.buffer))?;
                    return Ok(Some(Phase::Finishing));
                }
                Err(TryRecvError::Disconnected) => return Err(CANCELLED.into()),
                Err(TryRecvError::Empty) => return Ok(None),
            }
        }
        let now = Instant::now();
        if self.buffer.len() < CHUNK || now < self.next {
            return Ok(None);
        }
        // Reserve a real 20 ms frame for the negative final packet even
        // when the utterance ends on an exact chunk boundary.
        let count = (self.buffer.len() - FRAME).min(CHUNK);
        send(ws, packet::audio(self.sequence, &self.buffer[..count]))?;
        self.buffer.drain(..count);
        self.sequence += 1;
        // Limit catch-up after connect. Steady-state pacing is 200 ms.
        self.next = now + Duration::from_millis(100);
        Ok(Some(Phase::Sending))
    }
}

fn stream(
    mut ws: Cloud,
    input: Receiver<Input>,
    cancelled: &AtomicBool,
    silence: Silence,
) -> Result<String> {
    if cancelled.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    send(&mut ws, packet::start())?;
    let mut phase = Phase::Opening;
    let mut transcript = packet::Transcript::new(silence);
    let mut upload = Upload::new();
    let mut deadline = Instant::now() + phase.timeout();
    while !cancelled.load(Ordering::Acquire) {
        // bigmodel_async only replies when the text changes. Do not wait for
        // individual audio acknowledgements or count unchanged text as idle.
        for _ in 0..8 {
            let data = match ws.read() {
                Ok(Message::Binary(data)) => data,
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => break,
                _ => return Err(NETWORK.into()),
            };
            if transcript.accept(&data)? {
                if phase != Phase::Finishing {
                    return Err("豆包流式识别提前结束，请重试".into());
                }
                let _ = ws.close(None);
                return Ok(transcript.text);
            }
            if phase == Phase::Opening {
                phase = Phase::Sending;
                deadline = Instant::now() + phase.timeout();
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(match phase {
                Phase::Opening => "豆包流式识别初始化超时",
                Phase::Sending => "豆包流式识别音频上传中断",
                Phase::Finishing => "豆包流式识别等待最终结果超时",
            }
            .into());
        }
        let writable = match ws.flush() {
            Ok(()) => true,
            Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => false,
            _ => return Err(NETWORK.into()),
        };
        if phase == Phase::Sending && writable && !cancelled.load(Ordering::Acquire) {
            if let Some(sent) = upload.poll(&mut ws, &input)? {
                phase = sent;
                deadline = now + phase.timeout();
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    Err(CANCELLED.into())
}
