//! Bounded local recall without uploading the entire memory table.
use super::*;
use std::collections::HashSet;

// Only rows included in this turn's private prompt are eligible for correction.
// The provider cannot supply or override the trusted revision.
#[derive(Default)]
pub struct MemorySnapshot(Vec<(i64, i64)>);
impl MemorySnapshot {
    pub fn capture(rows: &[V]) -> Self {
        Self(
            rows.iter()
                .filter_map(|v| Some((v["id"].as_i64()?, v["rev"].as_i64()?)))
                .collect(),
        )
    }
    pub fn correct(&self, d: &Store, args: &V) -> R<String> {
        let id = args["id"].as_i64().ok_or("缺少记忆编号")?;
        let rev = self
            .0
            .iter()
            .find(|(key, _)| *key == id)
            .ok_or("本轮未读取该记忆，请重新核对")?
            .1;
        d.replace_memory(
            id,
            Some(field(args, "previous")),
            field(args, "text"),
            Some(rev),
        )?;
        Ok("已更正记忆".into())
    }
}

pub(super) fn normalized(t: &str) -> String {
    t.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['。', '！', '!'])
        .to_lowercase()
}
pub(super) fn validate(t: &str) -> R<()> {
    if t.len() > 1000
        || normalized(t).is_empty()
        || [
            "sk-",
            "密码",
            "验证码",
            "api_key",
            "api key",
            "bearer ",
            "password",
            "私钥",
        ]
        .iter()
        .any(|needle| t.to_ascii_lowercase().contains(needle))
    {
        return Err("记忆为空、过长或含密钥".into());
    }
    Ok(())
}
// Terms are indexed once at write time. Model-provided topic aliases can
// bridge different wording without a resident embedding model or a second call.
pub(super) fn terms(text: &str) -> HashSet<String> {
    let mut keys = HashSet::new();

    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if word.is_ascii() {
            keys.insert(word.to_string());
        }
        let mut last: Option<char> = None;
        for c in word.chars() {
            if !c.is_ascii() {
                keys.insert(c.to_string());
            }
            if let Some(prev) = last {
                keys.insert(format!("{prev}{c}"));
            }
            last = Some(c);
        }
    }
    meaning::expand(text, &mut keys);
    keys
}
// Exact, user-editable links. Never associate on a single common character.
fn index_topics(c: &Connection, id: i64, topics: &str) -> R<()> {
    c.execute("DELETE FROM memory_topics WHERE memory=?", [id])?;
    let mut insert =
        c.prepare_cached("INSERT OR IGNORE INTO memory_topics(memory,topic) VALUES(?,?)")?;
    for topic in topics
        .split(|c: char| c.is_whitespace() || "、，,;；".contains(c))
        .filter(|s| s.chars().count() >= 2)
        .take(16)
    {
        insert.execute(params![id, topic.to_lowercase()])?;
    }
    Ok(())
}
fn index(c: &Connection, id: i64, text: &str, topics: &str) -> R<()> {
    meaning::index(c, id, text)?;
    index_terms(c, id, text, topics)
}
fn index_terms(c: &Connection, id: i64, text: &str, topics: &str) -> R<()> {
    index_topics(c, id, topics)?;
    c.execute("DELETE FROM memory_terms WHERE memory=?", [id])?;
    let mut insert = c.prepare_cached("INSERT INTO memory_terms(memory,term) VALUES(?,?)")?;
    for term in terms(&normalized(&format!("{text} {topics}"))) {
        insert.execute(params![id, term])?;
    }
    Ok(())
}

