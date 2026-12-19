//! A wake-up precedes speaker identification. Never send personal context or
//! grant tools. Keep both requests off the microphone and regular speech queues.
use super::*;

const LIMIT: Duration = Duration::from_secs(6);

struct Request {
    rev: u64,
    deadline: Instant,
}

impl Request {
    fn remaining(&self, voice: &Runtime) -> R<Duration> {
        if voice.turn.get() != self.rev || voice.stop_service.load(SeqCst) {
            return Err("本次唤醒已结束".into());
        }
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| "唤醒回应超时".into())
    }

    fn generate(&self, voice: &Runtime, cfg: &V) -> R<Clip> {
        let prompt = format!(
            "你是{}，一只温柔机灵的桌面猫。有人刚唤醒你，身份未知。只说一句自然、简短、口语化的中文招呼，给对方留出说话空间。灵活变换说法，不要固定说“我在”，不要叫主人，不复述唤醒词，不编造经历。不超过15个字。可在句首附一个情绪标签，例如[happy:45]，也可用curious、playful或neutral。",
            field(cfg, "name")
        );
        let messages = [
            json!({"role":"system","content":prompt}),
            json!({"role":"user","content":"刚刚开启了语音对话，请回应一声。"}),
        ];
        let mut bytes = 0;
        let mut route = voice.model.route(cfg, "");
        let reply = voice.model.stream(
            &mut route,
            &messages,
            &[],
            |part| {
                self.remaining(voice)?;
                bytes += part.len();
                if bytes > 512 {
                    return Err("唤醒回应过长".into());
                }
                Ok(())
            },
            self.remaining(voice)?,
            || self.remaining(voice).is_ok(),
        )?;
        let (text, mood, strength) = dialog::clean(&reply.text, true);
        let text = text.trim().replace("**", "");
        if !reply.tools.is_empty() || text.is_empty() || text.chars().count() > 40 {
            return Err("唤醒回应格式异常".into());
        }
        let current = voice.settings.synthesis()?;
        let sound = providers::synth_with_timeout(&current, &text, self.remaining(voice)?)?;
        Ok(Clip {
            speech: Speech {
                rev: self.rev,
                text,
                mood,
                strength,
            },
            sound: Ok(sound),
        })
    }
}

pub(super) struct Greetings {
    requests: SyncSender<Request>,
    results: Receiver<(Request, R<Clip>)>,
}

