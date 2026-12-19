//! Decide once from the current request, never from recalled text or tool output.
use super::*;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Daily,
    Complex,
}
impl Slot {
    fn other(self) -> Self {
        match self {
            Self::Daily => Self::Complex,
            Self::Complex => Self::Daily,
        }
    }
    fn prefix(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Complex => "chat",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Daily => "日常",
            Self::Complex => "复杂",
        }
    }
    fn ready(self, cfg: &V) -> bool {
        let prefix = self.prefix();
        !field(cfg, &format!("{prefix}_key")).trim().is_empty()
            && !field(cfg, &format!("{prefix}_url")).trim().is_empty()
    }
}
fn complex(text: &str) -> bool {
    let q = text.trim().to_ascii_lowercase();
    if q.starts_with("用日常模型") || q.starts_with("日常回答") {
        return false;
    }
    if [
        "用astra",
        "用 astra",
        "用gpt-6.3",
        "用 gpt-6.3",
        "用复杂模型",
        "深度回答",
        "用深度模型",
    ]
    .iter()
    .any(|p| q.starts_with(p))
    {
        return true;
    }
    let task = [
        "证明一下",
        "证明以下",
        "求解",
        "微积分",
        "数学建模",
        "计算复杂度",
        "逻辑推理",
        "深度思考",
        "认真思考",
        "详细解释",
        "详细对比",
        "分析比较",
        "深入分析",
        "深度分析",
        "详细分析",
        "分析原因",
        "分析一下",
        "排查",
        "调试",
        "定位故障",
        "为什么会",
        "报错",
        "修复",
        "重构",
        "写代码",
        "写一个程序",
        "写脚本",
        "代码审查",
        "优化方案",
        "设计方案",
        "架构设计",
        "系统设计",
        "分步推理",
        "推导",
        "数学证明",
        "制定计划",
        "制定一个计划",
        "详细规划",
        "对比分析",
        "利弊",
        "可行性",
        "一步步",
        "traceback",
        "debug",
        "refactor",
        "root cause",
        "step by step",
        "```",
    ];
    let engineering = [
        "代码", "算法", "程序", "函数", "架构", "系统", "电路", "硬件", "固件", "脚本", "方案",
        "计划", "参数", "rust", "python", "c++", "sql",
    ];
    let work = [
        "写",
        "实现",
        "设计",
        "开发",
        "分析",
        "解决",
        "排错",
        "改进",
        "改造",
        "优化",
        "比较",
        "对比",
        "制定",
        "规划",
        "搭建",
        "修改",
        "检查",
        "如何",
        "怎么",
        "implement",
        "write",
        "design",
        "compare",
    ];
    q.chars().count() >= 320
        || task.iter().any(|s| q.contains(s))
        || (engineering.iter().any(|s| q.contains(s)) && work.iter().any(|s| q.contains(s)))
        || (q.contains("先") && q.contains("再") && (q.contains("最后") || q.contains("然后")))
}

#[derive(Default)]
pub(super) struct State {
    cooldown: [Option<Instant>; 2],
    generation: u64,
    last: Option<(&'static str, &'static str, String)>,
    switches: u64,
}
impl State {
    fn cooling(&self, slot: Slot) -> bool {
        self.cooldown[slot as usize].is_some_and(|until| until > Instant::now())
    }
    pub(super) fn health(&self) -> V {
        let last = self.last.as_ref();
        json!({"last_slot":last.map(|v|v.0),"route_reason":last.map(|v|v.1),"last_model":last.map(|v|&v.2),
            "switches":self.switches,"daily_low":self.cooling(Slot::Daily),"complex_low":self.cooling(Slot::Complex)})
    }
}
pub struct Route<'a> {
    cfg: &'a V,
    slot: Slot,
    backup: Option<Slot>,
    why: &'static str,
    complex: bool,
    generation: u64,
    pub(super) summary_only: bool,
}
impl ModelClient {
    pub fn reset_routes(&self) {
        let mut s = self.routing.lock().unwrap();
        s.generation = s.generation.wrapping_add(1);
        s.cooldown = [None; 2];
        s.last = None;
    }
    pub fn route<'a>(&self, cfg: &'a V, question: &str) -> Route<'a> {
        let difficult = complex(question);
        let mut slot = if difficult {
            Slot::Complex
        } else {
            Slot::Daily
        };
        let mut why = if difficult {
            "复杂问题"
        } else {
            "日常对话"
        };
        if !slot.ready(cfg) {
            slot = slot.other();
            why = "只配置了一家";
        }
        let state = self.routing.lock().unwrap();
        let mut backup =
            (cfg["model_fallback"] == true && slot.other().ready(cfg)).then_some(slot.other());
        if let Some(second) = backup {
            if state.cooling(slot) && !state.cooling(second) {
                slot = second;
                why = "避开余额不足";
                backup = None;
            } else if state.cooling(second) {
                backup = None;
            }
        }
        Route {
            cfg,
            slot,
            backup,
            why,
            complex: difficult,
            generation: state.generation,
            summary_only: false,
        }
    }
}