pub(super) fn initialize(c: &Connection) -> R<()> {
    let tx = c.unchecked_transaction()?;
    let new_index = !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='memory_topics')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS memory_topics(memory INTEGER REFERENCES memories(id) ON DELETE CASCADE, topic TEXT NOT NULL, PRIMARY KEY(memory,topic)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS topic_memory ON memory_topics(topic,memory);")?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('memories') WHERE name='created')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch("ALTER TABLE memories ADD COLUMN created INTEGER;
        ALTER TABLE memories ADD COLUMN source TEXT NOT NULL DEFAULT 'legacy';
        ALTER TABLE memories ADD COLUMN kind TEXT NOT NULL DEFAULT 'personal';
        ALTER TABLE memories ADD COLUMN owner TEXT NOT NULL DEFAULT 'owner';
        ALTER TABLE memories ADD COLUMN importance INTEGER NOT NULL DEFAULT 3;
        ALTER TABLE memories ADD COLUMN confidence INTEGER NOT NULL DEFAULT 80;
        ALTER TABLE memories ADD COLUMN expires INTEGER;
        ALTER TABLE memories ADD COLUMN topics TEXT NOT NULL DEFAULT '';
        ALTER TABLE memories ADD COLUMN norm TEXT;
        CREATE INDEX memory_norm ON memories(owner,norm);
        CREATE INDEX memory_recent ON memories(owner,at DESC,id DESC);
        CREATE TABLE memory_terms(memory INTEGER REFERENCES memories(id) ON DELETE CASCADE,term TEXT,PRIMARY KEY(memory,term)) WITHOUT ROWID;
        CREATE INDEX memory_lookup ON memory_terms(term,memory);")?;
        let mut q = tx.prepare("SELECT id,txt FROM memories ORDER BY id")?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let text: String = row.get(1)?;
            tx.execute(
                "UPDATE memories SET created=at,norm=? WHERE id=?",
                params![normalized(&text), id],
            )?;
            index_terms(&tx, id, &text, "")?;
        }
    }
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('memories') WHERE name='rev')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch("ALTER TABLE memories ADD COLUMN rev INTEGER NOT NULL DEFAULT 0;")?;
    }
    meaning::initialize(&tx)?;
    if new_index {
        let mut q = tx.prepare("SELECT id,topics FROM memories WHERE topics<>''")?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            index_topics(&tx, row.get(0)?, row.get_ref(1)?.as_str()?)?;
        }
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS memory_priority ON memories(owner,importance DESC,confidence DESC,at DESC,id DESC) WHERE importance>=4;")?;
    tx.commit()?;
    Ok(())
}

const FIELDS:&str="json_object('id',id,'rev',rev,'text',txt,'time',at,'created',created,'source',source,'kind',kind,'importance',importance,'confidence',confidence,'expires',expires,'topics',topics)";
impl Store {
    pub fn memories(&self) -> R<Vec<V>> {
        self.list(&format!(
            "SELECT {FIELDS} FROM memories WHERE owner='owner' ORDER BY at DESC,id DESC LIMIT 150"
        ))
    }
    pub fn older_memories(&self, time: i64, id: i64) -> R<Vec<V>> {
        let mut q = self.0.prepare_cached(&format!(
            "SELECT {FIELDS} FROM memories WHERE owner='owner' AND (at,id) < (?1,?2)
             ORDER BY at DESC,id DESC LIMIT 150"
        ))?;
        let mut rows = q.query(params![time, id])?;
        let mut records = Vec::new();
        while let Some(row) = rows.next()? {
            records.push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
        }
        Ok(records)
    }
    #[cfg(test)]
    pub fn recall(&self, text: &str) -> R<Vec<V>> {
        self.recall_with_context(text, "")
    }
    pub fn recall_with_context(&self, text: &str, previous: &str) -> R<Vec<V>> {
        let q = normalized(&text.chars().take(512).collect::<String>());
        let keys = serde_json::to_string(&terms(&q))?;
        let prior = normalized(&previous.chars().take(192).collect::<String>());
        let prior = serde_json::to_string(
            &terms(&prior)
                .into_iter()
                .filter(|s| s.chars().count() > 1)
                .collect::<Vec<_>>(),
        )?;
        // Rare multi-character hits outweigh common single characters.
        // The recent fallback keeps short, unrelated greetings personalized.
        let mut query=self.0.prepare_cached(&format!("WITH hits AS (
            SELECT term,memory,count(*) OVER (PARTITION BY term) AS freq,
                CASE WHEN term IN (SELECT value FROM json_each(?1)) THEN 1.0 ELSE 0.20 END AS weight
            FROM memory_terms JOIN memories ON id=memory
            WHERE term IN (SELECT value FROM json_each(?1) UNION SELECT value FROM json_each(?3))
              AND owner='owner' AND (expires IS NULL OR expires>?2)
        ), scores AS (
            SELECT memory,sum(weight*(CASE WHEN length(term)>1 THEN 8.0 ELSE 1.0 END)/(1+freq)) AS score
            FROM hits GROUP BY memory
        ), seeds AS (
            SELECT memory,score FROM scores WHERE score>0 AND EXISTS(
              SELECT 1 FROM hits h WHERE h.memory=scores.memory AND length(h.term)>1 AND h.weight=1.0)
            ORDER BY score DESC,memory DESC LIMIT 3
        ), related AS (
            SELECT t.memory,max(s.score)*0.30 AS boost FROM seeds s
            JOIN memory_topics t0 ON t0.memory=s.memory
            JOIN memory_topics t ON t.topic=t0.topic AND t.memory<>s.memory
            JOIN memories m ON m.id=t.memory
            WHERE m.owner='owner' AND (m.expires IS NULL OR m.expires>?2)
              AND NOT EXISTS(SELECT 1 FROM seeds WHERE memory=t.memory)
            GROUP BY t.memory ORDER BY boost DESC,t.memory DESC LIMIT 4
        ), candidates AS (
            SELECT memory FROM scores UNION SELECT memory FROM related UNION SELECT id FROM
            (SELECT id FROM memories WHERE owner='owner' AND (expires IS NULL OR expires>?2) ORDER BY at DESC,id DESC LIMIT 30)
            UNION SELECT id FROM
            (SELECT id FROM memories WHERE owner='owner' AND importance>=4 AND (expires IS NULL OR expires>?2)
             ORDER BY importance DESC,confidence DESC,at DESC,id DESC LIMIT 6)
        )
        SELECT {FIELDS},related.boost,
            (SELECT slot FROM conflicting_memories WHERE memory=memories.id),
            EXISTS(SELECT 1 FROM hits WHERE hits.memory=memories.id AND hits.term LIKE '~%' AND hits.weight=1.0)
        FROM memories LEFT JOIN scores ON scores.memory=id LEFT JOIN related ON related.memory=id
        WHERE id IN candidates AND owner='owner' AND (expires IS NULL OR expires>?2)
        ORDER BY coalesce(score,0)+coalesce(related.boost,0) DESC,importance DESC,confidence DESC,at DESC,id DESC LIMIT 30"))?;
        let mut rows = query.query(params![keys, now(), prior])?;
        let mut result = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let mut v: V = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
            if row.get::<_, Option<f64>>(1)?.is_some() {
                v["related"] = json!(true);
            }
            if let Some(slot) = row.get::<_, Option<String>>(2)? {
                v["conflict"] = json!(true);
                v["review"] = json!(slot);
            }
            if row.get::<_, bool>(3)? {
                v["concept"] = json!(true);
            }
            let len = field(&v, "text").len() + field(&v, "topics").len();
            if bytes + len <= 6000 {
                bytes += len;
                result.push(v);
            }
        }
        Ok(result)
    }
    #[cfg(test)]
    pub fn remember(&self, text: &str) -> R<()> {
        self.save_memory(text, "manual", &V::Null)
    }
    pub fn save_memory(&self, text: &str, source: &str, meta: &V) -> R<()> {
        self.write_memory(text, source, meta, None)
    }

