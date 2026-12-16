//! A terminal client for the running service. No second model or audio process.
use super::*;
use std::{
    io::{self, IsTerminal, Write},
    time::Instant,
};

struct Client {
    url: String,
    key: String,
    http: ureq::Agent,
}

// Don't let untrusted model/terminal output control the terminal or reorder text.
fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\n' || c == '\t' {
            out.push(c);
        } else if c.is_control()
            || matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')
        {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}
impl Client {
    fn call(&self, x: V) -> R<V> {
        let v: V = self
            .http
            .post(&self.url)
            .set("Authorization", &format!("Bearer {}", self.key))
            .send_json(x)
            .map_err(|_| "无法访问热猫，请确认服务已启动且本机令牌有效")?
            .into_json()?;
        if let Some(e) = v["error"].as_str() {
            return Err(printable(e).into());
        }
        Ok(v)
    }
    fn chat(&self, text: &str) -> R<()> {
        let ticket = self.call(json!({"op":"chat","text":text}))?;
        let turn = ticket["turn"]
            .as_u64()
            .ok_or("服务版本过旧，请更新热猫服务")?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(300) {
            let result = self.call(json!({"op":"chat_result","turn":turn}))?;
            if result["done"] == true {
                println!("{}", printable(field(&result, "text")));
                return Ok(());
            }
            thread::sleep(Duration::from_millis(200));
        }
        Err("等待回复超时，请在聊天记录中查看结果".into())
    }

