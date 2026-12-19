use crate::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value as V};
use std::time::{SystemTime, UNIX_EPOCH};

mod artifacts;
mod context;
mod documents;
pub use context::{excerpts, Questions};
pub const RECENT_MESSAGES: i64 = 24;
mod goals;
mod inbox;
mod jobs;
mod meaning;
mod memory;
pub use artifacts::AttachmentNotice;
pub use memory::MemorySnapshot;
mod plans;
mod triggers;
pub use plans::{Plan, Work};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    Complete,
    Partial,
    Failed,
    Unverified,
}
impl JobOutcome {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Complete => "完成",
            Self::Partial => "部分完成",
            Self::Unverified => "待核实",
            Self::Failed => "失败",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Complete,
    Pending,
    Failed,
    Skipped,
    Unverified,
}
impl ToolState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Complete => "完成",
            Self::Pending => "待确认",
            Self::Failed => "失败",
            Self::Skipped => "已跳过",
            Self::Unverified => "待核实",
        }
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub struct Store(pub Connection);

// Read-only access for the wake greeting and the synthesis worker. Keep the
// same SQLite connection but never expose it or unrelated settings to either request.
pub struct SpeechSettings(Arc<Mutex<Store>>);
impl SpeechSettings {
    pub fn new(store: Arc<Mutex<Store>>) -> Self {
        Self(store)
    }
    fn select(&self, keys: &[&str]) -> R<V> {
        let mut cfg = self.0.lock().unwrap().setting()?;
        cfg.as_object_mut()
            .ok_or("设置损坏")?
            .retain(|key, _| keys.contains(&key.as_str()));
        Ok(cfg)
    }
    pub fn greeting(&self) -> R<V> {
        self.select(&[
            "name",
            "chat_key",
            "chat_url",
            "model",
            "astra_high",
            "daily_key",
            "daily_url",
            "daily_model",
            "model_fallback",
        ])
    }
    pub fn synthesis(&self) -> R<V> {
        self.select(&["tts_key", "tts_url", "tts_model", "speaker"])
    }
}

#[test]
fn speech_settings_are_fresh_and_scoped() -> R<()> {
    let d = Arc::new(Mutex::new(Store::open(":memory:".as_ref())?));
    let settings = SpeechSettings::new(d.clone());
    let before = settings.synthesis()?;
    d.lock().unwrap().patch(&json!({"speaker":"fixture-next","persona":"fixture","chat_key":"fixture","tts_key":"fixture"}))?;
    let chat = settings.greeting()?;
    let speech = settings.synthesis()?;
    assert_ne!(before["speaker"], speech["speaker"]);
    assert_eq!(speech["speaker"], "fixture-next");
    assert_eq!(chat["chat_key"], "fixture");
    assert_eq!(speech["tts_key"], "fixture");
    assert!(chat.get("tts_key").is_none() && speech.get("chat_key").is_none());
    assert_eq!(chat.as_object().unwrap().len(), 9);
    assert_eq!(speech.as_object().unwrap().len(), 4);
    assert!(speech.get("daily_key").is_none());
    for cfg in [chat, speech] {
        assert!(cfg.get("persona").is_none() && cfg.get("print").is_none());
    }
    Ok(())
}
pub fn defaults() -> V {
    let mut cfg = json!({
"name":"热猫","wake":"你好热猫","voice":false,"identity":"open","save_guest_voice":true,"idle":30,"pause":600,
"model":"gpt-6.3-astra","chat_url":"https://boluotoken.com/v1/chat/completions","chat_key":"",
"engine":"classic","seed_key":"","seed_voice":voice::realtime::VOICES[0].0,
"asr":"doubao","asr_url":"https://api.siliconflow.cn/v1/audio/transcriptions","asr_model":"FunAudioLLM/SenseVoiceSmall","asr_key":"",
"tts_url":"https://api.siliconflow.cn/v1/audio/speech","tts_model":"FunAudioLLM/CosyVoice2-0.5B","speaker":"FunAudioLLM/CosyVoice2-0.5B:alex","tts_key":"",
"persona":"你是一只机灵、温柔的桌面猫。用自然简洁的中文交流。","turn_steps":6,"auto_memory":true,"tools":true,"terminal":false,"scripts":false,"script_mode":"review","host_review":false,"edit":false,"files":false,"voice_create":false,"voice_read":false,"web":false,"guest_search":false,"volume":false,"notify":true,"serial":"","search_url":"","print":[]});
    cfg["astra_high"] = json!(true);
    cfg["daily_key"] = json!("");
    cfg["daily_url"] = json!("https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions");
    cfg["daily_model"] = json!("qwen3.7-flash");
    cfg["model_fallback"] = json!(true);
    cfg["proactive"] = json!(false);
    cfg["mcp"] = json!(false);
    cfg["reply_style"] = json!("natural");
    cfg["tone_continuity"] = json!(true);
    cfg["quiet_start"] = json!(0);
    cfg["quiet_end"] = json!(0);
    cfg
}