impl Route<'_> {
    fn model(&self) -> &str {
        field(
            self.cfg,
            if self.slot == Slot::Daily {
                "daily_model"
            } else {
                "model"
            },
        )
        .trim()
    }
    pub(super) fn build(
        &self,
        client: &ModelClient,
        msg: &[V],
        tools: &[V],
    ) -> R<(ureq::Request, V)> {
        let req = post(self.cfg, self.slot.prefix())?;
        let mut body = json!({"model":self.model(),"messages":msg,"stream":true});
        let model = self.model();
        if matches!(model, "qwen3.7-flash" | "qwen-flash") || model.starts_with("qwen3.7-flash-") {
            body["enable_thinking"] = json!(false);
        } else if model.starts_with("doubao-seed-2-0-mini-") {
            body["thinking"] = json!({"type":"disabled"});
        } else if self.slot == Slot::Complex
            && model == "gpt-6.3-astra"
            && self.cfg["astra_high"] == true
            && self.complex
            && !self.summary_only
        {
            body["reasoning_effort"] = json!("high");
        }
        if self.summary_only {
            // Only carry visible history and tool receipts across providers.
            for m in body["messages"].as_array_mut().unwrap() {
                if let Some(o) = m.as_object_mut() {
                    o.remove("reasoning_content");
                }
            }
            if let Some(p) = msg.first().filter(|m| m["role"] == "system") {
                body["messages"][0]["content"] = json!(format!(
                    "{} 仅总结已有回执，不要再次申请工具，未完成的步骤如实说明。",
                    field(p, "content")
                ));
            }
        } else if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        let mut state = client.routing.lock().unwrap();
        if self.generation != state.generation {
            return Err("模型配置已更新，请重新提问".into());
        }
        state.last = Some((
            self.slot.label(),
            self.why,
            self.model().chars().take(64).collect(),
        ));
        Ok((req, body))
    }
    pub(super) fn switch(&mut self, client: &ModelClient, after_tools: bool) -> R<()> {
        let mut state = client.routing.lock().unwrap();
        if self.generation != state.generation {
            return Err("模型配置已更新，请重新提问".into());
        }
        state.cooldown[self.slot as usize] = Some(Instant::now() + Duration::from_secs(300));
        let Some(next) = self.backup.take() else {
            if state.cooling(self.slot.other()) && self.slot.other().ready(self.cfg) {
                return Err("两路模型的余额或额度均不足，请检查账户".into());
            }
            return Err(format!(
                "{}模型余额或额度不足，请检查账户或配置备用模型",
                self.slot.label()
            )
            .into());
        };
        self.slot = next;
        self.why = "余额不足切换";
        self.summary_only = after_tools;
        state.switches += 1;
        Ok(())
    }
    pub(super) fn success(&self, client: &ModelClient) {
        let mut s = client.routing.lock().unwrap();
        if self.generation == s.generation {
            s.cooldown[self.slot as usize] = None
        }
    }
}

