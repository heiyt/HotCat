use super::*;

pub(super) fn finish(t: &Turn, result: R<Reply>) {
    let a = &t.app;
    let _guard = a.dispatch.lock().unwrap();
    a.emit(Event::Finish(
        t.lane(),
        result.as_ref().map_or("失败", |r| r.outcome.label()),
    ));
    let failure = result.err().map(|err| err.to_string());
    let next = a.sessions.complete(t.rev, failure.as_deref());
    if let Some(error) = failure {
        if a.sessions.current() == t.rev {
            a.error(error);
        }
    }
    a.inflight.fetch_sub(1, SeqCst);
    a.events.signal();
    if let Some((id, text)) = next {
        if let Err(e) = start_locked(a, &text, Who::Admin, false, false, Some(id)) {
            let error = format!("队列已停止，无法开始下一条消息：{e}");
            a.sessions.handoff_failed(id, &error);
            a.error(error);
        }
    }
}

pub enum Origin {
    Voice(u64),
    Text(Option<i64>),
}

pub fn submit(a: &Arc<App>, text: &str, who: Who, origin: Origin, background: bool) -> R<u64> {
    submit_inner(a, text, who, origin, background, None)
}
pub fn submit_voice(a: &Arc<App>, text: &str, who: Who, epoch: u64, expected_rev: u64) -> R<u64> {
    submit_inner(
        a,
        text,
        who,
        Origin::Voice(epoch),
        false,
        Some(expected_rev),
    )
}
fn submit_inner(
    a: &Arc<App>,
    text: &str,
    who: Who,
    origin: Origin,
    background: bool,
    expected_rev: Option<u64>,
) -> R<u64> {
    let text = text.trim();
    if text.is_empty() || text.len() > 12000 {
        return Err("消息为空或超过限制".into());
    }
    let _guard = a.dispatch.lock().unwrap();
    if expected_rev.is_some_and(|rev| rev != a.sessions.current()) {
        return Ok(0);
    }
    let voice = match origin {
        Origin::Voice(epoch) if epoch != a.sessions.epoch() => return Ok(0),
        Origin::Voice(_) => true,
        Origin::Text(Some(chat)) if chat != a.db().active()? => {
            return Err("当前聊天已切换，请核对聊天后再发送".into());
        }
        Origin::Text(_) => false,
    };
    if !voice && !background && who == Who::Admin {
        if let Some(ticket) = a.sessions.try_enqueue(text)? {
            return Ok(ticket);
        }
    }
    start_locked(a, text, who, voice, background, None)
}

// The dispatch lock serializes both direct submissions and queue handoffs.
// Only now append the question and read history, including the prior answer.
fn start_locked(
    a: &Arc<App>,
    text: &str,
    who: Who,
    voice: bool,
    background: bool,
    ticket: Option<u64>,
) -> R<u64> {
    if a.inflight.load(SeqCst) >= 5 {
        return Err("等待中的请求过多，请稍后重试".into());
    }
    let Some(crate::session::Input {
        cfg,
        chat,
        user_msg,
        history,
    }) = a.sessions.prepare(&a.db(), text, who, voice, background)?
    else {
        return Ok(0);
    };
    let rev = a.advance(ticket, Some((who, voice)));
    a.inflight.fetch_add(1, SeqCst);
    let t = Turn {
        app: a.clone(),
        rev,
        who,
        voice,
        chat,
        user_msg,
        job: 0,
        job_revision: 0,
        scheduled: false,
        start: db::now(),
    };
    if let Err(e) = thread::Builder::new()
        .name(format!("chat-{rev}"))
        .spawn(move || {
            let result = t.run(cfg, history, "");
            queue::finish(&t, result);
        })
    {
        a.inflight.fetch_sub(1, SeqCst);
        let error = format!("无法启动对话线程：{e}");
        // For queued submissions the handoff caller records the failure once.
        // Completing here would pop a second ticket with no worker to run it.
        a.emit(Event::Finish(Lane::Turn(rev), "失败"));
        if ticket.is_none() {
            a.sessions.complete(rev, Some(&error));
            a.error(&error);
        }
        return Err(error.into());
    }
    Ok(rev)
}
