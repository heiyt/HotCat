use super::*;
use std::io::ErrorKind;
use std::time::Instant;

const HEARTBEAT_LIMIT: Duration = Duration::from_secs(4);
const POWER_LIFETIME: Duration = Duration::from_secs(6);

fn clear_link(live: &Mutex<Live>, label: String, online: Option<bool>) {
    let mut l = live.lock().unwrap();
    l.board = label;
    l.board_online = online;
    l.telemetry = V::Null;
}

pub fn spawn(a: Arc<App>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !a.stop_service.load(SeqCst) {
            let version = a.settings.load(SeqCst);
            let path = a.db().setting().map(|cfg| field(&cfg, "serial").to_owned());
            match path {
                Err(_) => clear_link(&a.live, "读取串口设置失败".into(), None),
                Ok(path) if path.is_empty() => {
                    clear_link(&a.live, "模拟".into(), None);
                }
                Ok(path) => {
                    if let Err(e) = connected(&a, &path, version) {
                        clear_link(&a.live, format!("未连接 · {e}"), Some(false));
                    }
                }
            }
            thread::park_timeout(Duration::from_secs(2));
        }
    })
}
fn connected(a: &App, path: &str, mut version: u64) -> R<()> {
    if !(path.starts_with("/dev/ttyUSB") || path.starts_with("/dev/ttyACM"))
        || path[5..].contains('/')
    {
        return Err("请指定 USB 串口".into());
    }
    let mut dev = serialport::new(path, 115200)
        .timeout(Duration::from_millis(6))
        .open()?;
    exchange(&a.live, &mut *dev, || {
        if a.stop_service.load(SeqCst) {
            return false;
        }
        let current = a.settings.load(SeqCst);
        if current == version {
            return true;
        }
        // Voice activation and other unrelated settings must not reset the MCU.
        version = current;
        a.db()
            .setting()
            .is_ok_and(|cfg| field(&cfg, "serial") == path)
    })
}
fn exchange(
    live: &Mutex<Live>,
    dev: &mut dyn serialport::SerialPort,
    running: impl FnMut() -> bool,
) -> R<()> {
    let result = session(live, dev, running);
    // An intentional port change is not an offline edge. A lost connection
    // stays offline throughout retries until the next successful handshake.
    clear_link(live, "已断开".into(), result.is_err().then_some(false));
    // Best effort even on timeouts. The MCU must also stop on loss of heartbeat.
    let stop = writeln!(dev, "{}", json!({"type":"stop","mouth":0}));
    result?;
    stop?;
    Ok(())
}

struct Link {
    ready: bool,
    last_ack: Instant,
    power_at: Option<Instant>,
}

