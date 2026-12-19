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

mod protocol;
use protocol::Link;

// Only the port selection, live display, shutdown flag and invalidation signal
// cross this boundary. The controller cannot read chat, credentials or tools.
#[derive(Default)]
pub struct Manager {
    pub epoch: AtomicU64,
    path: Mutex<String>,
}
impl Manager {
    pub fn configure(&self, path: &str) {
        *self.path.lock().unwrap() = path.into();
        self.epoch.fetch_add(1, SeqCst);
    }
    pub fn spawn(
        self: Arc<Self>,
        live: Arc<Mutex<Live>>,
        stop: Arc<AtomicBool>,
        events: Arc<events::Bus>,
    ) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            let mut previous = None;
            while !stop.load(SeqCst) {
                let version = self.epoch.load(SeqCst);
                let path = self.path.lock().unwrap().clone();
                let mut signal = || {
                    let l = live.lock().unwrap();
                    let state = (l.board.clone(), l.telemetry.clone());
                    if previous.as_ref() != Some(&state) {
                        previous = Some(state);
                        events.signal();
                    }
                };
                if path.is_empty() {
                    clear_link(&live, "模拟".into(), None);
                } else if let Err(e) = connected(&live, &path, || {
                    signal();
                    !stop.load(SeqCst) && version == self.epoch.load(SeqCst)
                }) {
                    clear_link(&live, format!("未连接 · {e}"), Some(false));
                }
                signal();
                thread::park_timeout(Duration::from_secs(2));
            }
        })
    }
}
fn connected(live: &Mutex<Live>, path: &str, running: impl FnMut() -> bool) -> R<()> {
    let number = path
        .strip_prefix("/dev/ttyUSB")
        .or_else(|| path.strip_prefix("/dev/ttyACM"));
    if !number.is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())) {
        return Err("请指定 USB 串口编号".into());
    }
    let mut dev = serialport::new(path, 115200)
        .timeout(Duration::from_millis(6))
        .open()?;
    exchange(live, &mut *dev, running)
}

fn exchange(
    live: &Mutex<Live>,
    dev: &mut (impl std::io::Read + std::io::Write + ?Sized),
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

fn session(
    live: &Mutex<Live>,
    dev: &mut (impl std::io::Read + std::io::Write + ?Sized),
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
            let pkt = protocol::pose(&live.lock().unwrap(), seq);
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
