//! Bounded local recall without uploading the entire memory table.
use super::*;
use std::collections::HashSet;

fn normalized(t: &str) -> String {
    t.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['。', '！', '!'])
        .to_lowercase()
}
fn validate(t: &str) -> R<()> {
    if t.len() > 1000 || normalized(t).is_empty() || t.to_ascii_lowercase().contains("sk-") {
        return Err("记忆为空、过长或含密钥".into());
    }
    Ok(())
}
// Adjacent characters work for Chinese names and topics without a tokenizer.
fn pairs(t: &str) -> HashSet<(char, char)> {
    let text = normalized(t);
    text.chars()
        .zip(text.chars().skip(1))
        .filter(|(a, b)| a.is_alphanumeric() && b.is_alphanumeric())
        .collect()
}
impl Store {
    pub fn memories(&self) -> R<Vec<V>> {
        self.list("SELECT json_object('id',id,'text',txt,'time',at) FROM memories ORDER BY at DESC,id DESC LIMIT 150")
    }
    pub fn recall(&self, text: &str) -> R<Vec<V>> {
        let mut rows = self.memories()?;
        let query = pairs(text);
        if !query.is_empty() {
            rows.sort_by_cached_key(|m| {
                std::cmp::Reverse(pairs(field(m, "text")).intersection(&query).count())
            });
        }
        rows.truncate(30);
        let mut bytes = 0;
        rows.retain(|v| {
            let size = field(v, "text").len();
            if size + bytes > 6000 {
                return false;
            }
            bytes += size;
            true
        });
        Ok(rows)
    }
    pub fn remember(&self, t: &str) -> R<()> {
        validate(t)?;
        let needle = normalized(t);
        if let Some(v) = self
            .memories()?
            .iter()
            .find(|v| normalized(field(v, "text")) == needle)
        {
            self.0.execute(
                "UPDATE memories SET at=? WHERE id=?",
                params![now(), v["id"].as_i64()],
            )?;
        } else {
            self.0.execute("INSERT INTO memories(txt,at)VALUES (?,?) ON CONFLICT(txt) DO UPDATE SET at=excluded.at",params![t.trim(),now()])?;
        }
        Ok(())
    }
    pub fn correct_memory(&self, id: i64, expected: Option<&str>, text: &str) -> R<()> {
        validate(text)?;
        if self.0.execute(
            "UPDATE memories SET txt=?1,at=?2 WHERE id=?3 AND (?4 IS NULL OR txt=?4)",
            params![text.trim(), now(), id, expected],
        )? != 1
        {
            return Err("原记忆已修改或移除，请重新核对".into());
        }
        Ok(())
    }
}
#[test]
fn local_recall_and_conditional_correction() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.remember(" 喜欢龙井茶。 ")?;
    d.remember("喜欢龙井茶")?;
    assert_eq!(d.memories()?.len(), 1);
    for i in 1..42 {
        d.remember(&format!("另一个偏好 {i}"))?;
    }
    let rows = d.recall("龙井茶在哪里买")?;
    assert_eq!(rows.len(), 30);
    assert_eq!(rows[0]["text"], "喜欢龙井茶。");
    let id = rows[0]["id"].as_i64().unwrap();
    d.correct_memory(id, Some("喜欢龙井茶。"), "喜欢红茶")?;
    assert!(d
        .correct_memory(id, Some("喜欢龙井茶。"), "旧回答")
        .is_err());
    assert!(d.correct_memory(id, None, "SK-test").is_err());
    assert_eq!(d.recall("红茶")?[0]["text"], "喜欢红茶");
    Ok(())
}
