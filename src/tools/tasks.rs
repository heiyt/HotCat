//! The model chooses a tool. Dates, authorization and persistence stay local.
use super::*;
use db::Plan;

pub(super) fn catalog(can_create: bool, control: bool) -> Vec<Definition> {
    let id = &[("id", "string")];
    let mut parameters = vec![("title", "string"), ("text", "string")];
    let mut description=String::from("自主判断耗时，复杂调研、多步查询整理、长篇报告和明确要求后台的工作应先入队，无需用户说后台。简单问答、单次查询和定时任务不用。text 只写完整独立的工作指令。");
    if can_create {
        parameters.push(("output_name", "string"));
        description.push_str("用户要求生成文件或本地保存成果时，output_name 填文件名（如调研报告.md），系统将自动保存最终正文，不要再安排保存。其他情况填空字符串。");
    }
    let actions = if control {
        "status 查询状态、volume 音量 0 到 80（最低非零用 1）、mute 静音、unmute 取消静音、brightness 亮度 10 到 100"
    } else {
        "status 查询状态。未开启设备控制权限"
    };
    let policy = format!(
        "仅按用户明确指定的动作和数值安排。op 支持 {actions}。无参数时 value 填 0。不支持脚本。"
    );
    let mut catalog=vec![
        tool("condition", &format!("指标可选持续秒数 hold，可加第二组指标 second，any 为 true 表示任一满足，默认同时满足。事件只支持单条件。指标 metric 选 cpu 温度℃、memory 内存占用%、watts 整机功率W、milliamps 电流mA，comparison 为 gte 达到或 lte 降到，threshold 为整数。事件 metric 选 board_offline 控制板掉线、board_online 恢复连接、file_added 工作区新增文件，此时 comparison 填 event，threshold 填 0。op 选 notify 仅提醒、model 运行只读模型任务或指定系统动作。只有明确要求分析整理才用 model，重复触发可能计费，不读取文件名或内容。text 为提醒或独立任务指令。{policy}"),
            &[("title","string"),("text","string"),("metric","string"),("comparison","string"),("threshold","integer"),("op","string"),("value","integer")]),
        tool("device_schedule",&format!("定时运行系统动作。when 为设备本地 YYYY-MM-DD HH:MM 或 +秒数，period 单次0否则周期秒数。{policy}"), &[("title","string"),("text","string"),("when","string"),("period","integer"),("op","string"),("value","integer")]),
        tool("background",&description,&parameters),
        tool("remind","只到点提醒，不执行工作。delay 为相对当前输入的秒数，period 为重复秒数，单次为0。",&[("title","string"),("text","string"),("delay","integer"),("period","integer")]),
        tool("schedule","按设备本地时间创建任务。kind 只能是 定时执行 或 提醒。when 为 YYYY-MM-DD HH:MM 或相对时间如 +600。period 为重复秒数，单次0。定时执行可搜索、写作、查询设备，不能改系统或文件。仅用户明确要求朗读结果时 readout 为 true。",&[("title","string"),("kind","string"),("text","string"),("when","string"),("period","integer"),("readout","boolean")]),
        tool("jobs","列出任务标题、内部 id 和进度。id 仅用于调用工具，禁止向用户展示",&[]),
        tool("job_history","按内部 id查看最近执行步骤和结果",id),
        tool("pause_job","暂停指定内部 id的待触发任务",id),
        tool("resume_job","恢复指定内部 id的暂停任务",id),
        tool("cancel","取消指定内部 id的提醒或任务，停止后续步骤",id),
    ];
    for tool in &mut catalog[..2] {
        let mut ops = vec!["status"];
        if tool.name == "condition" {
            ops.extend(["notify", "model"]);
        }
        if control {
            ops.extend(["volume", "mute", "unmute", "brightness"]);
        }
        tool.input_schema["properties"]["op"]["enum"] = json!(ops);
    }
    let p = &mut catalog[0].input_schema["properties"];
    p["hold"] = json!({"type":"integer","minimum":0,"maximum":86400});
    p["any"] = json!({"type":"boolean"});
    p["second"] = json!({"type":"object","properties":{"metric":{"type":"string"},"comparison":{"type":"string"},"threshold":{"type":"integer"}},"required":["metric","comparison","threshold"],"additionalProperties":false});
    catalog
}

