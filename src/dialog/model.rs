//! One bounded stream at a time. No local execution and no reinterpretation
//! of content as a tool call, even during repair.
use super::*;
use crate::agent::{prepare, Call};

pub(super) enum Step {
    Text { body: String, sent: usize },
    Calls(Vec<Call>),
}
pub(super) struct Conversation<'a> {
    cfg: &'a V,
    route: providers::Route<'a>,
    prompt: String,
    msgs: Vec<V>,
    repaired: bool,
}
impl<'a> Conversation<'a> {
    pub fn new(cfg: &'a V, prompt: String, history: Vec<V>, route: providers::Route<'a>) -> Self {
        let mut msgs = vec![json!({"role":"system"})];
        msgs.extend(history);
        Self {
            cfg,
            route,
            prompt,
            msgs,
            repaired: false,
        }
    }
    pub fn receipt(&mut self, result: executor::ToolResponse) {
        self.msgs
            .push(json!({"role":"tool","tool_call_id":result.id,"content":result.content}))
    }
    pub fn next(
        &mut self,
        t: &Turn,
        actions: &executor::Actions,
        mut tools: Vec<V>,
        first: bool,
    ) -> R<Step> {
        let confirmed = actions.ledger.confirmed();
        let mut prompt = self.prompt.clone();
        prompt.push_str(&actions.planner.sequence_message());
        if actions.sources.attempted() {
            prompt.push(' ');
            prompt.push_str(actions.sources.guidance());
        }
        let command = actions.planner.command();
        prompt.push_str(command.guidance(!tools.is_empty()));
        if actions.planner.skipped().is_some() {
            prompt.push_str(" 部分步骤已跳过。只根据成功回执总结有用信息，以 [chat] 开头。不要声称已完成跳过的操作或正在等待授权。系统会另行说明跳过原因。");
        }
        let mut repair = Repair::None;
        loop {
            let allowed = tools
                .iter()
                .map(|f| field(&f["function"], "name"))
                .collect::<Vec<_>>();
            t.check()?;
            self.msgs[0]["content"] = json!(prompt);
            // The provider may stream an affirmative preamble before tool_calls.
            let mut delivery = output::Delivery::default();
            let speak = allowed.iter().all(|n| *n == "goodbye") && !actions.ledger.changes();
            // Wait for the complete summary after a command. Its last chunk may
            // contain a new action. Never speak a partial, unverified result.
            let draft = actions.planner.incomplete().is_none()
                && !actions.ledger.changes()
                && command.last().is_none()
                && actions.planner.skipped().is_none()
                && !actions.planner.read_only()
                && repair == Repair::None;
            let left = actions.planner.remaining();
            let response = if left.is_zero() {
                Err("本轮处理超时，请核对执行记录".into())
            } else {
                t.app.model.stream(
                    &mut self.route,
                    &self.msgs,
                    &tools,
                    |part| delivery.push(t, part, speak, draft, first),
                    left.min(Duration::from_secs(45)),
                    || t.current() && !t.app.stop_service.load(SeqCst),
                )
            };
            t.check()?;
            if let Some(reason) = actions.planner.skipped() {
                return Ok(partial_answer(response.ok(), reason));
            }
            let r = match response {
                Ok(reply) => reply,
                Err(_) if actions.planner.read_only() => {
                    return fallback(t, "只读查询已结束，但模型没有返回完整的分析结果。".into());
                }
                Err(err) => {
                    return match command.summary() {
                        Some(body) => Ok(Step::Text {
                            body: body + "模型未能返回完整说明。",
                            sent: 0,
                        }),
                        None if t.job == 0
                            && (!confirmed.is_empty() || !actions.notices.is_empty()) =>
                        {
                            let summary = if confirmed.is_empty() {
                                "已生成的附件已保留".into()
                            } else {
                                confirmed.clone()
                            };
                            Ok(Step::Text {
                                body: format!("{summary}。后续模型回复中断，请核对执行记录。"),
                                sent: 0,
                            })
                        }
                        None => Err(err),
                    }
                }
            };
            if !r.tools.is_empty() {
                t.clear_draft();
                if actions.planner.progress().is_some() && r.tools.len() != 1 {
                    return fallback(t, "计划每次只能执行一步，本轮已停止。".into());
                }
                if t.voice && first && repair == Repair::None && output::pure_chat(&r.text) {
                    return Err("本轮已进入纯对话，未执行后续工具".into());
                }
                if let Ok(calls) = prepare(&r.tools, &allowed, &tools) {
                    let message = json!({"role":"assistant","content":"","tool_calls":r.tools});
                    self.msgs.push(message);
                    return Ok(Step::Calls(calls));
                }
            }
            if actions.planner.read_only()
                && (!r.tools.is_empty()
                    || output::malformed(&r.text)
                    || output::invalid_notice(&r.text)
                    || clean(&r.text, true).0.trim().is_empty())
            {
                return fallback(
                    t,
                    "本轮查询已结束，模型未能给出有效分析。没有发起新的操作，请单独说明下一步。"
                        .into(),
                );
            }
            let mut issue = repair.classify(&r, command.last().is_some());
            if issue == Repair::None
                && t.job == 0
                && !actions
                    .ledger
                    .has(tools::registry::Effect::Memory, db::ToolState::Complete)
                && output::memory_claim(&clean(&r.text, true).0)
            {
                if first && allowed.contains(&"remember") && !self.repaired && delivery.sent == 0 {
                    issue = Repair::Memory;
                } else {
                    t.clear_draft();
                    let reason = if !t.who.personal() {
                        "访客对话不会写入主人记忆。"
                    } else if self.cfg["tools"] != true {
                        "工具调用已关闭，这次没有写入长期记忆。可以在记忆页手动添加。"
                    } else {
                        "这次没有收到长期记忆写入成功的回执，请在记忆页核对。"
                    };
                    let mut body = confirmed.clone();
                    if !body.is_empty() {
                        body.push('。');
                    }
                    body.push_str(reason);
                    return fallback(t, body);
                }
            }
            if issue == Repair::None
                && clean(&r.text, true).0.trim().is_empty()
                && t.job == 0
                && (!confirmed.is_empty() || !actions.notices.is_empty())
            {
                return fallback(
                    t,
                    format!(
                        "{}。后续回复为空，请核对本轮回执和附件。",
                        if confirmed.is_empty() {
                            "已生成的附件已保留".into()
                        } else {
                            confirmed.clone()
                        }
                    ),
                );
            }
            if issue == Repair::None {
                // Verify provider prose here. Local interruption and recovery messages
                // are already derived from receipts and must survive unchanged.
                let text = clean(&r.text, true).0;
                if let Some(effect) = output::action_claim(&text) {
                    if t.job == 0 || !actions.ledger.has(effect, db::ToolState::Complete) {
                        t.clear_draft();
                        return fallback(t, actions.ledger.verify_claim(effect, &text));
                    }
                }
                if actions
                    .ledger
                    .has(tools::registry::Effect::Script, db::ToolState::Pending)
                    && !text.contains("确认")
                {
                    return fallback(
                        t,
                        actions
                            .ledger
                            .verify_claim(tools::registry::Effect::Script, &text),
                    );
                }
                return Ok(Step::Text {
                    body: r.text,
                    sent: delivery.sent,
                });
            }
            t.clear_draft();
            let can_repair = !self.repaired && delivery.sent == 0;
            match issue {
                Repair::Attachment if !actions.notices.is_empty() => {
                    return Ok(Step::Text {
                        body: "生成的文件已附在这条回复里。".into(),
                        sent: 0,
                    });
                }
                Repair::Attachment
                    if !can_repair || !first || !allowed.contains(&"request_script") =>
                {
                    return fallback(t, "本轮没有生成新附件，请再试一次。".into());
                }
                Repair::Format
                    if !can_repair || (allowed.is_empty() && command.last().is_none()) =>
                {
                    return fallback(t, command.summary().unwrap_or_else(output::invalid));
                }
                _ => {}
            }
            self.repaired = true;
            repair = issue;
            repair.prepare(&mut prompt, &mut tools);
        }
    }
}

