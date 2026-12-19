//! Bounded, transient recall. Never copy past replies or receipts into the
//! user's instructions. The anchor and private flag match Store::history.
use super::*;

use std::collections::{HashMap, HashSet};

pub struct Questions<'a> {
    pub current: &'a str,
    pub previous: &'a str,
}
impl<'a> Questions<'a> {
    pub fn from_history(history: &'a [V]) -> Self {
        let mut users = history
            .iter()
            .rev()
            .filter(|m| m["role"] == "user")
            .map(|m| field(m, "content"));
        Self {
            current: users.next().unwrap_or_default(),
            previous: users.next().unwrap_or_default(),
        }
    }
}

pub(super) fn keywords(text: &str) -> HashSet<String> {
    let text = text.chars().take(512).collect::<String>().to_lowercase();
    let mut terms = memory::terms(&text);
    // Keep product names even when Chinese prose touches the identifier.
    terms.extend(
        text.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| s.len() >= 3)
            .map(str::to_owned),
    );
    terms.retain(|k| k.chars().nth(1).is_some());
    terms
}

pub fn excerpts(rows: Vec<String>, questions: &Questions<'_>) -> Vec<String> {
    let current = keywords(questions.current);
    let previous = keywords(questions.previous);
    let mut freq = HashMap::<String, usize>::new();
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for (age, mut text) in rows.into_iter().enumerate() {
        if let Some((cut, _)) = text.char_indices().nth(192) {
            text.truncate(cut);
            text.push('…');
        }
        if memory::validate(&text).is_err() || !seen.insert(text.clone()) {
            continue;
        }
        let mut words = keywords(&text);
        words.retain(|k| current.contains(k) || previous.contains(k));
        if words.is_empty() {
            continue;
        }
        for term in &words {
            *freq.entry(term.clone()).or_default() += 1;
        }
        candidates.push((age, text, words));
    }
    let mut ranked = Vec::new();
    for (age, text, words) in candidates {
        let mut direct = 0;
        let mut prior = 0;
        for term in words {
            let weight = 1024 / freq[&term];
            if current.contains(&term) {
                direct += weight
            }
            if previous.contains(&term) {
                prior += weight
            }
        }
        ranked.push((std::cmp::Reverse((direct, prior)), age, text));
    }
    ranked.sort_by_key(|(rank, age, _)| (*rank, *age));
    let mut keep = Vec::new();
    for (std::cmp::Reverse((direct, _)), age, text) in ranked {
        keep.push((age, text));
        // Only the strongest previous-only match may supplement this topic.
        if direct == 0 || keep.len() == 3 {
            break;
        }
    }
    keep.sort_by_key(|(age, _)| std::cmp::Reverse(*age));
    keep.into_iter().map(|(_, s)| s).collect()
}

impl Store {
    pub fn older_questions(&self, chat: i64, anchor: i64, history: &[V]) -> R<Vec<String>> {
        let recent = history.iter().filter(|m| m["role"] == "user").count();
        let mut q = self.0.prepare_cached(
            "SELECT substr(m.txt,1,193) FROM msg m LEFT JOIN msg_voice v ON m.id=v.msg
             WHERE m.chat=?1 AND m.id<=?2 AND m.role='user' AND coalesce(v.private,1)=1
             ORDER BY m.id DESC LIMIT 128 OFFSET ?3",
        )?;
        let rows = q.query_map(params![chat, anchor, recent], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }
}

#[test]
fn older_excerpts_are_ranked_clipped_and_deduplicated() {
    let long = format!("青松方案{}", "甲".repeat(200));
    let rows = vec![
        "青松密码".into(),
        "青松甲".into(),
        "青松甲".into(),
        long,
        "青松方案乙".into(),
        "无关".into(),
    ];
    let out = excerpts(
        rows,
        &Questions {
            current: "青松方案",
            previous: "",
        },
    );
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], "青松方案乙");
    assert!(out[1].ends_with('…'));
    assert_eq!(out[1].chars().count(), 193);
    assert_eq!(out[2], "青松甲");
}

#[test]
fn follow_up_reuses_one_prior_match_without_crossing_identities() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    let chat = d.start("早期HotCat选用本地唤醒", None)?;
    d.start("HotCat备用计划", Some(Who::Owner))?;
    d.start("HotCat访客计划", Some(Who::Guest))?;
    d.start("HotCat密码", None)?;
    d.start("HotCat用什么唤醒", Some(Who::Owner))?;
    let (_, anchor) = d.start_turn("然后呢", None)?;
    let history = d.history(chat, 2)?;
    let questions = Questions::from_history(&history);
    let rows = d.older_questions(chat, anchor, &history)?;
    assert!(!rows.iter().any(|s| s.contains("访客")));
    let out = excerpts(rows, &questions);
    assert_eq!(out, ["早期HotCat选用本地唤醒"]);
    Ok(())
}
#[test]
fn direct_matches_precede_previous_and_rare_terms_beat_boilerplate() {
    let q = Questions {
        current: "请问蓝鲸",
        previous: "红杉项目",
    };
    let rows = ["请问甲", "请问乙", "请问丙", "请问丁", "蓝鲸", "红杉项目"].map(str::to_owned);
    assert_eq!(excerpts(rows.into(), &q), ["蓝鲸", "请问乙", "请问甲"]);
    let rows = ["红杉项目", "红杉备忘", "蓝鲸"].map(str::to_owned);
    assert_eq!(excerpts(rows.into(), &q), ["蓝鲸", "红杉项目"]);
}
