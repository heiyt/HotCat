//! Chat state has no dependency on HTTP, audio, the model or App.
//! Callers serialize transitions with dispatch. Reads only need a short
//! local lock. Never acquire a DB guard from inside a state lock.
use crate::{db, field, sources, Who, R, V};
use serde_json::json;
use std::sync::{
    atomic::{AtomicU64, Ordering::SeqCst},
    Arc, Mutex,
};
mod guest;
mod queue;
use guest::GuestSession;
use queue::TextQueue;

pub struct Input {
    pub cfg: V,
    pub chat: i64,
    pub user_msg: Option<i64>,
    pub history: Vec<V>,
}

// Speech workers can check the turn without accessing a chat or changing it.
pub struct Current(Arc<AtomicU64>);
impl Current {
    pub fn get(&self) -> u64 {
        self.0.load(SeqCst)
    }
}
pub struct Manager {
    current: Arc<AtomicU64>,
    epoch: AtomicU64,
    foreground: Mutex<Foreground>,
    guest: Mutex<GuestSession>,
}
#[derive(Default)]
struct Foreground {
    next: u64,
    queue: TextQueue,
    busy: bool,
    typed: bool,
    draft: String,
    who: String,
    warning: String,
}
impl Default for Manager {
    fn default() -> Self {
        Self {
            current: Arc::new(AtomicU64::new(1)),
            epoch: AtomicU64::new(0),
            foreground: Mutex::new(Foreground {
                next: 1,
                ..Default::default()
            }),
            guest: Default::default(),
        }
    }
}

