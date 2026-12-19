//! Provider control tokens are never authority. Only structured tool_calls can run.
//! Hold a possible prefix across SSE boundaries, including full-width separators.
use super::*;

fn control(s: &str, final_part: bool) -> Option<usize> {
    for (pos, _) in s.match_indices(['<', '＜']) {
        let mut word = String::new();
        let mut bars = false;
        let mut ended = false;
        for c in s[pos..].chars().skip(1) {
            if c.is_whitespace() && !word.is_empty() && !bars {
                break;
            }
            if c.is_whitespace() || (word.is_empty() && c == '/') {
                continue;
            }
            if ['|', '｜', '∣', '‖'].contains(&c) {
                if !word.is_empty() {
                    break;
                }
                bars = true;
                continue;
            }
            if !c.is_ascii_alphabetic() && c != '_' {
                ended = true;
                break;
            }
            word.push(c.to_ascii_lowercase());
            if word.len() > 16 {
                break;
            }
        }
        let keys = [
            "dsml",
            "tool_call",
            "tool_calls",
            "function_calls",
            "function_call",
        ];
        if keys.contains(&word.as_str())
            || (bars
                && matches!(
                    word.as_str(),
                    "calls" | "invoke" | "parameter" | "tool_calls_begin" | "tool_call_begin"
                ))
        {
            return Some(pos);
        }
        if (!final_part || bars)
            && !ended
            && (keys.iter().any(|key| key.starts_with(&word)) || bars)
        {
            return Some(pos);
        }
    }
    None
}
// Legacy UI captions are not a model answer. Match only the standalone
// receipt, never a question about it or a reference in a code example.
pub fn attachment_notice(s: &str) -> bool {
    if !s.contains("已生成附件") {
        return false;
    }
    let line = s
        .trim()
        .trim_matches(['*', '\x60', '。', '！', '!', '.'])
        .trim();
    let Some(label) = line.strip_suffix("已生成附件") else {
        return false;
    };
    let label = label.trim_end_matches([' ', '·', '：', ':', '*', '\x60', '\t', '\n']);
    label == "主机命令" || (label.ends_with(".py") && workspace::validate_name(label).is_ok())
}

const INVALID: &str = "模型返回了无效的操作格式，这部分指令没有执行，请再试一次。";
pub fn invalid_notice(s: &str) -> bool {
    s.contains(INVALID) && clean(s, true).0.trim() == INVALID
}
pub fn history_text(s: &str) -> &str {
    if control(s, true).is_some() {
        INVALID
    } else {
        let mut rest = s;
        while let Some((tag, tail)) = prefix(rest.trim_start()) {
            if !tag.eq_ignore_ascii_case("chat") && emotion(&tag.to_ascii_lowercase()).is_none() {
                break;
            }
            rest = tail.trim_start();
        }
        rest
    }
}

fn prefix(s: &str) -> Option<(&str, &str)> {
    let inner = s.strip_prefix(['[', '【', '［'])?;
    let (raw, tail) = inner.split_once([']', '】', '］'])?;
    (!tail.starts_with('(')).then_some((raw.trim(), tail))
}

fn emotion(raw: &str) -> Option<(&str, u8)> {
    let raw = match raw.split_once([':', '：']) {
        Some((key, rest)) if key.trim() == "chat" => rest.trim(),
        _ => raw,
    };
    let (name, value) = raw.split_once([':', '：']).unwrap_or((raw, "55"));
    let name = name.trim();
    match name {
        "neutral" | "happy" | "sad" | "playful" | "curious" | "angry" | "surprised" | "sleepy"
        | "thinking" | "sweet" | "comfort" => {
            Some((name, value.trim().parse::<u16>().ok()?.min(100) as u8))
        }
        _ => None,
    }
}