pub(super) fn execute(a: &App, voice: bool, name: &str, x: &V, start: i64, chat: i64) -> R<String> {
    let num = |k: &str| x[k].as_i64().ok_or_else(|| format!("需要整数参数 {k}"));
    let d = a.db();
    let task_id = || -> R<i64> {
        d.resolve_job(field(x, "id"))?
            .ok_or_else(|| "任务不存在，请重新查询".into())
    };
    let mut plan = Plan {
        title: field(x, "title").chars().take(48).collect(),
        text: field(x, "text").trim().into(),
        ..Default::default()
    };
    match name {
        "jobs" => {
            let mut list = d.jobs()?;
            list.sort_by_key(|j| {
                !matches!(
                    field(j, "status"),
                    "等待中" | "执行中" | "取消中" | "应用中" | "已暂停" | "待核实"
                )
            });
            list.truncate(25);
            for j in &mut list {
                if let Some(row) = j.as_object_mut() {
                    row.remove("files");
                }
                for key in ["text", "title", "detail"] {
                    j[key] = json!(field(j, key).chars().take(100).collect::<String>());
                }
                if let Some(due) = j["due"].as_i64().filter(|&t| t > 0) {
                    j["local_time"] = json!(d.local_time(due)?);
                }
            }
            return Ok(V::Array(list).to_string());
        }
        "job_history" => {
            let mut events = d.job_events(task_id()?)?;
            events.truncate(8);
            for v in &mut events {
                v["detail"] = json!(field(v, "detail").chars().take(700).collect::<String>());
            }
            return Ok(V::Array(events).to_string());
        }
        "pause_job" | "resume_job" | "cancel" => {
            let id = task_id()?;
            if name == "cancel" {
                d.cancel_job(id, None)?;
            } else {
                d.switch_plan(id, None, name == "resume_job")?;
            }
            return Ok(format!("《{}》操作成功", d.job_title(id)?));
        }
        "background" => {
            plan.kind = "后台任务".into();
            plan.output_name = field(x, "output_name").trim().to_owned();
        }
        "condition" | "device_schedule" => {
            if name == "condition" {
                plan.kind = "条件触发".into();
                let combined =
                    x.get("second").is_some() || x.get("hold").is_some() || x.get("any").is_some();
                plan.rule = if x["comparison"] == "event" {
                    if combined {
                        return Err("事件不支持组合或持续时间".into());
                    }
                    serde_json::from_value(json!({"event": x["metric"]}))?
                } else if combined {
                    serde_json::from_value(
                        json!({"metric":x["metric"],"comparison":x["comparison"],
                    "second":x["second"],"any":x.get("any").cloned().unwrap_or(json!(false)),"hold":x.get("hold").cloned().unwrap_or(json!(0))}),
                    )?
                } else {
                    serde_json::from_value(
                        json!({"metric":x["metric"],"comparison":x["comparison"]}),
                    )?
                };
                plan.threshold = num("threshold")?;
            } else {
                plan.kind = "定时执行".into();
                plan.due = d.parse_start(field(x, "when"), start)?;
                plan.period = num("period")?;
            }
            let op = field(x, "op");
            if name == "condition" && op == "model" {
                plan.run_model = true;
            } else if name != "condition" || op != "notify" {
                let mut action = json!({"op":op});
                if matches!(op, "volume" | "brightness") {
                    action["value"] = json!(num("value")?);
                }
                plan.device = Some(serde_json::from_value(action)?);
                plan.readout = op == "status";
            }
        }
        "remind" => {
            plan.kind = "提醒".into();
            plan.due = d.parse_start(&format!("+{}", num("delay")?), start)?;
            plan.period = num("period")?;
        }
        "schedule" => {
            let kind = field(x, "kind");
            if !matches!(kind, "提醒" | "定时执行") {
                return Err("类型应为提醒或定时执行".into());
            }
            plan.kind = kind.into();
            plan.due = d.parse_start(field(x, "when"), start)?;
            plan.period = num("period")?;
            plan.readout = kind == "定时执行" && x["readout"] == true;
        }
        _ => return Err("未知任务操作".into()),
    }
    if chat != d.active()? {
        return Err("原聊天已切换，未创建任务".into());
    }
    let at = if plan.due > 0 {
        d.local_time(plan.due)?
    } else if plan.kind == "条件触发" {
        "满足条件时".into()
    } else {
        "立即".into()
    };
    let id = d.create_plan(&plan, chat, if voice { "voice" } else { "text" })?;
    Ok(json!({"run_model":plan.run_model,"device":plan.device,"rule":plan.rule,"output_name":plan.output_name,"title":d.job_title(id)?,"kind":plan.kind,"time":at,"period_seconds":plan.period,"readout":plan.readout,"threshold":plan.threshold}).to_string())
}
