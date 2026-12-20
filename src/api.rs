use super::*;
use std::io::Read;
mod files;
mod settings;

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
            | "recover_document" | "cancel",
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
            let mut v = {
                let live = a.live.lock().unwrap();
                let mut v = json!({"live":*live,"version":env!("CARGO_PKG_VERSION")});
                v["live"]["uptime_s"] = json!(a.started.elapsed().as_secs());
                v["live"]["model_health"] = a.model.health();
                v["live"]["tone"] = json!(live.tone.get(std::time::Instant::now()));
                v
            };
            v["live"]["clock"] = clock::snapshot(&d);
            let rev = a.sessions.snapshot(
                &mut v,
                format!("{instance}-{}", d.0.total_changes()),
                op == "state",
                &x["since"],
            );
            // Approvals can appear or expire without changing the DB revision.
            // Voice polling only needs the banner, never a command or a PIN.
            let host = terminal::host::summary(a);
            let review = terminal::summary(a);
            v["pendingApproval"] = if !host.is_null() {
                json!("host")
            } else if review["running"] == false {
                json!("script")
            } else {
                V::Null
            };
            if op == "state" {
                v["hostRequest"] = host;
                v["review"] = review;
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
                v["messages"] = V::Array(a.sessions.timeline(messages));
                v["memories"] = V::Array(d.memories()?);
                v["jobs"] = V::Array(d.jobs()?);
                v["goals"] = V::Array(d.goals()?);
                v["inbox"] = V::Array(d.inbox()?);
                v["recentTools"] = V::Array(d.recent_tools(20)?);
            }
            return Ok(v);
        }
        "host_decide" => return terminal::host::decide(a, &x),
        "review_source" | "review_run" | "review_deny" => return terminal::web(a, &x),
        "file_catalog" | "file_preview" | "file_save_reply" | "versions" | "restore" => {
            return files::request(a, op, &x);
        }
        "system" => {
            let mut info = tools::info();
            info["capabilities"] = a.capabilities.snapshot();
            return Ok(info);
        }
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
            let _guard = a.dispatch.lock().unwrap();
            let d = a.db();
            let turn = x["turn"].as_u64().ok_or("缺少消息编号")?;
            let Some(id) = a.sessions.result(turn)? else {
                return Ok(json!({"done":false}));
            };
            let answer: String = d.0.query_row(
                "SELECT txt FROM msg WHERE id=? AND chat=? AND role='assistant'",
                rusqlite::params![id, d.active()?],
                |r| r.get(0),
            )?;
            return Ok(json!({"done":true,"text":dialog::history_text(&answer)}));
        }
        "edit_queued" | "cancel_queued" => {
            let _guard = a.dispatch.lock().unwrap();
            let turn = x["turn"].as_u64().ok_or("缺少排队编号")?;
            let old = x["previous"].as_str().ok_or("请核对排队内容")?;
            a.sessions
                .edit(turn, old, (op == "edit_queued").then_some(txt))?;
        }
        "stop" => {
            let _guard = a.dispatch.lock().unwrap();
            a.stop();
        }
        "select" | "delete_chat" => {
            let _g = a.dispatch.lock().unwrap();
            let d = a.db();
            if crate::session::select(&d, id, op == "delete_chat")? {
                a.reset_chat();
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
        "add_goal" => {
            a.db().add_goal(
                txt,
                field(&x, "next").trim(),
                x["delay"].as_i64().ok_or("请选择跟进时间")?,
                field(&x, "job"),
            )?;
        }
        "goal_action" => {
            a.db()
                .goal_action(id, job_revision(&x["rev"])?, field(&x, "action"))?;
        }
        "review_memories" => return Ok(V::Array(a.db().review_memories()?)),
        "recall_preview" => {
            if txt.is_empty() || txt.len() > 1200 {
                return Err("请输入简短问题".into());
            }
            return Ok(V::Array(a.db().recall_with_context(txt, "")?));
        }
        "older_memories" => {
            let time = x["time"].as_i64().ok_or("缺少记忆时间")?;
            return Ok(V::Array(a.db().older_memories(time, id)?));
        }
        "remember" => {
            let d = a.db();
            if id == 0 {
                d.save_memory(txt, "manual", &x)?
            } else if x.get("rev").is_some() {
                d.edit_memory(id, txt, &x)?;
            } else {
                let previous = x
                    .get("previous")
                    .map(|v| v.as_str().ok_or("原记忆无效"))
                    .transpose()?;
                d.correct_memory(id, previous, txt)?;
            }
        }
        "forget" => {
            let previous = x
                .get("previous")
                .map(|v| v.as_str().ok_or("原记忆无效"))
                .transpose()?;
            let rev = x
                .get("rev")
                .map(|v| v.as_i64().ok_or("记忆版本无效"))
                .transpose()?;
            let deleted = a.db().0.execute(
                "DELETE FROM memories WHERE owner='owner' AND id=?1 AND (?2 IS NULL OR txt=?2) AND (?3 IS NULL OR rev=?3)",
                rusqlite::params![id, previous,rev],
            )?;
            if (previous.is_some() || rev.is_some()) && deleted == 0 {
                return Err("记忆已变化，请刷新后核对".into());
            }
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
        "ack_notice" => a.db().ack_notice(field(&x, "token"))?,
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
        "recover_document" => {
            let d = a.db();
            let _files = a.file_lock.lock().unwrap();
            d.recover_document(id, job_revision(&x["rev"])?, &a.files)?;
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
                a.voice.reload(&a.live);
            }
        }
        "settings" => {
            let _guard = a.dispatch.lock().unwrap();
            let (before, after) = {
                let d = a.db();
                let before = d.setting()?;
                d.patch(&x["value"])?;
                (before, d.setting()?)
            };
            settings::apply(a, &before, &after);
        }
        "retry_audio" => {
            let _guard = a.dispatch.lock().unwrap();
            if a.db().setting()?["voice"] != true {
                return Err("麦克风已关闭".into());
            }
            let mut live = a.live.lock().unwrap();
            if live.flow.audio_driver_wait {
                return Err("仍在等待声卡释放，系统会自动复查".into());
            }
            if live.ready || live.enrolling || live.flow.audio_retry_ms.is_none() {
                return Err("当前没有等待重试的音频故障".into());
            }
            a.voice.send(voice::Control::Retry)?;
            live.reduce(Event::AudioRetryStarted);
            drop(live);
            a.events.signal();
        }
        "call" | "hang" | "enroll" => {
            let _guard = a.dispatch.lock().unwrap();
            if op == "enroll" && a.db().setting()?["engine"] == "seeduplex" {
                return Err("纯豆包始终按访客处理，请切回经典模式后录入声纹".into());
            }
            if op == "enroll" && x["consent"] != true {
                return Err("需要同意本机录音".into());
            }
            if op == "call" && a.db().setting()?["voice"] != true {
                return Err("请先开启麦克风".into());
            }
            if op == "call" && !a.live.lock().unwrap().ready {
                return Err("音频尚未就绪，请恢复后再发起对话".into());
            }
            a.voice.send(match op {
                "call" => voice::Control::Call,
                "hang" => voice::Control::Hang,
                _ => voice::Control::Enroll,
            })?;
        }
        "clear_print" => {
            let _guard = a.dispatch.lock().unwrap();
            let d = a.db();
            let mut cfg = d.setting()?;
            cfg["identity"] = json!("open");
            cfg["print"] = json!([]);
            d.save(&cfg)?;
            drop(d);
            a.access.revoke(false, false, true);
            a.invalidate_capture();
        }
        _ => return Err("未知操作".into()),
    }
    Ok(json!({"ok":true}))
}
// A fast restart may briefly overlap the previous listener's teardown.
// Retry only the configured address, before opening the database or recovering jobs.
pub fn listen(addr: &str) -> R<tiny_http::Server> {
    use std::{io::ErrorKind, net::TcpListener};
    for backoff in [50, 100, 200, 400] {
        match TcpListener::bind(addr) {
            Ok(socket) => return tiny_http::Server::from_listener(socket, None),
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                eprintln!("本机端口占用，{backoff} 毫秒后重试");
                thread::sleep(Duration::from_millis(backoff));
            }
            Err(e) => return Err(e.into()),
        }
    }
    tiny_http::Server::from_listener(TcpListener::bind(addr)?, None)
}