pub fn clean(s: &str, final_part: bool) -> (String, String, u8) {
    let mut plain = String::new();
    let mut rest = &s[..control(s, final_part).unwrap_or(s.len())];
    let mut mood = "neutral".to_string();
    let mut level = 0;
    while let Some(i) = rest.find(['[', '【', '［']) {
        plain.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find([']', '】', '］']) else {
            if final_part || rest.len() > 80 {
                plain.push_str(rest)
            }
            rest = "";
            break;
        };
        let end = j + rest[j..].chars().next().unwrap().len_utf8();
        let raw = rest[rest.chars().next().unwrap().len_utf8()..j]
            .trim()
            .to_ascii_lowercase();
        // A following '(' turns a bracketed word into a Markdown link.
        if end == rest.len() && !final_part {
            rest = "";
            break;
        }
        if raw == "chat" && !rest[end..].starts_with('(') {
            rest = &rest[end..];
            continue;
        }
        if let Some((name, strength)) = emotion(&raw).filter(|_| !rest[end..].starts_with('(')) {
            mood = name.into();
            level = strength;
        } else if raw == "happiness?" {
            let t = rest[end..].trim_start();
            if let Some(next) = t
                .strip_prefix("Let me pick:")
                .or_else(|| t.strip_prefix("letmepick:"))
            {
                rest = next.trim_start();
                continue;
            }
            if !final_part && t.len() < 16 {
                rest = "";
                break;
            }
        } else {
            plain.push_str(&rest[..end])
        }
        rest = &rest[end..];
    }
    plain.push_str(rest);
    (plain, mood, level)
}

// A provider's acknowledgement is not a receipt. Only examine the reply,
// never infer user intent or authorize a write from this text.
pub(super) fn memory_claim(text: &str) -> bool {
    text.split(['。', '！', '!', '，', ',', '\n']).any(|part| {
        let part = part.trim_start_matches([' ', '*', '～', '~']);
        let part = part.strip_prefix('我').unwrap_or(part);
        let part = part
            .strip_prefix("已经")
            .or_else(|| part.strip_prefix('已'))
            .unwrap_or(part);
        let part = part
            .strip_prefix("帮你")
            .or_else(|| part.strip_prefix("给你"))
            .unwrap_or(part);
        [
            "记住了",
            "记下了",
            "记下来了",
            "保存到长期记忆",
            "写入长期记忆",
            "保存了这条记忆",
        ]
        .iter()
        .any(|s| part.starts_with(s))
            && !part.ends_with(['？', '?'])
            && !part.starts_with("记住了吗")
    })
}

// Conservative guard for first-person and direct completion claims. Never
// infer tool arguments or run a repair from these words.
pub(super) fn action_claim(text: &str) -> Option<tools::registry::Effect> {
    use tools::registry::Effect::*;
    text.split(['。', '！', '!', '\n']).find_map(|sentence| {
        let s = sentence.trim_matches([' ', '*', '~', '～']);
        if s.ends_with(['？', '?'])
            || s.starts_with("你已")
            || [
                "例如",
                "示例",
                "假如",
                "如果",
                "是否",
                "没有",
                "未能",
                "无法",
                "并未",
                "还没",
                "尚未",
                "未设置",
                "没设置",
                "未保存",
                "未创建",
                "未执行",
                "未运行",
            ]
            .iter()
            .any(|w| s.contains(w))
        {
            return None;
        }
        let has = |words: &[&str]| words.iter().any(|w| s.contains(w));
        if has(&["提醒你", "提醒您", "叫你", "叫您"]) && has(&["我会", "我将", "会在", "到时叫你"])
        {
            return Some(Plan);
        }
        if !has(&[
            "已",
            "设置好",
            "安排好",
            "保存好",
            "创建好",
            "调好",
            "帮你设了",
            "帮你安排了",
        ]) {
            return None;
        }
        if [
            "已保存",
            "已为你保存",
            "已经保存好了",
            "我已保存",
            "保存好了",
        ]
        .contains(&s)
        {
            return Some(Write);
        }
        if has(&["提醒", "闹钟", "后台任务", "定时任务", "条件触发"])
            && has(&[
                "设",
                "安排",
                "登记",
                "添加",
                "创建",
                "提交",
                "排入",
                "入队",
                "建好",
                "添加好",
                "加好",
            ])
        {
            Some(Plan)
        } else if has(&["文件", "工作区", ".txt", ".md", ".py"]) && has(&["保存", "写入", "另存"])
        {
            Some(Write)
        } else if has(&["音量", "亮度"]) && has(&["调", "设置"]) {
            Some(Device)
        } else if has(&["脚本"]) && has(&["执行", "运行"]) {
            Some(Script)
        } else {
            None
        }
    })
}