impl Manager {
    pub fn observe(&self) -> Current {
        Current(self.current.clone())
    }
    pub fn current(&self) -> u64 {
        self.current.load(SeqCst)
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(SeqCst)
    }
    pub fn invalidate_voice(&self) {
        self.epoch.fetch_add(1, SeqCst);
        self.clear_guest();
    }
    pub fn clear_guest(&self) {
        self.guest.lock().unwrap().clear();
    }
    pub fn reset_guest_context(&self) {
        self.guest.lock().unwrap().reset_context();
    }
    pub fn timeline(&self, messages: Vec<V>) -> Vec<V> {
        self.guest.lock().unwrap().merge(messages)
    }
    pub fn guest_reply(
        &self,
        d: &db::Store,
        chat: i64,
        text: &str,
        web: Option<&sources::Sources>,
    ) -> R<()> {
        let mut guest = self.guest.lock().unwrap();
        let line = json!({"role":"assistant","content":text});
        if chat == 0 {
            guest.show(d, &line, web)?;
        }
        guest.context.push(line);
        Ok(())
    }
    pub fn temporary_pair(&self, d: &db::Store, user: &str, answer: &str) -> R<()> {
        let mut guest = self.guest.lock().unwrap();
        guest.show(d, &json!({"role":"user","content":user}), None)?;
        if !answer.is_empty() {
            guest.show(d, &json!({"role":"assistant","content":answer}), None)?;
        }
        Ok(())
    }
    pub fn prepare(
        &self,
        d: &db::Store,
        text: &str,
        who: Who,
        voice: bool,
        background: bool,
    ) -> R<Option<Input>> {
        let cfg = d.setting()?;
        if field(&cfg, "chat_key").trim().is_empty() {
            return Err("请先配置对话 API Key".into());
        }
        if who.personal() {
            self.reset_guest_context();
            if background && text.len() > 4096 {
                return Err("后台任务指令过长".into());
            }
            let (chat, msg) = d.start_turn(text, voice.then_some(who))?;
            if background {
                d.create_plan(
                    &db::Plan {
                        kind: "后台任务".into(),
                        text: text.into(),
                        ..Default::default()
                    },
                    chat,
                    "chat",
                )?;
                return Ok(None);
            }
            Ok(Some(Input {
                cfg,
                chat,
                user_msg: Some(msg),
                history: d.history(chat, db::RECENT_MESSAGES)?,
            }))
        } else {
            let (chat, msg, history) =
                self.guest
                    .lock()
                    .unwrap()
                    .begin(d, text, cfg["save_guest_voice"] == true)?;
            Ok(Some(Input {
                cfg,
                chat,
                user_msg: msg,
                history,
            }))
        }
    }
    pub fn advance(&self, ticket: Option<u64>, start: Option<(Who, bool)>) -> u64 {
        let mut f = self.foreground.lock().unwrap();
        let rev = ticket.unwrap_or_else(|| {
            f.next += 1;
            f.next
        });
        if ticket.is_none() {
            let dropped = f.queue.cancel();
            f.warning = if dropped > 0 && start.is_some_and(|(_, voice)| voice) {
                format!("语音已打断文字对话，取消了 {dropped} 条排队消息。")
            } else {
                String::new()
            };
        }
        f.busy = start.is_some();
        f.typed = start.is_some_and(|(_, voice)| !voice);
        if let Some((who, _)) = start {
            f.who = who.label().into();
        }
        f.draft.clear();
        self.current.store(rev, SeqCst);
        rev
    }
    pub fn text_active(&self) -> bool {
        let f = self.foreground.lock().unwrap();
        f.typed && (f.busy || f.queue.has_pending())
    }
    pub fn busy(&self) -> bool {
        self.foreground.lock().unwrap().busy
    }
    pub fn activity(&self) -> (bool, bool) {
        let f = self.foreground.lock().unwrap();
        (f.busy, f.typed)
    }
    pub fn label_if_idle(&self, label: &str) -> bool {
        let mut f = self.foreground.lock().unwrap();
        if f.busy {
            return false;
        }
        if f.who != label {
            label.clone_into(&mut f.who);
        }
        true
    }
    pub fn set_draft(&self, rev: u64, text: String) -> bool {
        let mut f = self.foreground.lock().unwrap();
        if self.current() != rev {
            return false;
        }
        f.draft = text;
        true
    }
    #[cfg(test)]
    pub fn draft(&self) -> String {
        self.foreground.lock().unwrap().draft.clone()
    }
    pub fn try_enqueue(&self, text: &str) -> R<Option<u64>> {
        let mut f = self.foreground.lock().unwrap();
        if !f.busy || !f.typed {
            return Ok(None);
        }
        let id = f.next + 1;
        f.queue.enqueue(id, text)?;
        f.next = id;
        Ok(Some(id))
    }
    pub fn edit(&self, turn: u64, old: &str, new: Option<&str>) -> R<()> {
        self.foreground.lock().unwrap().queue.change(turn, old, new)
    }
    pub fn result(&self, turn: u64) -> R<Option<i64>> {
        let f = self.foreground.lock().unwrap();
        f.queue.result(turn, f.busy && self.current() == turn)
    }
    pub fn forget_results(&self) {
        self.foreground.lock().unwrap().queue = TextQueue::default();
    }
    pub fn committed(&self, rev: u64, message: Option<i64>) {
        let mut f = self.foreground.lock().unwrap();
        if self.current() != rev {
            return;
        }
        if let Some(id) = message {
            f.queue.record(rev, Ok(id));
        }
        f.draft.clear();
        f.busy = f.queue.has_pending();
    }
    pub fn complete(&self, rev: u64, failure: Option<&str>) -> Option<(u64, String)> {
        let mut f = self.foreground.lock().unwrap();
        if self.current() != rev {
            return None;
        }
        f.draft.clear();
        if let Some(error) = failure {
            if f.typed {
                f.queue.record(rev, Err(error.into()));
                if f.queue.has_pending() {
                    f.warning = format!("队列中有消息未完成：{error}。已继续处理下一条。");
                }
            }
        }
        f.busy = f.queue.has_pending();
        f.queue.pop()
    }
    pub fn handoff_failed(&self, id: u64, error: &str) {
        let mut f = self.foreground.lock().unwrap();
        f.busy = false;
        f.warning = error.into();
        f.queue.record(id, Err(error.into()));
        while let Some((waiting, _)) = f.queue.pop() {
            f.queue.record(waiting, Err(error.into()));
        }
    }
    pub fn snapshot(&self, v: &mut V, base: String, full: bool, since: &V) -> String {
        let guest = self.guest.lock().unwrap().revision;
        let f = self.foreground.lock().unwrap();
        let rev = format!("{base}-{guest}-{}", f.queue.revision());
        v["revision"] = json!(rev);
        v["live"]["turn"] = json!(self.current());
        v["live"]["busy"] = json!(f.busy);
        v["live"]["draft"] = json!(f.draft);
        v["live"]["who"] = json!(f.who);
        v["live"]["queue_warning"] = json!(f.warning);
        if full && *since != rev {
            v["queued"] = f.queue.snapshot();
            v["queueTurns"] = f.queue.ids();
        }
        rev
    }
}