pub fn serve(a: Arc<App>, server: tiny_http::Server, token: &str, addr: &str) -> R<()> {
    let listener = Listener {
        app: a.clone(),
        auth: format!("Bearer {token}"),
        addr: addr.to_owned(),
        mobile_host: std::env::var("HOTCAT_HTTPS_HOST")
            .ok()
            .filter(|h| !h.is_empty()),
        commands: Mutex::default(),
    };
    let listener = Arc::new(listener);
    let (tx, rx) = mpsc::sync_channel::<tiny_http::Request>(16);
    let rx = Arc::new(Mutex::new(rx));
    for index in 0..4 {
        let queue = rx.clone();
        let server = listener.clone();
        thread::Builder::new()
            .name(format!("http-{index}"))
            .spawn(move || loop {
                let next = queue.lock().unwrap().recv();
                let Ok(request) = next else { return };
                server.handle(request);
            })?;
    }
    drop(rx);
    while !a.stop_service.load(SeqCst) {
        if let Some(req) = server.recv_timeout(Duration::from_millis(250))? {
            match tx.try_send(req) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(req)) => {
                    let _ = req.respond(tiny_http::Response::empty(503));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return Err("网页服务线程已退出".into()),
            }
        }
    }
    Ok(())
}

// Read bodies and write responses outside the command gate. Pairing, revocation
// and admission remain serialized, including requests from different clients.
struct Listener {
    app: Arc<App>,
    auth: String,
    addr: String,
    mobile_host: Option<String>,
    commands: Mutex<mobile::Pairing>,
}
impl Listener {
    fn handle(&self, mut req: tiny_http::Request) {
        use tiny_http::{Header, Method, Response};
        let a = &self.app;
        let addr = self.addr.as_str();
        let auth = self.auth.as_str();
        let mobile_host = &self.mobile_host;
        let origin = format!("https://{}", mobile_host.as_deref().unwrap_or_default());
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
        let mut subscribe = false;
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
                                include_str!("../web/memory.js"),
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
                    .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> {
                        if err.is_eof() {
                            "请求传输中断，消息未提交，请重新发送".into()
                        } else {
                            "请求格式无效，请刷新页面后重试".into()
                        }
                    })
                    .and_then(|v: V| {
                        let mut pairing = self.commands.lock().unwrap();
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
                                    *pairing = mobile::Pairing::default();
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
                                return terminal::web(a, &v);
                            }
                            return terminal::local(a, &v);
                        }
                        let op = field(&v, "op");
                        if op == "events" {
                            subscribe = true;
                            return Ok(V::Null);
                        }
                        let transient = matches!(
                            op,
                            "chat"
                                | "edit_queued"
                                | "cancel_queued"
                                | "stop"
                                | "host_decide"
                                | "call"
                                | "hang"
                                | "enroll"
                        );
                        let reply = request(a, v);
                        if transient {
                            a.events.signal();
                        }
                        reply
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
        if subscribe {
            if let Err(e) = a.events.subscribe(req) {
                a.error(format!("无法订阅状态 · {e}"));
            }
            return;
        }
        let mut r = Response::from_string(body).with_status_code(code);
        for (k,v) in [("Content-Type",mime),("Cache-Control","no-store"),("X-Frame-Options","DENY"),("Content-Security-Policy","default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")]{
r.add_header(Header::from_bytes(k,v).unwrap());}
        if let Some(value) = cookie {
            r.add_header(Header::from_bytes("Set-Cookie", value).unwrap());
        }
        let _ = req.respond(r);
    }
}
mod cli;
pub use cli::cli;

#[cfg(test)]
mod sync_tests;