impl Link {
    fn new(live: &Mutex<Live>) -> Self {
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

    fn check(&mut self, live: &Mutex<Live>, now: Instant) -> R<()> {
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

    fn receive(&mut self, live: &Mutex<Live>, packet: &V) -> R<()> {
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

fn session(
    live: &Mutex<Live>,
    dev: &mut dyn serialport::SerialPort,
    mut running: impl FnMut() -> bool,
) -> R<()> {
    let mut line = Vec::new();
    let mut overflow = false;
    let mut buf = [0; 256];
    let mut seq = 0u64;
    let mut link = Link::new(live);
    writeln!(dev, "{}", json!({"type":"hello","v":1}))?;
    while running() {
        link.check(live, Instant::now())?;
        if !link.ready && seq > 0 && seq.is_multiple_of(25) {
            writeln!(dev, "{}", json!({"type":"hello","v":1}))?;
        }
        if link.ready {
            let pkt = {
                let l = live.lock().unwrap();
                json!({"type":"pose","seq":seq,"play":l.turn,"talk":l.speaking,"active":l.active,"emotion":l.emotion,"strength":l.strength,"mouth":l.mouth})
            };
            writeln!(dev, "{pkt}")?;
        }
        seq += 1;
        match dev.read(&mut buf) {
            Ok(0) => return Err("串口已断开".into()),
            Ok(n) => {
                for b in &buf[..n] {
                    if *b == 10 {
                        if overflow {
                            overflow = false;
                            line.clear();
                            continue;
                        }
                        if let Ok(v) = serde_json::from_slice::<V>(&line) {
                            link.receive(live, &v)?;
                        }
                        line.clear();
                    } else if line.len() < 1024 {
                        line.push(*b)
                    } else {
                        overflow = true;
                    }
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(e.into()),
        }
        thread::sleep(Duration::from_millis(34));
    }
    Ok(())
}

#[test]
fn heartbeat_cannot_revive_an_expired_power_sample() -> R<()> {
    let live = Mutex::new(Live::default());
    let mut link = Link::new(&live);
    let power = json!({"type":"power","amps":1.2,"watts":6});
    link.receive(&live, &power)?;
    assert!(!link.ready);
    assert!(live.lock().unwrap().telemetry.is_null());
    link.receive(&live, &json!({"type":"hello","v":1}))?;
    link.receive(&live, &power)?;
    let sample = link.power_at.unwrap();
    link.receive(&live, &json!({"type":"power","amps":-1,"watts":null}))?;
    assert_eq!(link.last_ack, sample);
    link.receive(&live, &json!({"type":"heartbeat"}))?;
    link.last_ack = sample + Duration::from_secs(5);
    link.check(&live, sample + POWER_LIFETIME)?;
    assert!(live.lock().unwrap().telemetry.is_null());
    assert_eq!(live.lock().unwrap().board_online, Some(true));
    assert!(link.check(&live, sample + Duration::from_secs(10)).is_err());
    Ok(())
}

#[test]
fn reconnect_requires_a_fresh_handshake_and_measurements() -> R<()> {
    let live = Mutex::new(Live {
        board_online: Some(false),
        telemetry: json!({"amps":1.0,"watts":5}),
        ..Default::default()
    });
    let mut link = Link::new(&live);
    assert!(live.lock().unwrap().telemetry.is_null());
    link.receive(&live, &json!({"type":"heartbeat"}))?;
    assert_eq!(live.lock().unwrap().board_online, Some(false));
    link.receive(&live, &json!({"type":"hello","v":1}))?;
    assert_eq!(live.lock().unwrap().board_online, Some(true));
    link.receive(&live, &json!({"type":"power","watts":0}))?;
    let reading = live.lock().unwrap().telemetry.clone();
    assert!(reading["amps"].is_null());
    assert_eq!(reading["watts"].as_f64(), Some(0.));
    assert!(link.receive(&live, &json!({"type":"hello","v":2})).is_err());
    Ok(())
}

#[test]
fn virtual_controller() -> R<()> {
    use serialport::{SerialPort, TTYPort};
    use std::io::{BufRead, BufReader, Write};
    let (mut master, mut slave) = TTYPort::pair()?;
    master.set_timeout(Duration::from_secs(2))?;
    slave.set_timeout(Duration::from_millis(6))?;
    let live = Mutex::new(Live {
        speaking: true,
        mouth: 53,
        emotion: "happy".into(),
        strength: 70,
        turn: 9,
        ..Default::default()
    });
    let keep = AtomicBool::new(true);
    thread::scope(|scope| -> R<()> {
        let worker = scope.spawn(|| exchange(&live, &mut slave, || keep.load(SeqCst)));
        let mut sim = BufReader::new(&mut master);
        let read = |s: &mut BufReader<&mut TTYPort>| -> R<V> {
            let mut line = String::new();
            s.read_line(&mut line)?;
            Ok(serde_json::from_str(&line)?)
        };
        let check = (|| -> R<()> {
            assert_eq!(read(&mut sim)?, json!({"type":"hello","v":1}));
            sim.get_mut().write_all(
                b"{\"type\":\"hello\",\"v\":1}\n{\"type\":\"power\",\"amps\":1.2,\"watts\":6}\n",
            )?;
            let p = read(&mut sim)?;
            assert_eq!(p["type"], "pose");
            assert_eq!(p["play"], 9);
            assert_eq!(p["mouth"], 53);
            assert_eq!(p["emotion"], "happy");
            assert_eq!(p["talk"], true);
            // Power can arrive in a separate read after the first pose.
            let mut telemetry = V::Null;
            for _ in 0..8 {
                telemetry = live.lock().unwrap().telemetry.clone();
                if !telemetry.is_null() {
                    break;
                }
                read(&mut sim)?;
            }
            assert_eq!(telemetry["amps"].as_f64(), Some(1.2));
            assert_eq!(telemetry["watts"].as_f64(), Some(6.0));
            {
                let mut l = live.lock().unwrap();
                l.speaking = false;
                l.mouth = 0;
            }
            for _ in 0..8 {
                let next = read(&mut sim)?;
                if next["talk"] == false && next["mouth"] == 0 {
                    return Ok(());
                }
            }
            Err("missing idle pose".into())
        })();
        keep.store(false, SeqCst);
        worker.join().unwrap()?;
        check?;
        assert_eq!(live.lock().unwrap().board_online, None);
        assert!(live.lock().unwrap().telemetry.is_null());
        for _ in 0..8 {
            let last = read(&mut sim)?;
            if last["type"] == "stop" && last["mouth"] == 0 {
                return Ok(());
            }
        }
        Err("missing shutdown packet".into())
    })
}