const LIMIT: usize = 64_000;
#[derive(Default)]
pub(super) struct Delivery {
    pub sent: usize,
    pending: String,
    last_preview: Option<std::time::Instant>,
}
impl Delivery {
    pub fn push(
        &mut self,
        turn: &Turn,
        part: &str,
        speak: bool,
        draft: bool,
        allow_chat: bool,
    ) -> R<()> {
        turn.check()?;
        self.pending.push_str(part);
        if self.pending.len() > LIMIT {
            return Err("回复超过单轮限制".into());
        }
        if turn.job != 0 || !draft {
            return Ok(());
        }
        let stream = speak || (allow_chat && pure_chat(&self.pending));
        // Do not publish a tentative voice action claim in a mirrored chat.
        if turn.voice && !stream {
            return Ok(());
        }
        // Coalesce tiny deltas. Sentence endings bypass the draft refresh limit.
        if !part.ends_with(['。', '！', '？', '\n', '!', '?'])
            && self
                .last_preview
                .is_some_and(|t| t.elapsed() < Duration::from_millis(45))
        {
            return Ok(());
        }
        self.last_preview = Some(std::time::Instant::now());
        let (text, mood, strength) = clean(&self.pending, false);
        if attachment_notice(&text) || memory_claim(&text) || action_claim(&text).is_some() {
            return Ok(());
        }
        let a = &turn.app;
        if turn.voice {
            if let Some(rest) = text.get(self.sent..).filter(|s| {
                !s.is_empty()
                    && (s.chars().take(100).count() >= 100
                        || s.ends_with(['。', '！', '？', '\n', '!', '?']))
            }) {
                a.voice.say(turn.rev, rest, &mood, strength)?;
                self.sent = text.len();
            }
        }
        if a.sessions.set_draft(turn.rev, text) {
            a.events.signal();
        }
        Ok(())
    }
}
pub(super) fn pure_chat(s: &str) -> bool {
    prefix(s.trim_start()).is_some_and(|(tag, _)| {
        let lower = tag.to_ascii_lowercase();
        lower == "chat"
            || (lower
                .split_once([':', '：'])
                .is_some_and(|(k, _)| k.trim() == "chat")
                && emotion(&lower).is_some())
    })
}
pub(super) fn malformed(s: &str) -> bool {
    control(s, true).is_some()
}
pub(super) fn invalid() -> String {
    INVALID.to_owned()
}

#[test]
fn combined_chat_emotion_is_never_content() {
    for tag in [
        "[chat:curious]",
        "【CHAT：curious：55】",
        "［chat:curious］",
        "[chat][curious]",
    ] {
        let s = format!("{tag} 真的没有记录啦");
        assert!(pure_chat(&s));
        assert_eq!(history_text(&s), "真的没有记录啦");
        assert_eq!(
            clean(&s, true),
            (" 真的没有记录啦".into(), "curious".into(), 55)
        );
        for (i, _) in s.char_indices() {
            assert!(" 真的没有记录啦".starts_with(&clean(&s[..i], false).0));
        }
    }
    for s in [
        "[chat:curious](https://example.org)",
        "[chat:other]",
        "[示例]",
    ] {
        assert_eq!(clean(s, true).0, s);
        assert_eq!(history_text(s), s);
        assert!(!pure_chat(s));
    }
}

#[test]
fn controls_split_at_every_character() {
    assert!(invalid_notice(&format!("[chat][sad:50]{INVALID}")));
    assert!(!invalid_notice(&format!("提示是 {INVALID} 这是什么意思？")));
    for marker in [
        "<｜｜DSML｜｜calls>",
        "< | | DSML | | invoke name=\"volume\">",
        "<|DSML|parameter>",
        "<tool_call>",
        "<tool_call name=\"volume\">",
        "<‖DSML‖calls>",
        "＜｜DSML｜calls＞",
        "<function_calls>",
        "</｜｜DSML｜｜calls>",
    ] {
        let s = format!("正常{marker}secret");
        for (i, _) in s.char_indices().skip(2) {
            assert_eq!(clean(&s[..i], false).0, "正常", "{marker} {i}");
        }
        assert_eq!(clean(&s, true).0, "正常");
        assert_eq!(history_text(&s), INVALID);
    }
    for s in [
        "x < 3 && y > 2",
        "Vec<T>",
        "<div>正常</div>",
        "[happy](url)",
        "2 < 3",
        "a[0]",
    ] {
        assert_eq!(clean(s, true).0, s);
    }
}
