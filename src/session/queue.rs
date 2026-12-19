//! Foreground text only. No replay after restart or a chat/identity change.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct TextQueue {
    generation: u64,
    waiting: VecDeque<(u64, String)>,
    // Keep only message ids (or failures) for delayed CLI polling.
    recent: VecDeque<(u64, Result<i64, String>)>,
}

impl TextQueue {
    pub(super) fn enqueue(&mut self, id: u64, text: &str) -> R<u64> {
        if self.waiting.len() >= 8 {
            return Err("已有 8 条消息排队，请稍后再发送".into());
        }
        self.generation += 1;
        self.waiting.push_back((id, text.into()));
        Ok(id)
    }
    pub(super) fn pop(&mut self) -> Option<(u64, String)> {
        let next = self.waiting.pop_front()?;
        self.generation += 1;
        Some(next)
    }
    pub fn cancel(&mut self) -> usize {
        self.generation += 1;
        let count = self.waiting.len();
        while let Some((id, _)) = self.waiting.pop_front() {
            self.record(id, Err("排队消息已取消".into()));
        }
        count
    }
    pub fn has_pending(&self) -> bool {
        !self.waiting.is_empty()
    }
    pub fn revision(&self) -> u64 {
        self.generation
    }
    pub fn ids(&self) -> V {
        json!(self.waiting.iter().map(|item| item.0).collect::<Vec<_>>())
    }
    pub fn change(&mut self, turn: u64, old: &str, replacement: Option<&str>) -> R<()> {
        let index = self
            .waiting
            .iter()
            .position(|(id, text)| *id == turn && text == old)
            .ok_or("排队消息已变更或已开始，请刷新")?;
        if let Some(text) = replacement {
            if text.is_empty() || text.len() > 12000 {
                return Err("消息为空或超过限制".into());
            }
            self.waiting[index].1 = text.to_owned();
        } else {
            self.waiting.remove(index);
            self.record(turn, Err("排队消息已取消".into()));
        }
        self.generation += 1;
        Ok(())
    }
    pub fn snapshot(&self) -> V {
        V::Array(self.waiting.iter().map(|(_, text)| json!(text)).collect())
    }
    pub(super) fn record(&mut self, id: u64, result: Result<i64, String>) {
        self.recent.push_front((id, result));
        self.recent.truncate(32);
    }
    pub fn result(&self, id: u64, active: bool) -> R<Option<i64>> {
        if let Some((_, result)) = self.recent.iter().find(|p| p.0 == id) {
            return Ok(Some(result.clone()?));
        }
        if active || self.waiting.iter().any(|p| p.0 == id) {
            return Ok(None);
        }
        Err("本轮已被中断或聊天已切换".into())
    }
}
