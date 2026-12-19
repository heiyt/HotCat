//! Small, inspectable Chinese concept index. An equivalent phrase can find a
//! record but never changes its text, confidence, expiry or permission.
use super::*;
use std::collections::HashSet;

// Synthetic keys use punctuation that the normal term tokenizer cannot emit.
const CONCEPTS: &[&[&str]] = &[
    &["印制电路板", "电路板", "线路板", "pcb"],
    &["麦克风", "话筒", "麦克", "拾音器", "microphone"],
    &["扬声器", "喇叭", "音箱", "音响", "speaker"],
    &["固件", "firmware"],
    &["开机自启", "开机启动", "自动启动", "自启动"],
    &["网络中断", "断网", "掉线", "网络断开"],
    &["语音识别", "语音转文字", "语音转写", "asr"],
    &["语音合成", "文字转语音", "朗读", "tts"],
    &["三维打印", "3d打印", "3d 打印"],
    &["香橙派", "orange pi", "orangepi"],
    &[
        "称呼我",
        "叫我",
        "我叫",
        "我的名字",
        "我的称呼",
        "怎么称呼",
        "我叫什么",
    ],
    &["住在", "住哪", "居住地", "常住地"],
    &[
        "简短回答",
        "简洁回答",
        "说简单点",
        "长话短说",
        "简短回复",
        "简洁回复",
    ],
    &["详细回答", "详细回复", "展开说", "讲详细", "详细解释"],
    &["吃饭", "饮食", "吃什么", "吃的", "口味"],
    &["出行", "交通方式", "通勤", "怎么去"],
    &["截止日期", "截止时间", "交付时间", "什么时候交", "哪天交"],
    &["计划", "目标", "待办", "下一步"],
];
pub(super) fn expand(text: &str, terms: &mut HashSet<String>) {
    for group in CONCEPTS {
        if group.iter().any(|term| {
            if !term.is_ascii() {
                return text.contains(term);
            }
            text.match_indices(term).any(|(i, _)| {
                !text.as_bytes()[..i]
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && !text
                        .as_bytes()
                        .get(i + term.len())
                        .is_some_and(u8::is_ascii_alphanumeric)
            })
        }) {
            terms.insert(format!("~{}", group[0]));
        }
    }
}

// Only recognize short declarative statements. Different favourite foods
// can coexist, while "喜欢咖啡" and "不喜欢咖啡" merit a review.
fn fact(text: &str) -> Option<(String, String)> {
    let normalized = memory::normalized(text);
    let s = normalized.trim_end_matches('.');
    if s.chars().count() > 48
        || text.contains(['\r', '\n'])
        || ["什么", "哪儿", "哪里", "多少", "怎么", "几号"]
            .iter()
            .any(|q| s.contains(q))
        || s.ends_with(['吗', '呢'])
        || s.contains(['？', '?', ',', '，', '。', '；', ';', '\n'])
    {
        return None;
    }
    for (slot, prefixes) in [
        (
            "称呼",
            &["请叫我", "以后叫我", "请称呼我为", "我的称呼是", "叫我"][..],
        ),
        ("姓名", &["我的名字是", "我叫"][..]),
        (
            "居住地",
            &["我现在住在", "我住在", "我常住在", "我的常住地是"][..],
        ),
        ("工作地", &["我的工作地点是", "我在这里工作："][..]),
        ("生日", &["我的生日是", "我生日是"][..]),
        ("最喜欢的颜色", &["我最喜欢的颜色是", "我最爱的颜色是"][..]),
    ] {
        if let Some(v) = prefixes.iter().find_map(|p| s.strip_prefix(p)) {
            let v = v.trim();
            return (!v.is_empty() && v.chars().count() <= 24).then(|| (slot.into(), v.into()));
        }
    }
    let pref = s.strip_prefix("我").unwrap_or(s);
    let negative = pref.strip_prefix("不").filter(|p| p.starts_with("喜欢"));
    let phrase = negative.unwrap_or(pref);
    let style = match phrase {
        "喜欢简短回答"
        | "喜欢简洁回答"
        | "喜欢简短回复"
        | "偏好简短回答"
        | "偏好简洁回复"
        | "喜欢简洁的回答"
        | "希望回答简洁"
        | "请简短回答" => "brief",
        "喜欢详细回答"
        | "喜欢详细回复"
        | "偏好详细回答"
        | "喜欢详细的回答"
        | "希望回答详细"
        | "请详细回答" => "detailed",
        _ => "",
    };
    if !style.is_empty() {
        return Some((
            "回答详略".into(),
            if negative.is_some() {
                format!("!{style}")
            } else {
                style.into()
            },
        ));
    }
    for (prefix, polarity) in [
        ("不喜欢", "否"),
        ("讨厌", "否"),
        ("喜欢", "是"),
        ("偏爱", "是"),
    ] {
        if let Some(v) = pref
            .strip_prefix(prefix)
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.chars().count() <= 16)
        {
            return Some((format!("偏好·{v}"), polarity.into()));
        }
    }
    None
}

pub(super) fn index(c: &Connection, id: i64, text: &str) -> R<()> {
    c.execute("DELETE FROM memory_facts WHERE memory=?", [id])?;
    if let Some((slot, value)) = fact(text) {
        c.execute(
            "INSERT INTO memory_facts(memory,slot,value) VALUES(?,?,?)",
            params![id, slot, value],
        )?;
    }
    Ok(())
}

