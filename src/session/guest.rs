//! Temporary messages belong to the current call, never to private model history.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct GuestSession {
    pub(super) context: Vec<V>,
    pub revision: u64,
    temporary: VecDeque<V>,
}
impl GuestSession {
    pub fn clear(&mut self) {
        self.context.clear();
        self.temporary.clear();
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn reset_context(&mut self) {
        self.context.clear();
    }
    pub(super) fn show(
        &mut self,
        db: &db::Store,
        line: &V,
        web: Option<&sources::Sources>,
    ) -> R<()> {
        // Anchor each transient line after the last stored message, including when
        // the first typed message creates a chat partway through a call.
        let mut item = line.clone();
        item["after"] = json!(db.last_message()?);
        item["voice"] = json!(Who::Guest.label());
        item["temporary"] = json!(true);
        if let Some(web) = web {
            item["web"] = serde_json::to_value(web)?;
        }
        self.temporary.push_back(item);
        self.revision = self.revision.wrapping_add(1);
        if self.temporary.len() > 200 {
            self.temporary.pop_front();
        }
        Ok(())
    }
    pub fn merge(&self, mut messages: Vec<V>) -> Vec<V> {
        if !self.temporary.is_empty() {
            messages.extend(self.temporary.iter().cloned());
            // Stable order keeps the stored anchor first and preserves spoken order.
            messages.sort_by_key(|m| m["id"].as_i64().or_else(|| m["after"].as_i64()));
            messages.drain(..messages.len().saturating_sub(200));
        }
        messages
    }
    pub(super) fn begin(
        &mut self,
        db: &db::Store,
        text: &str,
        save: bool,
    ) -> R<(i64, Option<i64>, Vec<V>)> {
        let line = json!({"role":"user","content":text});
        let (chat, msg) = if save {
            let (chat, msg) = db.start_turn(text, Some(Who::Guest))?;
            (chat, Some(msg))
        } else {
            self.show(db, &line, None)?;
            (0, None)
        };
        self.context.push(line);
        if self.context.len() > 12 {
            self.context.drain(..2);
        }
        Ok((chat, msg, self.context.clone()))
    }
}