    pub fn edit_memory(&self, id: i64, text: &str, meta: &V) -> R<()> {
        let rev = meta["rev"].as_i64().ok_or("缺少记忆版本")?;
        let previous = meta["previous"].as_str().ok_or("缺少原记忆")?;
        self.write_memory(text, "manual", meta, Some((id, rev, previous)))
    }

    fn write_memory(
        &self,
        text: &str,
        source: &str,
        meta: &V,
        edit: Option<(i64, i64, &str)>,
    ) -> R<()> {
        validate(text)?;
        if meta.get("importance").is_some_and(|v| !v.is_i64())
            || ["topics", "kind"]
                .iter()
                .any(|k| meta.get(k).is_some_and(|v| !v.is_string()))
        {
            return Err("记忆类型、主题或重要度格式无效".into());
        }
        let kind = meta["kind"].as_str().unwrap_or("personal");
        let importance = meta["importance"].as_i64().unwrap_or(3);
        let confidence = if source == "manual" {
            100
        } else if meta["explicit"] == true {
            95
        } else {
            70
        };
        let topics = field(meta, "topics").trim();
        let time = now();
        let expires = match meta.get("expires") {
            None | Some(V::Null) => {
                if kind == "work" {
                    Some(time + 86400)
                } else {
                    None
                }
            }
            Some(v) => Some(
                v.as_i64()
                    .filter(|x| *x > time)
                    .ok_or("记忆有效期必须在未来")?,
            ),
        };
        if !matches!(kind, "personal" | "event" | "work")
            || !(1..=5).contains(&importance)
            || topics.len() > 180
        {
            return Err("记忆类型、重要度或主题无效".into());
        }
        if !topics.is_empty() {
            validate(topics)?;
        }
        let norm = normalized(text);
        let tx = self.0.unchecked_transaction()?;
        if let Some((id, rev, previous)) = edit {
            if tx.execute("UPDATE memories SET txt=?1,norm=?2,at=?3,kind=?4,importance=?5,topics=?6,expires=?7,
                confidence=CASE WHEN txt=?1 THEN confidence ELSE 100 END,rev=rev+1
                WHERE id=?8 AND owner='owner' AND rev=?9 AND txt=?10
                AND NOT EXISTS(SELECT 1 FROM memories WHERE id!=?8 AND owner='owner' AND norm=?2)",
                params![text.trim(),norm,time,kind,importance,topics,expires,id,rev,previous])? != 1 {
                return Err("记忆已变化或重复，请刷新后核对".into());
            }
            index(&tx, id, text, topics)?;
            tx.commit()?;
            return Ok(());
        }
        let old=tx.query_row("SELECT id,expires,kind FROM memories WHERE owner='owner' AND norm=? ORDER BY at DESC,id DESC LIMIT 1",[&norm],
            |r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,String>(2)?))).optional()?;
        if let Some((id, expiry, category)) = old {
            if category != kind || expiry.is_some_and(|t| t <= time) {
                return Err("已有同内容的其他类型或过期记忆，请先核对原记录".into());
            }
            tx.execute(
                "UPDATE memories SET at=?,rev=rev+1 WHERE id=?",
                params![time, id],
            )?;
        } else {
            tx.execute("INSERT INTO memories(txt,norm,at,created,source,kind,importance,confidence,expires,topics) VALUES(?1,?2,?3,?3,?4,?5,?6,?7,?8,?9)",params![text.trim(),norm,time,source,kind,importance,confidence,expires,topics])?;
            index(&tx, tx.last_insert_rowid(), text, topics)?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn correct_memory(&self, id: i64, expected: Option<&str>, text: &str) -> R<()> {
        self.replace_memory(id, expected, text, None)
    }
    fn replace_memory(
        &self,
        id: i64,
        expected: Option<&str>,
        text: &str,
        revision: Option<i64>,
    ) -> R<()> {
        validate(text)?;
        let tx = self.0.unchecked_transaction()?;
        if tx.execute(
            "UPDATE memories SET txt=?1,at=?2,norm=?5,topics='',confidence=95,rev=rev+1
            WHERE id=?3 AND owner='owner' AND (?4 IS NULL OR txt=?4)
            AND (?6 IS NULL OR (rev=?6 AND (expires IS NULL OR expires>?2)))
            AND NOT EXISTS(SELECT 1 FROM memories WHERE id!=?3 AND owner='owner' AND norm=?5)",
            params![text.trim(), now(), id, expected, normalized(text), revision],
        )? != 1
        {
            return Err("原记忆已修改、移除或与另一条重复，请重新核对".into());
        }
        index(&tx, id, text, "")?;
        tx.commit()?;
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

#[test]
fn legacy_index_recall_expiry_and_delete() -> R<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE memories(id INTEGER PRIMARY KEY AUTOINCREMENT,txt TEXT UNIQUE,at INTEGER);
        INSERT INTO memories(txt,at) VALUES('喜欢普洱',3);")?;
    initialize(&c)?;
    initialize(&c)?;
    let d = Store(c);
    d.save_memory(
        "周五研究天琴座",
        "voice",
        &json!({"kind":"event","topics":"星空 观测","importance":4}),
    )?;
    for n in 0..165 {
        d.remember(&format!("测试资料{n}"))?;
    }
    let recent = d.memories()?;
    let cursor = recent.last().unwrap();
    let older = d.older_memories(
        cursor["time"].as_i64().unwrap(),
        cursor["id"].as_i64().unwrap(),
    )?;
    assert_eq!(older.len(), 17);
    assert!(older.iter().all(|m| !recent.contains(m)));
    let old = d.recall("普洱")?;
    assert_eq!(old[0]["created"], 3);
    assert_eq!(d.recall("观测")?[0]["source"], "voice");
    d.remember("喜欢普洱。")?;
    assert_eq!(
        d.0.query_row("SELECT count(*) FROM memories", [], |r| r.get::<_, i64>(0))?,
        167
    );
    d.0.execute("UPDATE memories SET expires=1 WHERE id=2", [])?;
    assert!(!d.recall("星空")?.iter().any(|v| v["id"] == 2));
    d.0.execute("DELETE FROM memories WHERE id=2", [])?;
    assert_eq!(
        d.0.query_row(
            "SELECT count(*) FROM memory_terms WHERE memory=2",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    assert!(d.save_memory("验证码 0000", "text", &V::Null).is_err());
    Ok(())
}

#[test]
fn metadata_edits_are_atomic_and_reindex_topics() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.save_memory("旧计划", "voice", &json!({"kind":"work","topics":"天文"}))?;
    d.0.execute("UPDATE memories SET expires=1", [])?;
    let edit = json!({"rev":0,"previous":"旧计划","topics":"编程","kind":"event","importance":5});
    d.edit_memory(1, "旧计划", &edit)?;
    assert!(d.edit_memory(1, "过时修改", &edit).is_err());
    let m = d.recall("编程")?.remove(0);
    assert_eq!(m["source"], "voice");
    assert_eq!(m["importance"], 5);
    assert_eq!(m["rev"], 1);
    assert!(m["expires"].is_null());
    assert_eq!(
        d.0.query_row(
            "SELECT count(*) FROM memory_terms WHERE term='天文'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    d.remember("第二条")?;
    assert!(d
        .edit_memory(1, "第二条。", &json!({"rev":1,"previous":"旧计划"}))
        .is_err());
    assert_eq!(d.recall("编程")?[0], m);
    Ok(())
}

#[test]
fn topic_followup_and_old_important_facts_survive_recent_noise() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.save_memory("试制电路板", "manual", &json!({"topics":"硬件项目"}))?;
    d.save_memory("偏爱极简布局", "manual", &json!({"importance":5}))?;
    for n in 0..45 {
        d.remember(&format!("测试噪声{n}"))?;
    }
    assert_eq!(d.recall("你好")?[0]["text"], "偏爱极简布局");
    assert_eq!(
        d.recall_with_context("然后呢", "硬件项目")?[0]["text"],
        "试制电路板"
    );
    d.0.execute("UPDATE memories SET expires=1 WHERE id<=2", [])?;
    assert!(d
        .recall_with_context("然后呢", "硬件项目")?
        .iter()
        .all(|m| m["id"].as_i64().unwrap() > 2));
    Ok(())
}

#[test]
fn correction_requires_recalled_unchanged_live_memory() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.remember("项目甲")?;
    let rows = d.memories()?;
    let id = rows[0]["id"].as_i64().unwrap();
    let args = json!({"id":id,"previous":"项目甲","text":"项目乙","rev":1});
    let old = MemorySnapshot::capture(&rows);
    assert!(MemorySnapshot::default().correct(&d, &args).is_err());
    d.edit_memory(
        id,
        "项目甲",
        &json!({"previous":"项目甲","rev":0,"topics":"航模"}),
    )?;
    assert!(old.correct(&d, &args).is_err());
    assert_eq!(d.memories()?[0]["topics"], "航模");
    let fresh = MemorySnapshot::capture(&d.memories()?);
    fresh.correct(&d, &args)?;
    assert_eq!(d.memories()?[0]["text"], "项目乙");
    let last = MemorySnapshot::capture(&d.memories()?);
    d.0.execute("UPDATE memories SET expires=1 WHERE id=?", [id])?;
    assert!(last
        .correct(&d, &json!({"id":id,"previous":"项目乙","text":"项目丙"}))
        .is_err());
    Ok(())
}

#[test]
fn topic_links_do_not_chain_or_survive_edits_or_expiration() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.save_memory("红色外壳", "manual", &json!({"topics":"后续"}))?;
    d.save_memory("控制器先打样", "manual", &json!({"topics":"热猫 后续"}))?;
    d.save_memory("PCB 正在生产", "manual", &json!({"topics":"热猫"}))?;
    for i in 0..40 {
        d.remember(&format!("噪声{i}"))?;
    }
    let rows = d.recall("pcb")?;
    assert_eq!(rows[0]["id"], 3);
    assert_eq!(rows[1]["id"], 2);
    assert_eq!(rows[1]["related"], true);
    assert!(!rows.iter().any(|r| r["id"] == 1));
    d.0.execute("UPDATE memories SET expires=1 WHERE id=3", [])?;
    assert!(!d.recall("pcb")?.iter().any(|r| r["id"] == 2));
    d.0.execute("UPDATE memories SET expires=NULL WHERE id=3", [])?;
    d.edit_memory(
        2,
        "控制器先打样",
        &json!({"topics":"其他","previous":"控制器先打样","rev":0}),
    )?;
    // Editing refreshes "at". Pin it outside the recent fallback, independent
    // of whether the edit crossed a clock second under load.
    assert!(!d
        .recall("pcb")?
        .iter()
        .any(|r| r["id"] == 2 && r["related"] == true));
    d.0.execute("UPDATE memories SET at=1 WHERE id=2", [])?;
    assert!(!d.recall("pcb")?.iter().any(|r| r["id"] == 2));
    Ok(())
}
