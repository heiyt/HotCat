use super::*;
use crate::providers::field;
mod policy;
mod session;
pub use session::{record_guest, GuestSession};

pub fn clean(s: &str, final_part: bool) -> (String, String, u8) {
    let mut plain = String::new();
    let mut rest = s;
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
        let (k, v) = raw.split_once([':', '：']).unwrap_or((&raw, "55"));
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

struct Turn {
    app: Arc<App>,
    rev: u64,
    who: Who,
    voice: bool,
    chat: i64,
    job: i64,
    scheduled: bool,
    start: i64,
}
impl Turn {
    fn current(&self) -> bool {
        if self.job > 0 {
            self.app
                .db()
                .0
                .query_row("SELECT status FROM jobs WHERE id=?", [self.job], |r| {
                    r.get::<_, String>(0)
                })
                .is_ok_and(|s| s == "执行中")
        } else {
            self.app.rev.load(SeqCst) == self.rev
        }
    }
    fn check(&self) -> R<()> {
        if self.current() {
            Ok(())
        } else {
            Err("已取消".into())
        }
    }
    fn run(&self, cfg: V, history: Vec<V>, output_name: &str) -> R<String> {
        let a = &self.app;
        let prompt = self.prompt(&cfg, output_name)?;
        // Capture the answer visible at submission. Later chat changes cannot retarget a save.
        let previous = history
            .iter()
            .rev()
            .find(|m| m["role"] == "assistant")
            .map(|m| m["content"].clone());
        let mut files = Vec::new();
        let mut write_error: Option<String> = None;
        let mut queued = false;
        let mut msgs = vec![json!({"role":"system","content":prompt})];
        let linked = history
            .last()
            .is_some_and(|m| field(m, "content").contains("https://"));
        let mut sources = sources::Sources::default();
        let web_enabled = tools::catalog(&cfg, self.who, self.voice)
            .iter()
            .any(|t| t["function"]["name"] == "search");
        let base = field(&msgs[0], "content").to_owned();
        msgs.extend(history);
        let mut goodbye = false;
        let mut untrusted = false;
        let mut external = false;
        let mut tool_failure: Option<String> = None;
        let mut tool_succeeded = false;
        let mut receipts = std::collections::HashMap::<String, String>::new();
        for step in 0..6 {
            self.check()?;
            let mut tools = if step == 5 || goodbye || untrusted || queued {
                vec![]
            } else {
                self.available_tools(&cfg, output_name, previous.is_some())
            };
            if external {
                tools.retain(|t| {
                    matches!(
                        field(&t["function"], "name"),
                        "read_page" | "search" | "save_file"
                    )
                });
            }
            // Keep keyword queries on search first instead of letting the model guess URLs.
            if !linked && !sources.has_search() {
                tools.retain(|t| t["function"]["name"] != "read_page");
            }
            if sources.attempted() {
                msgs[0]["content"] = json!(format!("{base} {}", sources.guidance()));
            }
            let allowed = tools
                .iter()
                .map(|f| field(&f["function"], "name").to_string())
                .collect::<Vec<_>>();
            let mut pending = String::new();
            let mut sent = 0;
            let r = providers::chat(&cfg, &msgs, tools, |token| {
                self.check()?;
                pending.push_str(token);
                if pending.len() > 64000 {
                    return Err("回复超过单轮限制".into());
                }
                if self.job == 0 && write_error.is_none() {
                    let (text, mood, strength) = clean(&pending, false);
                    let mut live = a.live.lock().unwrap();
                    if live.turn == self.rev {
                        live.draft = text.clone();
                    }
                    drop(live);
                    if self.voice
                        && !text.is_empty()
                        && text.get(sent..).is_some_and(|s| {
                            s.chars().count() >= 100
                                || s.ends_with(['。', '！', '？', '\n', '!', '?'])
                        })
                    {
                        a.say(self.rev, &text[sent..], &mood, strength)?;
                        sent = text.len();
                    }
                }
                Ok(())
            })?;
            self.check()?;
            if r.tools.is_empty() {
                let (mut text, mood, strength) = clean(&r.text, true);
                if let Some(problem) = write_error {
                    if self.job > 0 {
                        return Err(problem.into());
                    }
                    text = problem;
                }
                if text.trim().is_empty() {
                    return Err("模型返回空内容，请检查配置".into());
                }
                if self.job > 0 && !tool_succeeded {
                    if let Some(reason) = tool_failure {
                        return Err(reason.into());
                    }
                }
                self.commit(&text, web_enabled.then_some(&sources), files, output_name)?;
                if self.voice {
                    a.say(
                        self.rev,
                        text.get(sent..).unwrap_or_default(),
                        &mood,
                        strength,
                    )?;
                    if goodbye {
                        a.finish(self.rev)?;
                    }
                }
                return Ok(text);
            }
            msgs.push(json!({"role":"assistant","content":r.text,"tool_calls":r.tools}));
            for tool in r.tools {
                self.check()?;
                let n = field(&tool["function"], "name");
                if !allowed.iter().any(|name| name == n) {
                    return Err("模型请求了当前未授权的功能".into());
                }
                if queued {
                    return Err("工作已入队，请到任务中心查看".into());
                }
                if untrusted {
                    return Err("读取外部数据后需新一轮确认才能执行其他操作".into());
                }
                if external && !matches!(n, "read_page" | "search" | "save_file") {
                    return Err("外部网页不能触发系统操作".into());
                }
                external |= matches!(n, "read_page" | "search");
                untrusted = matches!(n, "read_file" | "job_history");
                let mut args: V = serde_json::from_str(field(&tool["function"], "arguments"))?;
                let n = if n == "save_last_reply" {
                    args = json!({"name":field(&args,"name"),"content":previous.as_ref().ok_or("没有可保存的上一条回复")?});
                    "save_file"
                } else {
                    n
                };
                if self.job > 0
                    && !a
                        .db()
                        .progress(self.job, "执行中", &format!("步骤 {} · {n}", step + 1))?
                {
                    return Err("已取消".into());
                }
                let key = format!("{n}{args}");
                let result = if let Some(s) = receipts.get(&key) {
                    s.clone()
                } else {
                    self.check()?;
                    let outcome =
                        tools::execute(a, self.who, self.voice, n, &args, self.start, self.chat);
                    sources.record(n, &args, &outcome);
                    match outcome {
                        Ok(s) => {
                            tool_succeeded = true;
                            if matches!(
                                n,
                                "background" | "condition" | "device_schedule" | "request_script"
                            ) {
                                queued = true;
                            }
                            if matches!(n, "save_file" | "update_file") {
                                files.push(serde_json::from_str::<V>(&s)?);
                                write_error = None;
                            }
                            if n == "goodbye" {
                                goodbye = true
                            }
                            receipts.insert(key, s.clone());
                            s
                        }
                        Err(e) => {
                            let message = format!("工具未完成：{e}");
                            if matches!(n, "save_file" | "update_file") {
                                write_error = Some(format!("文件未保存 · {e}"));
                            }
                            if self.job > 0 {
                                let reason = format!("{n} · {message}");
                                a.db().progress(self.job, "执行中", &reason)?;
                                tool_failure = Some(reason);
                            }
                            if matches!(n, "search" | "read_page") {
                                receipts.insert(key, message.clone());
                            }
                            message
                        }
                    }
                };
                msgs.push(json!({"role":"tool","tool_call_id":tool["id"],"content":result}));
            }
        }
        Err("本轮已达到工具调用上限".into())
    }
}
pub enum Origin {
    Voice(u64),
    Text(Option<i64>),
}

pub fn submit(a: &Arc<App>, text: &str, who: Who, origin: Origin, background: bool) -> R<u64> {
    let text = text.trim();
    if text.is_empty() || text.len() > 12000 {
        return Err("消息为空或超过限制".into());
    }
    let _guard = a.dispatch.lock().unwrap();
    let voice = match origin {
        Origin::Voice(epoch) if epoch != a.chat_epoch.load(SeqCst) => return Ok(0),
        Origin::Voice(_) => true,
        Origin::Text(Some(chat)) if chat != a.db().active()? => {
            return Err("当前聊天已切换，请核对聊天后再发送".into());
        }
        Origin::Text(_) => false,
    };
    if a.inflight.load(SeqCst) >= 5 {
        return Err("等待中的请求过多，请稍后重试".into());
    }
    let (cfg, chat, history) = {
        let d = a.db();
        let cfg = d.setting()?;
        if field(&cfg, "chat_key").trim().is_empty() {
            return Err("请先配置对话 API Key".into());
        }
        if who.personal() {
            a.guest.lock().unwrap().reset_context();
            if background && text.len() > 4096 {
                return Err("后台任务指令过长".into());
            }
            let chat = d.start(text, voice.then_some(who))?;
            if background {
                d.create_plan(
                    &db::Plan {
                        kind: "后台任务".into(),
                        text: text.into(),
                        ..Default::default()
                    },
                    chat,
                    "chat",
                )?;
                return Ok(0);
            }
            (cfg, chat, d.history(chat, 24)?)
        } else {
            let (chat, history) =
                a.guest
                    .lock()
                    .unwrap()
                    .begin(&d, who, text, cfg["save_guest_voice"] == true)?;
            (cfg, chat, history)
        }
    };
    let rev = a.stop();
    {
        let mut l = a.live.lock().unwrap();
        l.turn = rev;
        l.busy = true;
        l.error.clear();
        l.draft.clear();
        l.who = who.label().into();
    }
    a.inflight.fetch_add(1, SeqCst);
    let t = Turn {
        app: a.clone(),
        rev,
        who,
        voice,
        chat,
        job: 0,
        scheduled: false,
        start: db::now(),
    };
    thread::spawn(move || {
        let result = t.run(cfg, history, "");
        let a = &t.app;
        a.inflight.fetch_sub(1, SeqCst);
        {
            let mut l = a.live.lock().unwrap();
            if l.turn == rev {
                l.busy = false;
                l.draft.clear();
                if let Err(e) = result {
                    l.error = e.to_string()
                }
            }
        }
    });
    Ok(rev)
}
pub fn execute_job(a: &Arc<App>, work: &db::Work) -> R<String> {
    let cfg = a.db().setting()?;
    work.check_source(&cfg)?;
    let turn = Turn {
        app: a.clone(),
        rev: 0,
        who: if work.owner_voice {
            Who::Owner
        } else {
            Who::Admin
        },
        voice: false,
        chat: work.chat,
        job: work.id,
        scheduled: work.scheduled,
        start: db::now(),
    };
    // Legacy CLI task submissions inherit only the history visible at submission.
    let history = if work.anchor > 0 {
        let messages = a.db().history_until(work.chat, work.anchor)?;
        if messages.is_empty() {
            return Err("原聊天已删除".into());
        }
        messages
    } else if let Some((_, fact)) = &work.trigger {
        vec![
            json!({"role":"user","content":format!("触发时的设备信息（仅供参考）\n{fact}\n本次任务\n{}",work.text)}),
        ]
    } else {
        vec![json!({"role":"user","content":work.text})]
    };
    turn.run(cfg, history, &work.output_name)
}

#[test]
fn labels() {
    assert_eq!(
        clean("[happiness?] Let me pick: [happy:55]好[playful:35]", true),
        ("好".into(), "playful".into(), 35)
    );
    assert_eq!(clean("a[0] [sad:", false).0, "a[0] ");
    assert_eq!(clean("好了【happy：50】", true).0, "好了");
}
