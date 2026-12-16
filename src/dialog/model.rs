//! One bounded stream at a time. No local execution and no reinterpretation
//! of content as a tool call, even during repair.
use super::*;
use std::collections::HashSet;

pub(super) enum Step {
    Text { body: String, sent: usize },
    Calls(Vec<Call>),
}
pub(super) struct Call {
    pub id: String,
    name: String,
    args: V,
}
impl Call {
    pub fn resolve(&self, previous: Option<&V>) -> R<(&str, V)> {
        if self.name == "save_last_reply" {
            return Ok((
                "save_file",
                json!({"name":field(&self.args,"name"),"content":previous.ok_or("没有可保存的上一条回复")?}),
            ));
        }
        Ok((&self.name, self.args.clone()))
    }
}
fn parse(calls: &[V], allowed: &[&str]) -> R<Vec<Call>> {
    let mut ids = HashSet::new();
    calls
        .iter()
        .map(|tool| {
            let name = field(&tool["function"], "name");
            if !allowed.contains(&name) {
                return Err("模型请求了当前未授权的功能".into());
            }
            let args: V = serde_json::from_str(field(&tool["function"], "arguments"))?;
            let id = field(tool, "id");
            if !args.is_object() || id.is_empty() || !ids.insert(id) {
                return Err("工具调用格式无效".into());
            }
            // No sibling action can rely on the outcome of a pending approval.
            if name == "host_command" && (calls.len() != 1 || !args["command"].is_string()) {
                return Err("主机命令必须单独提交".into());
            }
            Ok(Call {
                id: id.into(),
                name: name.into(),
                args,
            })
        })
        .collect()
}

pub(super) struct Conversation<'a> {
    cfg: &'a V,
    prompt: String,
    msgs: Vec<V>,
    repaired: bool,
}
impl<'a> Conversation<'a> {
    pub fn new(cfg: &'a V, prompt: String, history: Vec<V>) -> Self {
        let mut msgs = vec![json!({"role":"system"})];
        msgs.extend(history);
        Self {
            cfg,
            prompt,
            msgs,
            repaired: false,
        }
    }
    pub fn receipt(&mut self, id: String, result: String) {
        self.msgs
            .push(json!({"role":"tool","tool_call_id":id,"content":result}))
    }
    pub fn next(
        &mut self,
        t: &Turn,
        actions: &executor::Actions,
        mut tools: Vec<V>,
        first: bool,
    ) -> R<Step> {
        let mut prompt = self.prompt.clone();
        if actions.sources.attempted() {
            prompt.push(' ');
            prompt.push_str(actions.sources.guidance());
        }
        let command = &actions.command;
        prompt.push_str(command.guidance(!tools.is_empty()));
        if actions.skipped.is_some() {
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
            let speak = allowed.iter().all(|n| *n == "goodbye") && actions.device.is_empty();
            // Wait for the complete summary after a command. Its last chunk may
            // contain a new action. Never speak a partial, unverified result.
            let draft = actions.write_error.is_none()
                && command.last().is_none()
                && actions.skipped.is_none()
                && !actions.read_only()
                && repair == Repair::None;
            let response = providers::chat(self.cfg, &self.msgs, &tools, |part| {
                delivery.push(t, part, speak, draft, first)
            });
            t.check()?;
            if let Some(reason) = actions.skipped {
                return Ok(partial_answer(response.ok(), reason));
            }
            let r = match response {
                Ok(reply) => reply,
                Err(_) if actions.read_only() => {
                    return fallback(
                        t,
                        "文件或任务记录查询已结束，但模型没有返回完整的分析结果。".into(),
                    );
                }
                Err(err) => {
                    return match command.summary() {
                        Some(body) => Ok(Step::Text {
                            body: body + "模型未能返回完整说明。",
                            sent: 0,
                        }),
                        None => Err(err),
                    }
                }
            };
            if !r.tools.is_empty() {
                t.clear_draft();
                if t.voice && first && repair == Repair::None && output::pure_chat(&r.text) {
                    return Err("本轮已进入纯对话，未执行后续工具".into());
                }
                if let Ok(calls) = parse(&r.tools, &allowed) {
                    self.msgs
                        .push(json!({"role":"assistant","content":"","tool_calls":r.tools}));
                    return Ok(Step::Calls(calls));
                }
            }
            if actions.read_only()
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
            let issue = repair.classify(&r, command.last().is_some());
            if issue == Repair::None {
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

#[test]
fn host_approval_cannot_be_batched_or_preplanned() {
    let proposed = |id| json!({"id":id,"function":{"name":"host_command","arguments":r#"{"command":"true"}"#}});
    let allowed = ["host_command", "system_info"];
    assert!(parse(&[proposed("a"), proposed("b")], &allowed).is_err());
    let query = json!({"id":"t","function":{"name":"system_info","arguments":"{}"}});
    assert!(parse(&[query, proposed("a")], &allowed).is_err());
    assert!(parse(&[proposed("a")], &[]).is_err());
}

#[test]
fn reject_incomplete_or_ambiguous_calls_before_dispatch() {
    let a = json!({"id":"a","function":{"name":"volume","arguments":"{\"value\":1}"}});
    let b = json!({"id":"b","function":{"name":"brightness","arguments":"{\"value\":10}"}});
    let allowed = ["volume", "brightness"];
    assert!(parse(&[a.clone(), a.clone()], &allowed).is_err());
    assert!(parse(&[a.clone(), b.clone()], &["volume"]).is_err());
    let batch = parse(&[a, b], &allowed).unwrap();
    assert_eq!(batch[0].args["value"], 1);
    assert_eq!(batch[1].args["value"], 10);
    use system::Action;
    let decoded = batch
        .iter()
        .map(|c| tools::device_action(&c.name, &c.args))
        .collect::<R<Vec<_>>>()
        .unwrap();
    assert_eq!(
        decoded,
        [
            Action::Volume { value: 1 },
            Action::Brightness { value: 10 }
        ]
    );
    for (value, op) in [(-1, Action::Mute), (-2, Action::Unmute)] {
        assert_eq!(
            tools::device_action("volume", &json!({"value":value})).unwrap(),
            op
        );
    }
}