pub fn model_ready(cfg: &V) -> bool {
    ["chat", "daily"].iter().any(|s| {
        !field(cfg, &format!("{s}_key")).trim().is_empty()
            && !field(cfg, &format!("{s}_url")).trim().is_empty()
    })
}
pub fn public(mut cfg: V) -> V {
    if let Some(values) = cfg.as_object_mut() {
        for (k, v) in values.iter_mut() {
            if k.ends_with("_key") {
                *v = json!(v.as_str().is_some_and(|s| !s.trim().is_empty()))
            }
        }
    }
    cfg["print"] = json!(cfg["print"].as_array().is_some_and(|v| v.len() == 192));
    cfg
}
impl Store {
    pub fn open(path: &std::path::Path) -> R<Self> {
        let c = Connection::open(path)?;
        c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS mobile(hash BLOB PRIMARY KEY,expires INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS prefs(id INTEGER PRIMARY KEY,body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS chats(id INTEGER PRIMARY KEY AUTOINCREMENT,title TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS msg(id INTEGER PRIMARY KEY,chat INTEGER REFERENCES chats(id) ON DELETE CASCADE,role TEXT,txt TEXT);
CREATE TABLE IF NOT EXISTS msg_files(msg INTEGER PRIMARY KEY REFERENCES msg(id) ON DELETE CASCADE, receipts TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS msg_web(msg INTEGER PRIMARY KEY REFERENCES msg(id) ON DELETE CASCADE, details TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS msg_voice(msg INTEGER PRIMARY KEY REFERENCES msg(id) ON DELETE CASCADE, speaker TEXT NOT NULL, private INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS msg_chat ON msg(chat,id);
CREATE TABLE IF NOT EXISTS memories(id INTEGER PRIMARY KEY AUTOINCREMENT,txt TEXT UNIQUE,at INTEGER);")?;
        memory::initialize(&c)?;
        jobs::initialize(&c)?;
        goals::initialize(&c)?;
        Ok(Self(c))
    }
    pub fn setting(&self) -> R<V> {
        let mut cfg = defaults();
        if let Some(s) = self
            .0
            .query_row("SELECT body FROM prefs WHERE id=1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        {
            let v: V = serde_json::from_str(&s)?;
            for (k, x) in v.as_object().ok_or("设置损坏")? {
                // Read the 1.4.0 daily profile without rewriting the database.
                let target = match k.as_str() {
                    "qwen_key" => "daily_key",
                    "qwen_url" => "daily_url",
                    "qwen_model" => "daily_model",
                    _ => k.as_str(),
                };
                if target == k || v.get(target).is_none() {
                    cfg[target] = x.clone()
                }
            }
        }
        Ok(cfg)
    }
    pub fn save(&self, cfg: &V) -> R<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO prefs VALUES(1,?)",
            [cfg.to_string()],
        )?;
        Ok(())
    }
    pub fn patch(&self, p: &V) -> R<()> {
        let mut cfg = self.setting()?;
        for (k, x) in p.as_object().ok_or("无效设置")? {
            if k == "print" {
                return Err("请单独录入声纹".into());
            }
            let old = &cfg[k];
            if old.is_null()
                || std::mem::discriminant(old) != std::mem::discriminant(x)
                || x.to_string().len() > 4096
            {
                return Err("无效设置项".into());
            }
            cfg[k] = x.clone();
        }
        if !matches!(
            cfg["reply_style"].as_str(),
            Some("natural" | "brief" | "gentle" | "lively")
        ) {
            return Err("未知交流风格".into());
        }
        for key in ["quiet_start", "quiet_end"] {
            if !matches!(cfg[key].as_u64(), Some(0..=23)) {
                return Err("免打扰时间应为 0 至 23 的整点".into());
            }
        }
        if !matches!(cfg["turn_steps"].as_u64(), Some(2..=12)) {
            return Err("每轮模型步数须为 2 到 12 的整数".into());
        }
        if !matches!(cfg["script_mode"].as_str(), Some("review" | "auto")) {
            return Err("未知脚本模式".into());
        }
        if p["scripts"] == false {
            cfg["script_mode"] = json!("review");
        }
        if !matches!(cfg["engine"].as_str(), Some("classic" | "seeduplex"))
            || !voice::realtime::VOICES
                .iter()
                .any(|(id, _)| cfg["seed_voice"] == *id)
        {
            return Err("请选择受支持的语音引擎和豆包音色".into());
        }
        if cfg["engine"] == "seeduplex" && field(&cfg, "seed_key").trim().is_empty() {
            return Err("请填写豆包实时语音 API Key，或先切回经典模式".into());
        }
        if !matches!(
            cfg["identity"].as_str(),
            Some("open" | "owner" | "identify")
        ) || !matches!(cfg["asr"].as_str(), Some("doubao" | "file"))
        {
            return Err("未知模式".into());
        }
        if cfg["identity"] != "open" && cfg["print"].as_array().is_none_or(|v| v.len() != 192) {
            return Err("请先录入声纹".into());
        }
        if !matches!(cfg["idle"].as_u64(), Some(5..=600))
            || !matches!(cfg["pause"].as_u64(), Some(300..=2000))
        {
            return Err("等待时间须为 5–600 秒，断句 300–2000 毫秒".into());
        }
        if p.get("asr").is_some()
            && self.setting()?["asr"] != cfg["asr"]
            && p.get("asr_key").is_none()
        {
            cfg["asr_key"] = json!("");
        }
        let word = cfg["wake"].as_str().ok_or("请输入唤醒词")?;
        if word.is_empty() {
            return Err("请输入唤醒词".into());
        }
        voice_core::wake::validate(word)?;
        for k in ["chat_url", "daily_url", "tts_url", "asr_url", "search_url"] {
            let s = cfg[k].as_str().unwrap_or_default().to_string();
            if k != "search_url" && p.get(k).is_some() && self.setting()?[k] != cfg[k] {
                let key = k.replace("_url", "_key");
                if p.get(&key).is_none() {
                    cfg[&key] = json!("");
                }
            }
            if !s.is_empty() {
                let u = url::Url::parse(&s)?;
                if u.scheme() != "https"
                    && !(u.scheme() == "http" && u.host_str() == Some("127.0.0.1"))
                {
                    return Err("接口需要 HTTPS 或本机地址".into());
                }
            }
        }
        for (prefix, model) in [("chat", "model"), ("daily", "daily_model")] {
            let key = format!("{prefix}_key");
            let address = format!("{prefix}_url");
            if !field(&cfg, &key).trim().is_empty()
                && (field(&cfg, model).trim().is_empty() || field(&cfg, &address).trim().is_empty())
            {
                return Err("已填写密钥的模型需要接口地址和模型名".into());
            }
        }
        self.save(&cfg)
    }
    pub fn active(&self) -> R<i64> {
        Ok(self
            .0
            .query_row(
                "SELECT COALESCE((SELECT body FROM prefs WHERE id=2),'0')",
                [],
                |r| r.get::<_, String>(0),
            )?
            .parse()?)
    }
    pub fn select(&self, id: i64) -> R<()> {
        if id != 0 {
            self.0
                .query_row("SELECT id FROM chats WHERE id=?", [id], |_| Ok(()))?;
        }
        self.0
            .execute("INSERT OR REPLACE INTO prefs VALUES(2,?)", [id.to_string()])?;
        Ok(())
    }
    pub fn start(&self, text: &str, speaker: Option<Who>) -> R<i64> {
        Ok(self.start_turn(text, speaker)?.0)
    }
    pub fn start_turn(&self, text: &str, speaker: Option<Who>) -> R<(i64, i64)> {
        let tx = self.0.unchecked_transaction()?;
        let mut id = self.active()?;
        if id == 0 {
            self.0.execute(
                "INSERT INTO chats(title) VALUES(?)",
                [text.chars().take(24).collect::<String>()],
            )?;
            id = self.0.last_insert_rowid();
            self.select(id)?
        }
        let msg = self.message(id, "user", text, speaker)?;
        tx.commit()?;
        Ok((id, msg))
    }
    fn message(&self, id: i64, role: &str, t: &str, speaker: Option<Who>) -> R<i64> {
        self.0.execute(
            "INSERT INTO msg(chat,role,txt) VALUES (?,?,?)",
            params![id, role, t],
        )?;
        let msg = self.0.last_insert_rowid();
        if let Some(who) = speaker {
            self.0.execute(
                "INSERT INTO msg_voice(msg,speaker,private) VALUES(?,?,?)",
                params![msg, who.label(), who.personal()],
            )?;
        }
        Ok(msg)
    }
    pub fn last_message(&self) -> R<i64> {
        Ok(self.0.query_row(
            "SELECT coalesce(max(id),0) FROM msg WHERE chat=?",
            [self.active()?],
            |r| r.get(0),
        )?)
    }
    pub fn reply(
        &self,
        id: i64,
        text: &str,
        speaker: Option<Who>,
        web: Option<&sources::Sources>,
        files: &[V],
    ) -> R<()> {
        let tx = self.0.unchecked_transaction()?;
        self.write_reply(id, text, speaker, web, files)?;
        tx.commit()?;
        Ok(())
    }
    pub fn write_reply(
        &self,
        id: i64,
        text: &str,
        speaker: Option<Who>,
        web: Option<&sources::Sources>,
        files: &[V],
    ) -> R<()> {
        let msg = self.message(id, "assistant", text, speaker)?;
        self.attach(msg, files)?;
        if let Some(web) = web {
            self.0.execute(
                "INSERT INTO msg_web(msg,details) VALUES(?,?)",
                params![msg, serde_json::to_string(web)?],
            )?;
        }
        Ok(())
    }
    pub fn timeline(&self, id: i64, n: i64) -> R<Vec<V>> {
        self.rows(id, n, true, i64::MAX)
    }
    pub fn history(&self, id: i64, n: i64) -> R<Vec<V>> {
        self.rows(id, n, false, i64::MAX)
    }
    pub fn history_until(&self, id: i64, end: i64) -> R<Vec<V>> {
        self.rows(id, RECENT_MESSAGES, false, end)
    }
    fn rows(&self, id: i64, n: i64, display: bool, end: i64) -> R<Vec<V>> {
        // The authenticated timeline can show saved guest transcripts. Model history
        // must omit those turns, including the assistant side, before limiting rows.
        let sql = if display {
            "SELECT role,txt,details,m.id,v.speaker,f.receipts,
                (SELECT status FROM tool_audit WHERE user_msg=m.id AND tool IN ('remember','correct_memory') ORDER BY id DESC LIMIT 1)
             FROM msg m
             LEFT JOIN msg_files f ON m.id=f.msg
             LEFT JOIN msg_web w ON m.id=w.msg LEFT JOIN msg_voice v ON m.id=v.msg
             WHERE chat=? AND m.id<=? ORDER BY m.id DESC LIMIT ?"
        } else {
            "SELECT role,txt FROM msg m LEFT JOIN msg_voice v ON m.id=v.msg
             WHERE chat=? AND m.id<=? AND role IN ('user','assistant')
               AND coalesce(v.private,1)=1 ORDER BY m.id DESC LIMIT ?"
        };
        let mut q = self.0.prepare(sql)?;
        let mut v = q
            .query_map([id, end, if display { n } else { -1 }], |r| {
                let mut m = json!({"role":r.get::<_,String>(0)?,"content":r.get::<_,String>(1)?});
                if display && m["role"] == "receipt" {
                    m["role"] = json!("assistant");
                    m["receipt"] = json!(true);
                }
                if m["role"] == "assistant" {
                    if let Some(body) = m["content"].as_str() {
                        let clean = dialog::history_text(body);
                        if clean != body {
                            m["content"] = json!(clean);
                        }
                    }
                }
                if display {
                    m["id"] = json!(r.get::<_, i64>(3)?);
                    if let Some(status) = r.get::<_, Option<String>>(6)? {
                        m["memoryWrite"] = json!(status);
                    }
                    if let Some(speaker) = r.get::<_, Option<String>>(4)? {
                        // Legacy speaker labels stay in SQLite. Never infer owner
                        // access from a label: the private flag controls history.
                        m["voice"] = json!(Who::display_label(&speaker));
                    }
                    if let Some(raw) = r.get::<_, Option<String>>(5)? {
                        if let Ok(files) = serde_json::from_str::<Vec<V>>(&raw) {
                            m["files"] = V::Array(files);
                        }
                    }
                    if m["role"] == "assistant"
                        && m.get("files").is_none()
                        && dialog::attachment_notice(field(&m, "content"))
                    {
                        m["content"] = json!("这条旧回复没有对应的附件。");
                    }
                    if let Some(raw) = r.get::<_, Option<String>>(2)? {
                        if let Ok(v) = serde_json::from_str::<V>(&raw) {
                            m["web"] = v;
                        }
                    }
                }
                Ok(m)
            })?
            // Older builds saved both the notice and its model echoes as
            // assistant text. Keep the original timeline, omit them from prompts.
            .filter(|row| {
                display
                    || !row.as_ref().is_ok_and(|m| {
                        m["role"] == "assistant"
                            && (dialog::attachment_notice(field(m, "content"))
                                || dialog::invalid_notice(field(m, "content")))
                    })
            })
            .take(n as usize)
            .collect::<Result<Vec<_>, _>>()?;
        v.reverse();
        Ok(v)
    }
    pub fn list(&self, sql: &str) -> R<Vec<V>> {
        let mut q = self.0.prepare(sql)?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|s| Ok(serde_json::from_str(&s?)?)).collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume() -> R<()> {
        let s = Store::open(":memory:".as_ref())?;
        assert_eq!(s.active()?, 0);
        let id = s.start("猫", None)?;
        s.start("狗", None)?;
        assert_eq!(s.history(id, 5)?.len(), 2);
        s.select(0)?;
        assert_ne!(id, s.start("新", None)?);
        s.select(id)?;
        assert_eq!(s.active()?, id);
        Ok(())
    }
    #[test]
    fn reminders() -> R<()> {
        let s = Store::open(":memory:".as_ref())?;
        let id = s.job("提醒", "a", 10, 60)?;
        s.job("提醒", "b", 20, 0)?;
        assert_eq!(s.due(400)?.len(), 2);
        assert!(s.due(401)?.is_empty());
        s.cancel_job(id, None)?;
        assert_eq!(
            s.jobs()?.iter().find(|v| v["text"] == "a").unwrap()["status"],
            "已取消"
        );
        assert!(s.due(700)?.is_empty());
        Ok(())
    }
    #[test]
    fn secret() -> R<()> {
        let s = Store::open(":memory:".as_ref())?;
        s.patch(&json!({"chat_key":"private-key"}))?;
        assert!(!public(s.setting()?).to_string().contains("private-key"));
        assert!(s.patch(&json!({"identity":"owner"})).is_err());
        Ok(())
    }
}

#[test]
fn old_daily_profile_reads_without_key_leak_or_implicit_rewrite() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    d.save(&json!({"qwen_model":"qwen-flash","qwen_url":"https://example.net/v1/chat/completions","qwen_key":"fixture-private"}))?;
    let c = d.setting()?;
    assert_eq!(c["daily_key"], "fixture-private");
    assert_eq!(c["daily_model"], "qwen-flash");
    assert!(!public(c).to_string().contains("fixture-private"));
    d.patch(&json!({"daily_model":"custom/model"}))?;
    assert_eq!(d.setting()?["daily_key"], "fixture-private");
    d.patch(&json!({"daily_url":"https://example.org/v1/chat/completions"}))?;
    assert_eq!(d.setting()?["daily_key"], "");
    Ok(())
}
