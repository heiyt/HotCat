//! Adapted from HotDog src/farewell.rs (Apache-2.0).
// A precise local path also works without a model. Indirect goodbyes use the
// current turn's model marker, guarded against common quotes and negations.
pub fn allowed(text: &str) -> bool {
    ![
        "?",
        "？",
        "怎么",
        "什么意思",
        "翻译",
        "造句",
        "举例",
        "别挂",
        "别说再见",
        "不要挂",
        "不要结束",
        "别结束",
        "不想结束",
        "不是要",
        "不说再见",
        "别走",
        "不要走",
        "能不能",
        "有没有",
        "“",
        "”",
        "「",
        "」",
        "[end]",
    ]
    .iter()
    .any(|x| text.contains(x))
}

pub fn direct(text: &str, name: &str) -> bool {
    if !allowed(text) {
        return false;
    }
    let clean = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    };
    let s = clean(text);
    let name = clean(name);
    let s = s
        .strip_prefix(&name)
        .or_else(|| s.strip_suffix(&name))
        .unwrap_or(&s);
    let s = s.trim_end_matches(['啦', '呀', '吧', '哈', '啊', '喽', '哦', '咯']);
    matches!(
        s,
        "再见"
            | "拜拜"
            | "拜了"
            | "拜"
            | "下次见"
            | "回头见"
            | "明天见"
            | "挂断"
            | "挂电话"
            | "挂了"
            | "我先挂了"
            | "结束通话"
            | "结束对话"
            | "挂断电话"
            | "先不聊了"
            | "不聊了"
            | "今天就到这里"
            | "今天先聊到这儿"
            | "今天先聊到这里"
            | "先聊到这"
            | "bye"
            | "byebye"
            | "goodbye"
    )
}

// The realtime model speaks directly. Never require an audible control tag,
// and never let a farewell in the assistant's text end a call on its own.
pub fn seed(user: &str, reply: &str, name: &str) -> bool {
    if !allowed(user) {
        return false;
    }
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    };
    let raw = norm(user);
    if raw.is_empty() || raw == "拜" || raw.chars().count() > 40 {
        return false;
    }
    let name = norm(name);
    let mut s = raw.as_str();
    for _ in 0..5 {
        let old = s;
        s = s
            .strip_prefix(&name)
            .or_else(|| s.strip_suffix(&name))
            .unwrap_or(s);
        for prefix in [
            "那就",
            "那我就",
            "好了",
            "好吧",
            "好的",
            "行了",
            "谢谢你",
            "谢谢",
            "嗯嗯",
            "嗯",
            "好",
            "行",
            "那",
            "咱们",
            "我们",
            "请帮我",
            "请",
        ] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest;
                break;
            }
        }
        s = s.trim_end_matches([
            '啦', '呀', '吧', '哈', '啊', '喽', '哦', '咯', '嘛', '呢', '噢', '喔', '哟', '了',
        ]);
        if s == old {
            break;
        }
    }
    if s.is_empty() || s == "拜" {
        return false;
    }
    if direct(user, &name)
        || direct(s, &name)
        || matches!(
            s,
            "拜拜拜"
                | "拜拜拜拜"
                | "再见再见"
                | "再见拜拜"
                | "拜拜再见"
                | "再会"
                | "下次再聊"
                | "回头再聊"
                | "下次聊"
                | "改天再聊"
                | "有空再聊"
                | "今天就聊到这"
                | "今天就聊到这里"
                | "今天就到这"
                | "就聊到这"
                | "先聊到这里"
                | "先不聊"
                | "不聊"
                | "先挂"
                | "我挂"
                | "我先挂"
                | "挂掉电话"
                | "结束聊天"
                | "结束本次对话"
                | "结束本次通话"
                | "下次再见"
                | "我先走了拜拜"
                | "我先走了再见"
                | "拜拜下次见"
                | "再见下次见"
        )
    {
        return true;
    }
    let soft = matches!(
        s,
        "晚安"
            | "我要睡觉"
            | "我睡觉去"
            | "我得走"
            | "我先走"
            | "我去忙"
            | "我先去忙"
            | "我去睡"
            | "我先睡"
            | "我要走"
            | "我去上班"
            | "我先去吃饭"
            | "我得去开会"
            | "我先忙"
    );
    let answer = norm(reply);
    soft && [
        "拜拜",
        "再见",
        "下次",
        "回头聊",
        "晚安",
        "好梦",
        "先忙",
        "再聊",
        "明天见",
        "路上小心",
    ]
    .iter()
    .any(|w| answer.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seed_end_requires_user_intent() {
        for text in [
            "好的，热猫，那先不聊了。",
            "那就下次再聊吧",
            "嗯嗯拜拜啦！",
            "热猫再见哦",
            "再见再见",
            "好，今天就聊到这里吧",
            "我先去忙了",
            "晚安啦",
            "拜拜，热猫！",
        ] {
            assert!(seed(text, "晚安，我们下次聊！", "热猫"), "{text}")
        }
        for text in [
            "不要挂断",
            "等一下，别说再见",
            "他说拜拜",
            "我先走了是什么意思",
            "晚安怎么说",
            "再见用日语怎么说",
            "我还没说完",
            "你想挂断吗",
            "你说一次再见",
            "我去忙了但是还有个问题",
            "播放再见",
            "拜",
            "我不想结束",
        ] {
            assert!(!seed(text, "再见，下次聊！", "热猫"), "{text}")
        }
        assert!(!seed("我要睡觉了", "想听一个故事吗？", "热猫"));
    }
    #[test]
    fn distinguish_intent() {
        for s in [
            "再见，热猫！",
            "热猫，拜拜啦。",
            "今天先聊到这儿",
            "bye bye",
        ] {
            assert!(direct(s, "热猫"))
        }
        for s in [
            "再见用英语怎么说",
            "别挂断",
            "他刚才说再见",
            "我不想结束聊天",
            "「再见」",
        ] {
            assert!(!direct(s, "热猫"))
        }
        assert!(!allowed("请不要挂断"));
        assert!(allowed("我得去开会了，下次再聊"));
    }
}
