//! Discover readback routes off the chat and API paths. Capability detection
//! only restricts the catalog. It never grants permission to execute.
use super::*;
fn executable(path: &str) -> bool {
    // Only fixed local paths. access() also checks directory traversal.
    std::ffi::CString::new(path).is_ok_and(|s| unsafe { libc::access(s.as_ptr(), libc::X_OK) == 0 })
}

fn runner(paths: &[&str]) -> V {
    if unsafe { libc::geteuid() } == 0 {
        return json!({"available":false,"reason":"请以普通用户启动服务"});
    }
    if let Some(p) = paths.iter().find(|path| !executable(path)) {
        return json!({"available":false,"reason":format!("缺少可执行程序 {p}")});
    }
    json!({"available":true,"route":"已找到运行程序，执行时再次检查权限和环境"})
}

fn discover() -> V {
    let report = |result: R<String>| match result {
        Ok(route) => json!({"available":true,"route":route}),
        Err(e) => json!({"available":false,"reason":e.to_string()}),
    };
    let topics: Vec<_> = terminal::TOPICS
        .into_iter()
        .filter(|t| terminal::query_command(t).is_ok_and(|(p, _)| executable(p)))
        .collect();
    let readings = sensors::Readings::sample(&V::Null);
    json!({
        "brightness":report(backlight::probe()),"volume":report(volume::probe()),
        "terminal_query":{"available": !topics.is_empty(),"topics":topics},
        "host_command":runner(&["/usr/bin/setpriv","/bin/sh"]),
        "sandbox":runner(&["/usr/bin/setpriv","/usr/bin/bwrap","/usr/bin/python3","/usr/bin/prlimit"]),
        "cpu_temperature":{"available":readings.cpu.is_some()},
        "memory":{"available":readings.memory.is_some()},
        "disk":{"available":!disk().is_null()}
    })
}

#[derive(Default)]
pub struct Registry(Mutex<V>);
impl Registry {
    pub fn spawn(self: Arc<Self>, stop: Arc<AtomicBool>, events: Arc<events::Bus>) {
        thread::spawn(move || {
            while !stop.load(SeqCst) {
                let snapshot = discover();
                {
                    let mut state = self.0.lock().unwrap();
                    if *state != snapshot {
                        *state = snapshot;
                        events.signal();
                    }
                }
                thread::sleep(Duration::from_secs(30));
            }
        });
    }
    pub fn snapshot(&self) -> V {
        self.0.lock().unwrap().clone()
    }
    pub fn restrict(&self, tools: &mut Vec<V>, auto: bool) {
        let caps = self.snapshot();
        tools.retain_mut(|v| {
            let f = &mut v["function"];
            match field(f, "name") {
                n @ ("volume" | "brightness") => caps[n]["available"] == true,
                "condition" | "device_schedule" => {
                    // Intersect the permission-filtered catalog with discovered
                    // routes. A scheduled action must not bypass direct filtering.
                    if let Some(ops) = f["parameters"]["properties"]["op"]["enum"].as_array_mut() {
                        ops.retain(|op| match op.as_str() {
                            Some("volume" | "mute" | "unmute") => {
                                caps["volume"]["available"] == true
                            }
                            Some("brightness") => caps["brightness"]["available"] == true,
                            _ => true,
                        });
                    }
                    true
                }
                "terminal_query" => {
                    let query = &caps["terminal_query"];
                    if query["topics"].is_array() {
                        f["parameters"]["properties"]["topic"]["enum"] = query["topics"].clone();
                    }
                    query["available"] != false
                }
                // A manual review remains possible even before installing
                // Bubblewrap. The runner itself never falls back to the host.
                "request_script" if auto => caps["sandbox"]["available"] != false,
                "host_command" => caps["host_command"]["available"] != false,
                _ => true,
            }
        });
    }
}

pub(super) fn disk() -> V {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: statvfs initializes this struct only on success. Static C string.
    let disk = unsafe {
        if libc::statvfs(c"/".as_ptr(), stat.as_mut_ptr()) != 0 {
            return V::Null;
        }
        stat.assume_init()
    };
    json!({"mount":"/","available_bytes":disk.f_bavail.saturating_mul(disk.f_frsize),
        "total_bytes":disk.f_blocks.saturating_mul(disk.f_frsize)})
}
#[test]
fn probes_can_only_remove_capabilities() {
    let r = Registry(Mutex::new(
        json!({"volume":{"available":true},"brightness":{"available":false}}),
    ));
    for allow in [true, false] {
        let mut cfg = db::defaults();
        cfg["volume"] = json!(allow);
        let mut catalog = tools::catalog(&cfg, Who::Admin, false);
        r.restrict(&mut catalog, false);
        for name in ["condition", "device_schedule"] {
            let params = &catalog
                .iter()
                .find(|t| t["function"]["name"] == name)
                .unwrap()["function"]["parameters"];
            let ops = params["properties"]["op"]["enum"].as_array().unwrap();
            assert!(ops.contains(&json!("status")));
            assert!(!ops.contains(&json!("brightness")));
            for op in ["volume", "mute", "unmute"] {
                assert_eq!(ops.contains(&json!(op)), allow);
            }
            assert_eq!(ops.contains(&json!("notify")), name == "condition");
        }
        assert_eq!(
            catalog.iter().any(|t| t["function"]["name"] == "volume"),
            allow
        );
        assert!(!catalog
            .iter()
            .any(|t| t["function"]["name"] == "brightness"));
    }
}

#[test]
fn missing_programs_cannot_be_offered_for_execution() {
    let r = Registry(Mutex::new(
        json!({"terminal_query":{"available":true,"topics":["clock"]},
        "sandbox":{"available":false},"host_command":{"available":false}}),
    ));
    let cfg = json!({"tools":true,"scripts":true,"terminal":true,"files":true,"host_review":true});
    let mut catalog = tools::catalog(&cfg, Who::Admin, false);
    r.restrict(&mut catalog, true);
    let tool = |name: &str| catalog.iter().find(|x| x["function"]["name"] == name);
    assert!(tool("host_command").is_none() && tool("request_script").is_none());
    assert_eq!(
        tool("terminal_query").unwrap()["function"]["parameters"]["properties"]["topic"]["enum"],
        json!(["clock"])
    );
}
