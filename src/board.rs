use super::*;

pub fn spawn(a: Arc<App>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !a.stop_service.load(SeqCst) {
            let version = a.settings.load(SeqCst);
            let path = a
                .db()
                .setting()
                .ok()
                .map(|c| field(&c, "serial").to_string())
                .unwrap_or_default();
            if path.is_empty() {
                let mut l = a.live.lock().unwrap();
                l.board = "模拟".into();
                l.board_online = None;
                l.telemetry = V::Null;
            } else if let Err(e) = connected(&a, &path, version) {
                let mut l = a.live.lock().unwrap();
                l.board = format!("未连接 · {e}");
                l.board_online = Some(false);
                l.telemetry = V::Null;
            }
            thread::park_timeout(Duration::from_secs(2));
        }
    })
}
fn connected(a: &App, path: &str, version: u64) -> R<()> {
    if !(path.starts_with("/dev/ttyUSB") || path.starts_with("/dev/ttyACM"))
        || path[5..].contains('/')
    {
        return Err("请指定 USB 串口".into());
    }
    let mut dev = serialport::new(path, 115200)
        .timeout(Duration::from_millis(6))
        .open()?;
    exchange(&a.live, &mut *dev, || {
        a.settings.load(SeqCst) == version && !a.stop_service.load(SeqCst)
    })
}
fn exchange(
    live: &Mutex<Live>,
    dev: &mut dyn serialport::SerialPort,
    running: impl Fn() -> bool,
) -> R<()> {
    let result = session(live, dev, running);
    // Best effort even on timeouts. The MCU must also stop on loss of heartbeat.
    let stop = writeln!(dev, "{}", json!({"type":"stop","mouth":0}));
    result?;
    stop?;
    Ok(())
}
fn session(
    live: &Mutex<Live>,
    dev: &mut dyn serialport::SerialPort,
    running: impl Fn() -> bool,
) -> R<()> {
    let mut line = Vec::new();
    let mut overflow = false;
    let mut buf = [0; 256];
    let mut seq = 0u64;
    let mut ack = std::time::Instant::now();
    let mut valid = false;
    writeln!(dev, "{}", json!({"type":"hello","v":1}))?;
    live.lock().unwrap().board = "等待控制板回应".into();
    while running() {
        if ack.elapsed() > Duration::from_secs(4) {
            return Err("控制板心跳超时".into());
        }
        if !valid && seq > 0 && seq.is_multiple_of(25) {
            writeln!(dev, "{}", json!({"type":"hello","v":1}))?;
        }
        let pkt = {
            let l = live.lock().unwrap();
            json!({"type":"pose","seq":seq,"play":l.turn,"talk":l.speaking,"active":l.active,"emotion":l.emotion,"strength":l.strength,"mouth":l.mouth})
        };
        if valid {
            writeln!(dev, "{pkt}")?;
        }
        seq += 1;
        match dev.read(&mut buf) {
            Ok(n) => {
                for b in &buf[..n] {
                    if *b == 10 {
                        if overflow {
                            overflow = false;
                            line.clear();
                            continue;
                        }
                        if let Ok(v) = serde_json::from_slice::<V>(&line) {
                            if v["type"] == "hello" && v["v"] == 1 {
                                valid = true;
                            }
                            if valid && matches!(field(&v, "type"), "hello" | "power" | "heartbeat")
                            {
                                ack = std::time::Instant::now();
                                let mut l = live.lock().unwrap();
                                l.board = "已连接".into();
                                l.board_online = Some(true);
                                if v["type"] == "power" {
                                    l.telemetry = json!({"amps":v["amps"].as_f64(),"watts":v["watts"].as_f64(),"at":db::now()})
                                }
                            }
                        }
                        line.clear();
                    } else if line.len() < 1024 {
                        line.push(*b)
                    } else {
                        overflow = true;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e.into()),
        }
        thread::sleep(Duration::from_millis(34));
    }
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
        for _ in 0..8 {
            let last = read(&mut sim)?;
            if last["type"] == "stop" && last["mouth"] == 0 {
                return Ok(());
            }
        }
        Err("missing shutdown packet".into())
    })
}
