//! A change signal, not an operation log. Clients always read authorized snapshots.
//! Producers only advance one counter. A slow reader never owns a producer lock.
use super::*;
use std::{
    io::Write,
    ops::Deref,
    sync::{Condvar, MutexGuard},
    time::Instant,
};

#[derive(Default)]
pub struct Bus {
    generation: Mutex<u64>,
    changed: Condvar,
    clients: AtomicUsize,
}
impl Bus {
    pub fn signal(&self) {
        let mut n = self.generation.lock().unwrap();
        *n = n.wrapping_add(1);
        self.changed.notify_all();
    }
    fn latest(&self, last: u64, timeout: Duration) -> u64 {
        let n = self.generation.lock().unwrap();
        *self
            .changed
            .wait_timeout_while(n, timeout, |v| *v == last)
            .unwrap()
            .0
    }
    pub fn subscribe(self: &Arc<Self>, req: tiny_http::Request) -> R<()> {
        if self
            .clients
            .try_update(SeqCst, SeqCst, |n| (n < 8).then_some(n + 1))
            .is_err()
        {
            req.respond(tiny_http::Response::from_string("busy").with_status_code(503))?;
            return Ok(());
        }
        let client = Subscription(self.clone());
        thread::Builder::new()
            .name("changes".into())
            .spawn(move || {
                if let Err(e) = client.stream(req.into_writer()) {
                    if !matches!(
                        e.kind(),
                        std::io::ErrorKind::BrokenPipe
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                    ) {
                        eprintln!("状态推送中断 · {e}");
                    }
                }
            })?;
        Ok(())
    }
}
struct Subscription(Arc<Bus>);
impl Drop for Subscription {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, SeqCst);
    }
}
impl Subscription {
    fn stream(&self, mut out: impl Write) -> std::io::Result<()> {
        // Use an explicit HTTP/1.1 chunk per signal. The standard response
        // reader buffers small events. No auth material ever goes into the URL.
        out.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nCache-Control: no-store, no-transform\r\nX-Accel-Buffering: no\r\n\r\n")?;
        let mut last = u64::MAX;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(55) {
            let n = self.0.latest(last, Duration::from_secs(5));
            let payload = if n == last {
                ": ping\n\n".to_owned()
            } else {
                format!("id: {n}\ndata: sync\n\n")
            };
            write!(out, "{:x}\r\n{payload}\r\n", payload.len())?;
            out.flush()?;
            last = n;
            thread::sleep(Duration::from_millis(90));
        }
        out.write_all(b"0\r\n\r\n")?;
        out.flush()
    }
}

/// Track committed writes at the storage boundary, including scheduler threads.
/// Rollbacks can cause an extra refresh, never an uncommitted snapshot.
pub struct StoreGuard<'a> {
    db: MutexGuard<'a, db::Store>,
    before: u64,
    changes: &'a Bus,
}
impl<'a> StoreGuard<'a> {
    pub fn new(db: MutexGuard<'a, db::Store>, changes: &'a Bus) -> Self {
        let before = db.0.total_changes();
        Self {
            db,
            before,
            changes,
        }
    }
}
impl Deref for StoreGuard<'_> {
    type Target = db::Store;
    fn deref(&self) -> &Self::Target {
        &self.db
    }
}
impl Drop for StoreGuard<'_> {
    fn drop(&mut self) {
        if self.before != self.db.0.total_changes() {
            self.changes.signal();
        }
    }
}

#[test]
fn notifications_coalesce_without_losing_latest_generation() {
    let b = Bus::default();
    for _ in 0..10000 {
        b.signal();
    }
    assert_eq!(b.latest(0, Duration::ZERO), 10000);
    assert_eq!(b.latest(10000, Duration::ZERO), 10000);
}