// Return whether the caller must invalidate pending approvals and playback.
pub fn select(d: &db::Store, id: i64, delete: bool) -> R<bool> {
    let current = d.active()?;
    if !delete {
        if current == id && id != 0 {
            return Ok(false);
        }
        d.select(id)?;
        return Ok(true);
    }
    let tx = d.0.unchecked_transaction()?;
    if id == current {
        d.select(0)?;
    }
    tx.execute("DELETE FROM chats WHERE id=?", [id])?;
    tx.commit()?;
    Ok(current == id)
}

#[test]
fn stale_workers_cannot_advance_new_queue() -> R<()> {
    let s = Manager::default();
    let old = s.advance(None, Some((Who::Admin, false)));
    let pending = s.try_enqueue("一")?.unwrap();
    assert_eq!(s.current(), old);
    let new = s.advance(None, Some((Who::Admin, false)));
    let next = s.try_enqueue("二")?.unwrap();
    assert!(!s.set_draft(old, "迟到".into()));
    assert_eq!(s.complete(old, Some("过时错误")), None);
    assert!(s.result(pending).is_err());
    assert!(s.text_active());
    s.committed(new, Some(10));
    assert_eq!(s.complete(new, None), Some((next, "二".into())));
    assert_eq!(s.result(new)?, Some(10));
    Ok(())
}

#[test]
fn failed_handoff_reports_each_ticket_and_releases_foreground() -> R<()> {
    let s = Manager::default();
    let first = s.advance(None, Some((Who::Admin, false)));
    let second = s.try_enqueue("二")?.unwrap();
    let third = s.try_enqueue("三")?.unwrap();
    s.committed(first, Some(17));
    assert_eq!(s.complete(first, None), Some((second, "二".into())));
    s.advance(Some(second), Some((Who::Admin, false)));
    s.handoff_failed(second, "无法启动对话线程");
    assert!(!s.text_active());
    assert_eq!(s.result(first)?, Some(17));
    for id in [second, third] {
        assert_eq!(s.result(id).unwrap_err().to_string(), "无法启动对话线程");
    }
    assert!(s.try_enqueue("四")?.is_none());
    Ok(())
}

#[test]
fn voice_takeover_reports_cancelled_messages() -> R<()> {
    let s = Manager::default();
    s.advance(None, Some((Who::Admin, false)));
    let one = s.try_enqueue("一")?.unwrap();
    let two = s.try_enqueue("二")?.unwrap();
    s.advance(None, Some((Who::Owner, true)));
    for id in [one, two] {
        assert!(s.result(id).unwrap_err().to_string().contains("取消"));
    }
    let mut state = json!({"live":{}});
    s.snapshot(&mut state, String::new(), true, &V::Null);
    assert!(field(&state["live"], "queue_warning").contains("2 条"));
    Ok(())
}