// A skipped tool is a receipt, not a request to open a confirmation dialog.
// Only keep an explicit conversational summary. Always include the local result.
fn partial_answer(reply: Option<providers::Reply>, reason: &str) -> Step {
    let summary = reply.filter(|r| {
        r.tools.is_empty()
            && output::pure_chat(&r.text)
            && output::action_claim(&clean(&r.text, true).0).is_none()
            && !output::malformed(&r.text)
            && !output::invalid_notice(&r.text)
    });
    let body = match summary {
        Some(r) => format!("{}\n\n{reason}", r.text.trim()),
        None => reason.to_owned(),
    };
    Step::Text { body, sent: 0 }
}

fn fallback(t: &Turn, body: String) -> R<Step> {
    if t.job > 0 {
        return Err(body.into());
    }
    Ok(Step::Text { body, sent: 0 })
}

#[derive(PartialEq)]
enum Repair {
    None,
    Format,
    Attachment,
    Memory,
}

impl Repair {
    // Called only after valid, authorized native tool_calls have been handled.
    fn classify(&self, reply: &providers::Reply, after_command: bool) -> Self {
        let text = &reply.text;
        let echo = text.contains("已生成附件") && attachment_notice(&clean(text, true).0);
        if !after_command && (echo || *self == Self::Attachment) {
            // A repeated caption is not evidence of a committed file.
            Self::Attachment
        } else if !reply.tools.is_empty()
            || echo
            || output::malformed(text)
            || output::invalid_notice(text)
            || (after_command && clean(text, true).0.trim().is_empty())
        {
            Self::Format
        } else {
            Self::None
        }
    }

    fn prepare(&self, prompt: &mut String, tools: &mut Vec<V>) {
        match self {
            Self::Memory => {
                tools.retain(|f|matches!(field(&f["function"],"name"),"remember"|"correct_memory"));
                prompt.push_str(" 本轮没有记忆写入回执。只按当前用户原话重新判断是否需要记忆，遵守自动记忆开关和隐私限制。需要时使用原生记忆工具，否则正常回答，不要声称已保存。");
            }
            Self::Attachment => {
                tools.retain(|f| matches!(field(&f["function"], "name"), "save_file" | "request_script"));
                prompt.push_str(" 本轮没有生成附件。上条是无效回执。请只按用户本次要求工作。需要新图时新建独立脚本并实际运行，禁止复述旧回执。");
            }
            Self::Format if tools.is_empty() =>
                prompt.push_str(" 上次总结格式错误。只用一句普通文本说明已收到的命令结果，不提出新操作。"),
            Self::Format =>
                prompt.push_str(" 上次操作格式无效。需要操作时仅用接口原生 tool_calls，主机命令单独申请。不复述标记，不重复已回执的操作。不能继续时用普通文本说明原因。"),
            Self::None => {}
        }
    }
}