pub(super) fn initialize(c: &Connection) -> R<()> {
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='memory_facts')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    c.execute_batch("CREATE TABLE memory_facts(memory INTEGER PRIMARY KEY REFERENCES memories(id) ON DELETE CASCADE,slot TEXT NOT NULL,value TEXT NOT NULL);
        CREATE INDEX fact_slot ON memory_facts(slot,value);
        CREATE VIEW conflicting_memories AS
        SELECT f.memory,f.slot FROM memory_facts f JOIN memories m ON m.id=f.memory
        WHERE m.owner='owner' AND m.kind='personal' AND (m.expires IS NULL OR m.expires>unixepoch())
        AND EXISTS(SELECT 1 FROM memory_facts g JOIN memories n ON n.id=g.memory
            WHERE g.slot=f.slot AND g.value<>f.value AND n.owner=m.owner AND n.kind='personal'
            AND (f.slot<>'回答详略' OR (f.value IN ('brief','detailed') AND g.value IN ('brief','detailed'))
                OR f.value='!'||g.value OR g.value='!'||f.value)
            AND (n.expires IS NULL OR n.expires>unixepoch()));")?;
    let mut old = c.prepare("SELECT id,txt,topics FROM memories")?;
    let mut rows = old.query([])?;
    let mut add = c.prepare("INSERT OR IGNORE INTO memory_terms(memory,term) VALUES(?,?)")?;
    while let Some(row) = rows.next()? {
        let (id, body, topics): (i64, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
        index(c, id, &body)?;
        let mut keys = HashSet::new();
        expand(&memory::normalized(&format!("{body} {topics}")), &mut keys);
        for key in keys {
            add.execute(params![id, key])?;
        }
    }
    Ok(())
}

impl Store {
    pub fn review_memories(&self) -> R<Vec<V>> {
        self.list("SELECT json_object('slot',c.slot,'id',m.id,'rev',m.rev,'text',m.txt,'topics',m.topics,'importance',m.importance,'kind',m.kind,'expires',m.expires)
          FROM conflicting_memories c JOIN memories m ON c.memory=m.id ORDER BY c.slot,m.at DESC,m.id DESC LIMIT 100")
    }

    // Only use a confirmed enum. Never interpolate free-form memory into instructions.
    pub fn reply_preference(&self) -> R<&'static str> {
        let style: Option<String> = self
            .0
            .query_row(
                "SELECT f.value FROM memory_facts f JOIN memories m ON f.memory=m.id
            WHERE f.slot='回答详略' AND m.kind='personal' AND m.owner='owner' AND m.confidence>=95 AND f.value IN ('brief','detailed')
            AND (m.expires IS NULL OR m.expires>unixepoch())
            AND NOT EXISTS(SELECT 1 FROM conflicting_memories c WHERE c.memory=m.id)
            ORDER BY m.at DESC,m.id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match style.as_deref() {
            Some("brief") => " 主人平常偏好简短回答。先说结论，有明确要求时按本次要求调整。",
            Some("detailed") => {
                " 主人平常偏好详细回答。可分步解释理由，有明确要求时按本次要求调整。"
            }
            _ => "",
        })
    }
}

#[test]
fn questions_are_not_facts_and_dislike_is_not_an_opposite_preference() -> R<()> {
    for question in [
        "我叫什么",
        "我现在住在哪里",
        "我喜欢喝茶吗",
        "我叫小明\n明天出发",
    ] {
        assert!(fact(question).is_none());
    }
    let d = Store::open(":memory:".as_ref())?;
    d.remember("我不喜欢简短回答")?;
    assert_eq!(d.reply_preference()?, "");
    d.remember("我喜欢详细回答")?;
    assert!(d.reply_preference()?.contains("详细"));
    assert!(d.review_memories()?.is_empty());
    d.remember("我喜欢简短回答")?;
    assert_eq!(d.reply_preference()?, "");
    assert_eq!(d.review_memories()?.len(), 3);
    Ok(())
}

#[test]
fn related_phrases_and_disagreements_survive_migration_and_follow_revisions() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.remember("我的话筒是白色的")?;
    d.remember("我住在杭州")?;
    d.remember("我现在住在成都")?;
    d.remember("我喜欢绿茶")?;
    d.remember("我喜欢咖啡")?;
    d.remember("我不喜欢咖啡")?;
    d.remember("我喜欢简短回答")?;
    assert!(d.reply_preference()?.contains("简短"));
    d.remember("我喜欢详细回答")?;
    assert_eq!(d.reply_preference()?, "");
    assert_eq!(d.review_memories()?.len(), 6);
    for i in 0..42 {
        d.remember(&format!("无关文本{i}"))?
    }
    assert_eq!(d.recall("麦克风")?[0]["id"], 1);
    assert_eq!(d.recall("我住哪里")?[0]["conflict"], true);
    d.correct_memory(2, Some("我住在杭州"), "以前在杭州出差")?;
    d.0.execute("UPDATE memories SET expires=1 WHERE id IN (6,8)", [])?;
    assert!(d.review_memories()?.is_empty());
    assert!(d.reply_preference()?.contains("简短"));
    Ok(())
}
