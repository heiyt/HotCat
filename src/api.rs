use super::*;
use std::io::Read;
mod files;

fn job_revision(value: &V) -> R<i64> {
    value
        .as_i64()
        .filter(|rev| *rev >= 0)
        .ok_or_else(|| "请刷新任务列表".into())
}

fn request(a: &Arc<App>, x: V) -> R<V> {
    let id = x["id"].as_i64().unwrap_or(0);
    let txt = field(&x, "text").trim();
    let op = field(&x, "op");
    // Accept integer keys from browsers that still have the previous page open.
    let id = match (op, x["id"].as_str()) {
        (
            "change_plan" | "pause_job" | "resume_job" | "job_events" | "edit_job" | "delete_job"
            | "cancel",
            Some(key),
        ) => a.db().resolve_job(key)?.unwrap_or(0),
        _ => id,
    };
    match op {
        "state" | "status" => {
            let d = a.db();
            // Clients without a revision always receive the original full response.
            static INSTANCE: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
            let instance = INSTANCE.get_or_init(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            });
            let rev = format!(
                "{instance}-{}-{}",
                d.0.total_changes(),
                a.guest.lock().unwrap().revision
            );
            let mut v = json!({"live":*a.live.lock().unwrap(),"revision":rev,"version":env!("CARGO_PKG_VERSION")});
            if op == "state" {
                v["hostRequest"] = terminal::host::summary(a);
                v["review"] = terminal::summary(a);
            }
            if x["since"] == rev {
                v["unchanged"] = json!(true);
                return Ok(v);
            }
            let active = d.active()?;
            v["settings"] = db::public(d.setting()?);
            v["active"] = json!(active);
            if op == "state" {
                v["seedVoices"] = json!(voice::realtime::VOICES);
                v["chats"] = V::Array(d.list(
                    "SELECT json_object('id',id,'title',title) FROM chats ORDER BY id DESC",
                )?);
                let messages = d.timeline(active, 200)?;
                v["messages"] = V::Array(a.guest.lock().unwrap().merge(messages));
                v["memories"] = V::Array(d.memories()?);
                v["jobs"] = V::Array(d.jobs()?);
                v["recentTools"] = V::Array(d.recent_tools(20)?);
            }
            return Ok(v);
        }
        "host_decide" => return terminal::host::decide(a, &x),
        "review_source" | "review_run" | "review_deny" => return terminal::web(a, &x),
        "file_catalog" | "file_preview" | "file_save_reply" => return files::request(a, op, &x),
        "versions" => {
            let _guard = a.file_lock.lock().unwrap();
            let p = a.files.join(".versions");
            return Ok(json!(if p.exists() {
                workspace::list(&p)?
            } else {
                vec![]
            }));
        }
        "restore" => {
            let _guard = a.file_lock.lock().unwrap();
            workspace::restore(&a.files, field(&x, "version"), field(&x, "name"))?;
        }
        "system" => return Ok(tools::info()),
        "chat" | "task" => {
            let active = x
                .get("active")
                .map(|v| v.as_i64().ok_or("聊天编号无效"))
                .transpose()?;
            let turn = dialog::submit(
                a,
                txt,
                Who::Admin,
                dialog::Origin::Text(active),
                op == "task",
            )?;
            return Ok(json!({"ok":true,"turn":turn}));
        }
        "chat_result" => {
            let d = a.db();
            let l = a.live.lock().unwrap();
            if x["turn"].as_u64() != Some(l.turn) {
                return Err("本轮已被中断或聊天已切换".into());
            }
            if l.busy {
                return Ok(json!({"done":false}));
            }
            let Some(id) = l.text_reply else {
                return Err(if l.error.is_empty() {
                    "本轮没有文字回复".into()
                } else {
                    l.error.clone().into()
                });
            };
            drop(l);
            let answer: String = d.0.query_row(
                "SELECT txt FROM msg WHERE id=? AND chat=? AND role='assistant'",
                rusqlite::params![id, d.active()?],
                |r| r.get(0),
            )?;
            return Ok(json!({"done":true,"text":dialog::history_text(&answer)}));
        }
        "stop" => {
            let _guard = a.dispatch.lock().unwrap();
            a.stop();
        }
        "select" | "delete_chat" => {
            let _g = a.dispatch.lock().unwrap();
            let d = a.db();
            let current = d.active()?;
            if op == "select" {
                if id == 0 || id != current {
                    d.select(id)?;
                    a.reset_chat();
                }
            } else {
                let tx = d.0.unchecked_transaction()?;
                if current == id {
                    d.select(0)?;
                }
                tx.execute("DELETE FROM chats WHERE id=?", [id])?;
                tx.commit()?;
                if current == id {
                    a.reset_chat();
                }
            }
        }
        "rename" => {
            if txt.is_empty() || txt.len() > 256 {
                return Err("请填写简短标题".into());
            }
            if a.db().0.execute(
                "UPDATE chats SET title=? WHERE id=?",
                rusqlite::params![txt, id],
            )? == 0
            {
                return Err("聊天已删除，请刷新列表".into());
            }
        }
        "remember" => {
            let d = a.db();
            if id == 0 {
                d.remember(txt)?
            } else {
                d.correct_memory(id, x["previous"].as_str(), txt)?;
            }
        }
        "forget" => {
            a.db().0.execute("DELETE FROM memories WHERE id=?", [id])?;
        }
        "create_plan" => {
            let p: db::Plan = serde_json::from_value(x.clone())?;
            let d = a.db();
            let chat = d.active()?;
            if x.get("active").is_some_and(|v| v.as_i64() != Some(chat)) {
                return Err("当前聊天已切换，请重新提交".into());
            }
            return Ok(json!({"ok":true,"id":d.job_key(d.create_plan(&p,chat,"web")?)?}));
        }
        "change_plan" => {
            let p: db::Plan = serde_json::from_value(x.clone())?;
            a.db().change_plan(id, job_revision(&x["rev"])?, &p)?;
        }
        "pause_job" | "resume_job" => {
            a.db()
                .switch_plan(id, Some(job_revision(&x["rev"])?), op == "resume_job")?
        }
        "job_events" => return Ok(V::Array(a.db().job_events(id)?)),
        "remind" => {
            let due = x["due"]
                .as_i64()
                .filter(|t| *t > db::now())
                .ok_or("请选择未来时间")?;
            let period = match x.get("period") {
                Some(value) => value.as_i64().ok_or("重复间隔无效")?,
                None => 0,
            };
            a.db().job("提醒", txt, due, period)?;
        }
        "edit_job" => {
            let schedule = match (x.get("due"), x.get("period")) {
                (None, None) => None,
                (Some(due), Some(period)) => Some((
                    due.as_i64().ok_or("提醒时间无效")?,
                    period.as_i64().ok_or("重复间隔无效")?,
                )),
                _ => return Err("请同时填写提醒时间和重复间隔".into()),
            };
            a.db()
                .edit_job(id, job_revision(&x["rev"])?, txt, schedule)?;
        }
        "delete_job" => a.db().delete_job(id, job_revision(&x["rev"])?)?,
        "cancel" => {
            // Older clients only sent the ID.
            let rev = x.get("rev").map(job_revision).transpose()?;
            a.db().cancel_job(id, rev)?;
        }
        "voice_enter" => {
            // Entering from another browser must not interrupt a call or a text reply.
            let _guard = a.dispatch.lock().unwrap();
            let d = a.db();
            let mut cfg = d.setting()?;
            if cfg["voice"] != true {
                cfg["voice"] = json!(true);
                d.save(&cfg)?;
                a.settings.fetch_add(1, SeqCst);
            }
        }
        "settings" => {
            let _guard = a.dispatch.lock().unwrap();
            a.db().patch(&x["value"])?;
            a.reset_chat();
            a.settings.fetch_add(1, SeqCst);
        }
        "call" | "hang" | "enroll" => {
            if op == "enroll" && a.db().setting()?["engine"] == "seeduplex" {
                return Err("纯豆包始终按访客处理，请切回经典模式后录入声纹".into());
            }
            if op == "enroll" && x["consent"] != true {
                return Err("需要同意本机录音".into());
            }
            if op == "call" && a.db().setting()?["voice"] != true {
                return Err("请先开启麦克风".into());
            }
            a.audio
                .try_send(match op {
                    "call" => voice::Control::Call,
                    "hang" => voice::Control::Hang,
                    _ => voice::Control::Enroll,
                })
                .map_err(|_| "音频服务暂不可用")?;
        }
        "clear_print" => {
            let _guard = a.dispatch.lock().unwrap();
            let d = a.db();
            let mut cfg = d.setting()?;
            cfg["identity"] = json!("open");
            cfg["print"] = json!([]);
            d.save(&cfg)?;
            a.reset_chat();
            a.settings.fetch_add(1, SeqCst);
        }
        _ => return Err("未知操作".into()),
    }
    Ok(json!({"ok":true}))
}
pub fn serve(a: Arc<App>, server: tiny_http::Server, token: &str, addr: &str) -> R<()> {
    use tiny_http::{Header, Method, Response};
    let auth = format!("Bearer {token}");
    let mut pairing = mobile::Pairing::default();
    let mobile_host = std::env::var("HOTCAT_HTTPS_HOST")
        .ok()
        .filter(|h| !h.is_empty());
    let origin = format!("https://{}", mobile_host.as_deref().unwrap_or_default());
    while !a.stop_service.load(SeqCst) {
        let Some(mut req) = server.recv_timeout(Duration::from_millis(250))? else {
            continue;
        };
        let header = |k: &str| {
            req.headers()
                .iter()
                .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(k))
                .map(|h| h.value.as_str())
                .unwrap_or("")
        };
        let host = header("Host");
        let phone = Some(host) == mobile_host.as_deref() && header("X-Forwarded-Proto") == "https";
        let mut cookie = None;
        let (code, body, mime) =
            if !phone && host != addr && host != addr.replace("127.0.0.1", "localhost") {
                (403, "Host denied".to_string(), "text/plain")
            } else if req.url() == "/" && req.method() == &Method::Get {
                (
                    200,
                    include_str!("../web/index.html")
                        .replace("/*STYLE*/", include_str!("../web/style.css"))
                        .replace(
                            "/*JS*/",
                            concat!(
                                include_str!("../web/settings.js"),
                                "\n",
                                include_str!("../web/files.js"),
                                "\n",
                                include_str!("../web/tasks.js"),
                                "\n",
                                include_str!("../web/app.js")
                            ),
                        ),
                    "text/html; charset=utf-8",
                )
            } else if req.url() == "/api"
                && req.method() == &Method::Post
                && (if phone {
                    header("Origin") == origin
                        && header("Content-Type").split(';').next() == Some("application/json")
                } else {
                    header("Authorization") == auth
                })
                && req.body_length().is_some_and(|n| n <= 65536)
            {
                let cookies = header("Cookie").to_string();
                let local_cli =
                    !phone && header("Origin").is_empty() && header("Sec-Fetch-Site").is_empty();
                let mut status = 200;
                let data: R<V> = serde_json::from_reader(req.as_reader().take(65537))
                    .map_err(Into::into)
                    .and_then(|v: V| {
                        if phone {
                            let result =
                                mobile::authorize(&a.db(), &mut pairing, &cookies, &v, db::now());
                            match result {
                                Ok(Some(value)) => {
                                    cookie = Some(value);
                                    return Ok(json!({"ok":true}));
                                }
                                Ok(None) => {}
                                Err(_) => {
                                    status = 403;
                                    return Err("请使用有效配对码".into());
                                }
                            }
                        } else {
                            match field(&v, "op") {
                                "pair-code" if mobile_host.is_some() => {
                                    return pairing.issue(db::now())
                                }
                                "revoke-phones" => {
                                    pairing = mobile::Pairing::default();
                                    a.db().0.execute("DELETE FROM mobile", [])?;
                                    return Ok(json!({"ok":true}));
                                }
                                _ => {}
                            }
                        }
                        if matches!(
                            field(&v, "op"),
                            "script_preview"
                                | "script_claim"
                                | "script_reject"
                                | "script_done"
                                | "script_run_cli"
                                | "script_result"
                        ) {
                            if !local_cli {
                                status = 403;
                                return Err("请通过本机终端或 SSH 确认脚本".into());
                            }
                            if v["op"] == "script_run_cli" {
                                return terminal::web(&a, &v);
                            }
                            return terminal::local(&a, &v);
                        }
                        request(&a, v)
                    });
                (
                    status,
                    data.unwrap_or_else(|e| json!({"error":e.to_string()}))
                        .to_string(),
                    "application/json",
                )
            } else {
                (403, "denied".to_string(), "text/plain")
            };
        let mut r = Response::from_string(body).with_status_code(code);
        for (k,v) in [("Content-Type",mime),("Cache-Control","no-store"),("X-Frame-Options","DENY"),("Content-Security-Policy","default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")]{
r.add_header(Header::from_bytes(k,v).unwrap());}
        if let Some(value) = cookie {
            r.add_header(Header::from_bytes("Set-Cookie", value).unwrap());
        }
        let _ = req.respond(r);
    }
    Ok(())
}
mod cli;
pub use cli::cli;

#[cfg(test)]
mod sync_tests;
