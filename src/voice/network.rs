//! Blocking HTTP may outlive a call. A cancelled request can finish on its own,
//! but it cannot hold up the next call or publish its result. Bound the number
//! of outstanding requests separately for file ASR and TTS, even on restarts.
use super::*;
use std::sync::mpsc::RecvTimeoutError;

pub(super) static ASR: AtomicUsize = AtomicUsize::new(0);
pub(super) static TTS: AtomicUsize = AtomicUsize::new(0);
pub(super) const POLL: Duration = Duration::from_millis(20);

struct Permit(&'static AtomicUsize);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

pub(super) fn request<T: Send + 'static>(
    running: &'static AtomicUsize,
    current: impl Fn() -> bool,
    work: impl FnOnce() -> R<T> + Send + 'static,
) -> R<T> {
    if !current() {
        return Err("语音请求已取消".into());
    }
    running
        .try_update(SeqCst, SeqCst, |n| (n < 3).then_some(n + 1))
        .map_err(|_| "上一批语音请求尚未结束，请稍后重试")?;
    let permit = Permit(running);
    let (done, reply) = mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || {
        let _permit = permit;
        let _ = done.send(work());
    })?;
    let start = Instant::now();
    while current() {
        match reply.recv_timeout(POLL) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Disconnected) => return Err("语音请求意外中断".into()),
            Err(RecvTimeoutError::Timeout) if start.elapsed() >= Duration::from_secs(46) => {
                return Err("语音请求超时".into());
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    Err("语音请求已取消".into())
}