impl Greetings {
    pub(super) fn new(voice: Arc<Runtime>) -> Self {
        let (requests, work) = mpsc::sync_channel::<Request>(1);
        let (done, results) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(req) = work.recv() {
                let cfg = voice.settings.greeting();
                let result = cfg.and_then(|cfg| req.generate(&voice, &cfg));
                if done.send((req, result)).is_err() {
                    break;
                }
            }
        });
        Self { requests, results }
    }

    pub(super) fn start(&self, rev: u64) -> R<()> {
        self.requests
            .try_send(Request {
                rev,
                deadline: Instant::now() + LIMIT,
            })
            .map_err(|_| "唤醒回应繁忙，可以直接说话".into())
    }
    pub(super) fn take(&self, voice: &Runtime) -> R<Option<Clip>> {
        while let Ok((req, result)) = self.results.try_recv() {
            if voice.turn.get() != req.rev {
                continue;
            }
            match result {
                Ok(clip) if req.remaining(voice).is_ok() => return Ok(Some(clip)),
                Ok(_) => continue,
                Err(e) => return Err(format!("唤醒回应失败 · {e}，可以直接说话").into()),
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::{Response, Server};

    fn fixture() -> R<(Arc<App>, Server, V)> {
        let server = Server::http("127.0.0.1:0")?;
        let endpoint = format!("http://{}", server.server_addr());
        let db = db::Store::open(":memory:".as_ref())?;
        db.remember("私人偏好")?;
        db.start("私人聊天", None)?;
        let app = Arc::new(App::new(db, PathBuf::new(), mpsc::sync_channel(1).0));
        let cfg = json!({"name":"热猫","persona":"私人设定","model":"test-model",
            "chat_key":"fixture","chat_url":format!("{endpoint}/chat"),
            "tts_key":"fixture","tts_url":format!("{endpoint}/tts"),"tts_model":"fixture","speaker":"fixture"});
        app.db().patch(&cfg)?;
        Ok((app, server, cfg))
    }

    fn model_request(server: &Server) -> R<tiny_http::Request> {
        let mut req = server
            .recv_timeout(Duration::from_secs(3))?
            .ok_or("未请求模型")?;
        assert_eq!(req.url(), "/chat");
        let body: V = serde_json::from_reader(req.as_reader())?;
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
        assert!(body.get("tools").is_none());
        assert!(!body.to_string().contains("私人"));
        Ok(req)
    }
    fn respond(req: tiny_http::Request, text: &str) -> R<()> {
        let chunk = json!({"choices":[{"delta":{"content":text}}]});
        req.respond(Response::from_string(format!(
            "data: {chunk}\n\ndata: [DONE]\n\n"
        )))?;
        Ok(())
    }

    #[test]
    fn greeting_uses_daily_then_switches_without_personal_context() -> R<()> {
        let (app, server, _) = fixture()?;
        app.db().patch(
            &json!({"daily_url":format!("http://{}/daily",server.server_addr()),"daily_key":"daily"}),
        )?;
        let greetings = Greetings::new(app.voice.clone());
        greetings.start(app.stop())?;
        let mut first = server
            .recv_timeout(Duration::from_secs(3))?
            .ok_or("没有请求日常模型")?;
        assert_eq!(first.url(), "/daily");
        let body: V = serde_json::from_reader(first.as_reader())?;
        assert_eq!(body["enable_thinking"], false);
        assert!(!body.to_string().contains("私人"));
        first.respond(Response::empty(402))?;
        respond(model_request(&server)?, "在呢")?;
        let tts = server
            .recv_timeout(Duration::from_secs(3))?
            .ok_or("没有请求语音合成")?;
        assert_eq!(tts.url(), "/tts");
        tts.respond(Response::from_data(voice_core::audio::wav(&[135; 1600])))?;
        let (_, result) = greetings.results.recv_timeout(Duration::from_secs(3))?;
        assert_eq!(result?.speech.text, "在呢");
        assert_eq!(app.model.health()["routing"]["switches"], 1);
        Ok(())
    }

    #[test]
    fn each_wake_runs_model_and_synth_without_changing_history() -> R<()> {
        let (app, server, _cfg) = fixture()?;
        let greetings = Greetings::new(app.voice.clone());
        for expected in ["嗯，怎么啦？", "听着呢。"] {
            let rev = app.stop();
            greetings.start(rev)?;
            let request = model_request(&server)?;
            let speaker = format!("fixture-{rev}");
            app.db().patch(&json!({"speaker":speaker}))?;
            respond(request, &format!("[curious:42]{expected}"))?;
            let mut speech = server
                .recv_timeout(Duration::from_secs(3))?
                .ok_or("未请求朗读")?;
            assert_eq!(speech.url(), "/tts");
            let body: V = serde_json::from_reader(speech.as_reader())?;
            assert_eq!(body["input"], expected);
            assert_eq!(body["voice"], speaker);
            speech.respond(Response::from_data(voice_core::audio::wav(&[135; 1600])))?;
            let end = Instant::now() + Duration::from_secs(3);
            let clip = loop {
                if let Some(clip) = greetings.take(&app.voice)? {
                    break clip;
                }
                assert!(Instant::now() < end, "{}", app.live.lock().unwrap().error);
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(clip.speech.rev, rev);
            assert_eq!(clip.speech.mood, "curious");
            assert_eq!(clip.speech.strength, 42);
            assert_eq!(clip.sound?.1, 16000);
        }
        assert_eq!(app.db().last_message()?, 1);
        assert_eq!(app.voice.pending(), 0);
        Ok(())
    }

    #[test]
    fn interruption_skips_synthesis_and_suppresses_stale_audio() -> R<()> {
        let (app, server, _cfg) = fixture()?;
        let greetings = Greetings::new(app.voice.clone());
        greetings.start(app.stop())?;
        let late = model_request(&server)?;
        let next = app.stop();
        respond(late, "迟到的招呼")?;
        greetings.start(next)?;
        respond(model_request(&server)?, "新的招呼")?;
        let speech = server
            .recv_timeout(Duration::from_secs(3))?
            .ok_or("未请求朗读")?;
        assert_eq!(speech.url(), "/tts");
        app.stop();
        speech.respond(Response::from_data(voice_core::audio::wav(&[160; 1600])))?;
        // Seeing the next request proves the previous synthesis has finished.
        greetings.start(app.stop())?;
        let last = model_request(&server)?;
        assert!(greetings.take(&app.voice)?.is_none());
        assert!(app.live.lock().unwrap().error.is_empty());
        respond(last, "")?;
        let (req, bad) = greetings.results.recv_timeout(Duration::from_secs(3))?;
        assert_eq!(req.rev, app.sessions.current());
        assert!(bad.is_err());
        Ok(())
    }
}
