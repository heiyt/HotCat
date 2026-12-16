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
        s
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
        let (k, v) = raw.split_once([':', '：']).unwrap_or((&raw, "55"));
        if raw == "chat" && !rest[end..].starts_with('(') {
            rest = &rest[end..];
            continue;
        }
        if matches!(
            k.trim(),
            "neutral"
                | "happy"
                | "sad"
                | "playful"
                | "curious"
                | "sleepy"
                | "angry"
                | "surprised"
                | "thinking"
                | "sweet"
                | "comfort"
        ) && !rest[end..].starts_with('(')
            && v.trim().parse::<u16>().is_ok()
        {
            mood = k.trim().into();
            level = v.trim().parse::<u16>().unwrap().min(100) as u8;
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
        if attachment_notice(&text) {
            return Ok(());
        }
        let a = &turn.app;
        if turn.voice {
            if let Some(rest) = text.get(self.sent..).filter(|s| {
                !s.is_empty()
                    && (s.chars().take(100).count() >= 100
                        || s.ends_with(['。', '！', '？', '\n', '!', '?']))
            }) {
                a.say(turn.rev, rest, &mood, strength)?;
                self.sent = text.len();
            }
        }
        let mut l = a.live.lock().unwrap();
        if l.turn == turn.rev {
            l.draft = text
        }
        Ok(())
    }
}
pub(super) fn pure_chat(s: &str) -> bool {
    s.trim_start().starts_with("[chat]")
}
pub(super) fn malformed(s: &str) -> bool {
    control(s, true).is_some()
}
pub(super) fn invalid() -> String {
    INVALID.to_owned()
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