// Use structured billing codes. AllocationQuota also covers rate limits.
pub(super) fn billing(v: &V) -> bool {
    let e = v.get("error").unwrap_or(v);
    if field(e, "code") == "Throttling.AllocationQuota" {
        return field(e, "message").trim().trim_end_matches('.') == "Free allocated quota exceeded";
    }
    if field(e, "code") == "Throttling.RateQuota" {
        return false;
    }
    ["code", "type"].iter().any(|k| {
        matches!(
            field(e, k),
            "Arrearage"
                | "arrearage"
                | "insufficient_quota"
                | "insufficient_balance"
                | "InsufficientBalance"
                | "PaymentRequired"
        )
    })
}
pub(super) fn checked(response: Result<ureq::Response, ureq::Error>) -> R<ureq::Response> {
    match response {
        Err(ureq::Error::Status(402, _)) => Err(Balance.into()),
        Err(ureq::Error::Status(status @ (400 | 403 | 429), r)) => {
            let mut data = Vec::new();
            if r.into_reader().take(16384).read_to_end(&mut data).is_ok()
                && serde_json::from_slice::<V>(&data).is_ok_and(|v| billing(&v))
            {
                return Err(Balance.into());
            }
            if status == 429 {
                return Err("服务商限流或配额不足，请稍后重试".into());
            }
            Err(format!("服务返回 HTTP {status}，请检查密钥、模型和配额").into())
        }
        other => check(other),
    }
}
#[derive(Debug)]
pub(super) struct Balance;
impl std::fmt::Display for Balance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("余额不足")
    }
}
impl std::error::Error for Balance {}

#[test]
fn distinguish_allocation_limit_and_free_quota_exhaustion() {
    let mut error = json!({"error":{"code":"Throttling.AllocationQuota","type":"insufficient_quota","message":"Allocated quota exceeded, please increase your quota limit."}});
    assert!(!billing(&error));
    error["error"]["message"] = json!("Free allocated quota exceeded.");
    assert!(billing(&error));
}

#[test]
fn astra_effort_and_private_fields_are_scoped() -> R<()> {
    let db = db::Store::open(":memory:".as_ref())?;
    db.patch(&json!({"model":"gpt-6.3-astra","chat_key":"fixture","daily_key":"daily"}))?;
    let cfg = db.setting()?;
    let client = ModelClient::default();
    let mut route = client.route(&cfg, "设计散热方案");
    let messages = [
        json!({"role":"assistant","reasoning_content":"fixture","tool_calls":[]}),
        json!({"role":"tool","content":"done"}),
    ];
    let (_, ds) = route.build(&client, &messages, &[json!({})])?;
    assert_eq!(ds["model"], "gpt-6.3-astra");
    assert_eq!(ds["reasoning_effort"], "high");
    assert_eq!(ds["messages"][0]["reasoning_content"], "fixture");
    route.switch(&client, true)?;
    let (_, q) = route.build(&client, &messages, &[json!({})])?;
    assert_eq!(q["enable_thinking"], false);
    assert!(q.get("tools").is_none());
    assert!(q["messages"][0].get("reasoning_content").is_none());
    assert_eq!(db.setting()?["model"], "gpt-6.3-astra");
    client.reset_routes();
    assert!(route.build(&client, &messages, &[]).is_err());
    Ok(())
}

#[test]
fn explicit_question_overrides_and_cooldown_expires() -> R<()> {
    let db = db::Store::open(":memory:".as_ref())?;
    db.patch(&json!({"chat_key":"c","daily_key":"q"}))?;
    let cfg = db.setting()?;
    let c = ModelClient::default();
    assert!(!complex("用日常模型推导欧姆定律"));
    assert!(complex("用 Astra 讲故事"));
    let mut r = c.route(&cfg, "早上好");
    r.switch(&c, false)?;
    assert!(c.route(&cfg, "你好").slot == Slot::Complex);
    c.routing.lock().unwrap().cooldown[0] = Some(Instant::now());
    assert!(c.route(&cfg, "早上好").slot == Slot::Daily);
    assert!(r.switch(&c, false).is_err());
    Ok(())
}
