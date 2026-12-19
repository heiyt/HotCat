//! Version 1 wire protocol. No raw actuator channel is accepted or emitted.
use super::*;
pub(super) fn pose(l: &Live, seq: u64) -> V {
    let mood = match l.emotion.as_str() {
        m @ ("neutral" | "happy" | "sad" | "playful" | "curious" | "angry" | "surprised"
        | "sleepy" | "thinking") => m,
        _ => "neutral",
    };
    json!({"type":"pose","seq":seq,"play":l.turn,"talk":l.speaking,"active":l.active,"emotion":mood,
       "strength":l.strength.min(100),"mouth":if l.speaking{l.mouth.min(100)}else{0}})
}

pub(super) struct Link {
    pub(super) ready: bool,
    pub(super) last_ack: Instant,
    pub(super) power_at: Option<Instant>,
}

impl Link {
    pub(super) fn new(live: &Mutex<Live>) -> Self {
        let mut l = live.lock().unwrap();
        l.board = "等待控制板回应".into();
        if l.board_online == Some(true) {
            l.board_online = None;
        }
        l.telemetry = V::Null;
        Self {
            ready: false,
            last_ack: Instant::now(),
            power_at: None,
        }
    }

    pub(super) fn check(&mut self, live: &Mutex<Live>, now: Instant) -> R<()> {
        if now.duration_since(self.last_ack) > HEARTBEAT_LIMIT {
            return Err("控制板心跳超时".into());
        }
        // Heartbeats do not extend the lifetime of an old power measurement.
        if self
            .power_at
            .is_some_and(|at| now.duration_since(at) >= POWER_LIFETIME)
        {
            live.lock().unwrap().telemetry = V::Null;
            self.power_at = None;
        }
        Ok(())
    }

    pub(super) fn receive(&mut self, live: &Mutex<Live>, packet: &V) -> R<()> {
        let measurement = match field(packet, "type") {
            "hello" if packet["v"] == 1 => None,
            "hello" => return Err("控制板协议版本不匹配".into()),
            "heartbeat" if self.ready => None,
            "power" if self.ready => {
                let amps = packet["amps"]
                    .as_f64()
                    .filter(|v| *v >= 0. && (*v * 1000.).is_finite());
                let watts = packet["watts"]
                    .as_f64()
                    .filter(|v| *v >= 0. && v.is_finite());
                if amps.is_none() && watts.is_none() {
                    return Ok(());
                }
                Some(json!({"amps":amps,"watts":watts,"at":db::now()}))
            }
            _ => return Ok(()),
        };
        self.last_ack = Instant::now();
        if !self.ready {
            self.ready = true;
            let mut l = live.lock().unwrap();
            l.board = "已连接".into();
            l.board_online = Some(true);
        }
        if let Some(power) = measurement {
            self.power_at = Some(self.last_ack);
            live.lock().unwrap().telemetry = power;
        }
        Ok(())
    }
}

#[test]
fn pose_cannot_send_untrusted_actions() {
    let live = Live {
        mouth: 300,
        emotion: "servo".into(),
        strength: 200,
        ..Default::default()
    };
    let p = pose(&live, 2);
    assert_eq!(p["mouth"], 0);
    assert_eq!(p["strength"], 100);
    assert_eq!(p["emotion"], "neutral");
    assert_eq!(p.as_object().unwrap().len(), 8);
}