    fn review(&self) -> R<()> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err("需要交互终端，请在泰山派本机或 ssh -t 中确认".into());
        }
        let p = self.call(json!({"op":"script_preview"}))?;
        let source = field(&p, "source");
        if source.is_empty()
            || source.len() > 16384
            || workspace::receipt("", source)["sha256"] != p["digest"]
        {
            return Err("脚本校验失败".into());
        }
        println!(
            "申请来自{} · {} · SHA-256 {}",
            printable(field(&p, "who")),
            printable(field(&p, "name")),
            field(&p, "digest")
        );
        println!("──────── Python 源码 ────────");
        for (i, line) in printable(source).split('\n').enumerate() {
            println!("{:>4} │ {line}", i + 1);
        }
        println!("──────── 源码结束 ──────────");
        println!(
            "离线隔离运行一次，{}。地址空间 384 MiB，CPU 9 秒，运行超时 10 秒。",
            if p["workspace_input"] == true {
                "可读取工作区普通文件快照"
            } else {
                "不带入其他工作区文件"
            }
        );
        println!("标准输出和错误仅在本终端显示。生成的附件会另存到工作区并发送至当前聊天。");
        print!("输入 RUN 确认，其他输入拒绝 > ");
        io::stdout().flush()?;
        let mut reply = String::new();
        io::stdin().read_line(&mut reply)?;
        if reply.trim() != "RUN" {
            self.call(json!({"op":"script_reject","ticket":p["ticket"]}))?;
            println!("已拒绝");
            return Ok(());
        }
        self.call(json!({"op":"script_run_cli","digest":p["digest"],"ticket":p["ticket"]}))?;
        let start = Instant::now();
        loop {
            let result = self.call(json!({"op":"script_result","ticket":p["ticket"]}))?;
            if !result.is_null() {
                for k in ["stdout", "stderr"] {
                    println!("{}", printable(field(&result, k)))
                }
                if result["ok"] != true {
                    return Err("隔离运行失败".into());
                }
                break;
            }
            // A claimed review may first wait for another sandbox to finish.
            if start.elapsed() > Duration::from_secs(30) {
                return Err("等待结果超时".into());
            }
            thread::sleep(Duration::from_millis(80));
        }
        println!("运行完成");
        Ok(())
    }

    fn console(&self) -> R<()> {
        let tty = io::stdin().is_terminal();
        if tty {
            println!("热猫 · 当前聊天与网页同步，/help 查看命令，/quit 退出");
        }
        loop {
            if tty {
                print!("你 > ");
                io::stdout().flush()?;
            }
            let mut line = String::new();
            if io::stdin().read_line(&mut line)? == 0 {
                break;
            }
            let text = line.trim();
            if matches!(text, "/quit" | "/exit") {
                break;
            }
            if text.is_empty() {
                continue;
            }
            if let Err(e) = self.line(text) {
                eprintln!("{}", printable(&e.to_string()));
            }
        }
        Ok(())
    }
    fn line(&self, text: &str) -> R<()> {
        match text{
            "/help"=>println!("/new 新聊天   /history 聊天列表   /use 数字 切换聊天   /tasks 任务\n/status 语音状态   /review 脚本确认   /quit 退出   // 开头发送普通斜线"),
            "/new" => {self.call(json!({"op":"select","id":0}))?;println!("已开始新聊天");}
            "/status"=> {
                let v=self.call(json!({"op":"status"}))?;
                let l=&v["live"];
                let state=if v["settings"]["voice"]!=true{"语音已关闭"}else if l["ready"]!=true{"设备未就绪"}else if l["active"]==true{"对话中"}else{"等待唤醒"};
                println!("{state} · {}",printable(field(&v["settings"],"name")));
            }
            "/tasks"|"/history"=>{
                let v=self.call(json!({"op":"state"}))?;
                let list=v[if text=="/tasks"{"jobs"}else{"chats"}].as_array().ok_or("列表无效")?;
                if list.is_empty(){println!("暂无记录");}
                for row in list{
                    let title=printable(field(row,"title"));
                    if text=="/tasks"{println!("{} · {} · {title}",field(row,"status"),field(row,"kind"));}
                    else {println!("{} {} · {title}",if row["id"]==v["active"]{"*"}else{" "},row["id"]);}
                }
            }
            "/review"=>self.review()?,
            _ if text.starts_with("/use ")=>{
                let id=text[5..].trim().parse::<i64>().ok().filter(|i|*i>0).ok_or("请按 /history 中的数字切换聊天")?;
                self.call(json!({"op":"select","id":id}))?;println!("已切换聊天");
            }
            _ if text.starts_with('/')&&!text.starts_with("//")=>return Err("未知命令，请输入 /help".into()),
            _=>self.chat(text.strip_prefix("//").map_or(text,|_|&text[1..]))?,
        }
        Ok(())
    }
}
pub fn cli(root: &std::path::Path, addr: &str, args: &[String]) -> R<()> {
    let op = args[0].as_str();
    match op {
        "devices" => return Ok(voice_core::audio::devices()?),
        "--version" => {
            println!("HotCat {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        "--help" | "help" => {
            println!("hotcat chat [文字] · 不带文字时连续对话，输入 /help 查看命令\nhotcat review · 本机或 SSH 逐次确认脚本\nhotcat serve | url | pair-code | revoke-phones | devices | status | voice-on | voice-off | task 文字 | call | hang | api (标准输入 JSON)");
            return Ok(());
        }
        _ => (),
    }
    let key = fs::read_to_string(root.join("access.key"))
        .map_err(|_| "找不到本机令牌，请先用当前用户启动热猫服务")?;
    if op == "url" {
        println!("http://{addr}/#{key}");
        return Ok(());
    }
    let client = Client {
        url: format!("http://{addr}/api"),
        key,
        http: providers::http(),
    };
    let x = match op {
        "chat" if args.len() == 1 => return client.console(),
        "chat" => return client.chat(&args[1..].join(" ")),
        "review" => return client.review(),
        "voice-on" | "voice-off" => json!({"op":"settings","value":{"voice":op=="voice-on"}}),
        "api" => serde_json::from_reader(io::stdin())?,
        _ => json!({"op":op,"text":args[1..].join(" ")}),
    };
    println!("{}", serde_json::to_string_pretty(&client.call(x)?)?);
    Ok(())
}
#[test]
fn terminal_output_cannot_hide_a_line() {
    let cleaned = printable("消息\u{1b}[2J\r\u{202e}\n下一行");
    assert!(!cleaned.contains(['\r', '\u{1b}', '\u{202e}']));
    assert!(cleaned.ends_with("\n下一行"));
}
