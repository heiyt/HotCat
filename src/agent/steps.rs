//! Optional foreground plan. Steps name capabilities, never executable
//! arguments. Re-check both the tool offer and live rights for every call.
use super::*;

const SAFE: &[&str] = &[
    "system_info",
    "terminal_query",
    "telemetry",
    "jobs",
    "save_file",
];

pub(super) fn expose(catalog: &mut Vec<V>, cfg: &V, who: Who, voice: bool) {
    let rounds = cfg["turn_steps"].as_u64().unwrap_or(6);
    if rounds < 4 || !tools::permissions::permitted(cfg, who, voice, "plan_steps") {
        return;
    }
    let names = catalog
        .iter()
        .map(|v| field(&v["function"], "name"))
        .filter(|n| SAFE.contains(n))
        .collect::<Vec<_>>();
    if names.len() < 2 {
        return;
    }
    catalog.push(json!({
        "type":"function",
        "function":{
            "name":"plan_steps",
            "description":"主人要求当场分步查询、汇总或根据查询保存时，可先单独列出依赖顺序。每项只能用一次，save_file 仅限明确要求保存且必须最后。计划本身不执行操作，之后一次只调用当前一步，收到成功回执才继续。",
            "parameters":{"type":"object","additionalProperties":false,"required":["steps"],
                "properties":{"steps":{"type":"array","items":{"type":"string","enum":names},
                    "minItems":2,"maxItems":(rounds-2).min(4)}}}
        }
    }));
}

pub(super) fn validate(args: &V, schema: &V) -> R<Vec<String>> {
    let steps = args["steps"].as_array().ok_or("缺少步骤")?;
    let max = schema["maxItems"].as_u64().unwrap_or(0) as usize;
    let choices = schema["items"]["enum"].as_array().ok_or("缺少计划工具")?;
    if !(2..=max).contains(&steps.len()) || args.as_object().is_none_or(|m| m.len() != 1) {
        return Err("步骤数量超出本轮预算".into());
    }
    let mut names = Vec::new();
    for (pos, item) in steps.iter().enumerate() {
        let name = item.as_str().ok_or("计划步骤应为工具名")?;
        if !SAFE.contains(&name)
            || !choices.contains(item)
            || steps[..pos].contains(item)
            || (name == "save_file" && pos + 1 != steps.len())
        {
            return Err("计划含重复、越权或次序不正确的步骤".into());
        }
        names.push(name.to_owned());
    }
    Ok(names)
}
#[derive(Default)]
pub(super) struct Sequence {
    steps: Vec<String>,
    done: usize,
    failed: bool,
}
impl Sequence {
    pub fn active(&self) -> bool {
        !self.steps.is_empty()
    }
    pub fn allows(&self, name: &str) -> bool {
        !self.active() || (!self.failed && self.steps.get(self.done).is_some_and(|n| n == name))
    }
    fn observe(&mut self, name: &str, ok: bool) {
        if self.active() && name != "plan_steps" {
            if ok && self.allows(name) {
                self.done += 1;
            } else {
                self.failed = true;
            }
        }
    }
}
fn label(tool: &str) -> &'static str {
    match tool {
        "system_info" => "查询系统状态",
        "terminal_query" => "查询终端信息",
        "telemetry" => "查询遥测",
        "jobs" => "查询任务",
        "save_file" => "保存文件",
        _ => "未知步骤",
    }
}
impl Planner {
    pub fn begin_steps(&mut self, args: &V) -> R<String> {
        if self.attempts != 1 || self.sequence.active() {
            return Err("计划只能是本轮第一项".into());
        }
        let schema = json!({"items":{"enum":SAFE},"maxItems":(self.rounds-2).min(4)});
        let steps = validate(args, &schema)?;
        let result = json!({"planned":steps,"executed":0,"next":steps[0]}).to_string();
        self.sequence.steps = steps;
        Ok(result)
    }
    pub fn feedback(&mut self, name: &str, ok: bool) {
        self.sequence.observe(name, ok);
    }
    pub fn sequence_message(&self) -> String {
        let p = &self.sequence;
        if !p.active() {
            return String::new();
        }
        let next = match p.steps.get(p.done) {
            Some(name) if p.failed => {
                format!("{}失败，停止后续步骤，只说明已核实的结果。", label(name))
            }
            Some(name) => {
                format!("下一步只调用 {name}。参数只能基于用户要求和真实结果，信息不足就停止。")
            }
            None => "已取得全部执行回执。现在汇总实际结果。".into(),
        };
        format!(" 本轮分步计划已完成 {}/{}。{next}", p.done, p.steps.len())
    }
    pub fn progress(&self) -> Option<(usize, usize)> {
        let p = &self.sequence;
        p.active().then_some((p.done, p.steps.len()))
    }
    pub fn incomplete(&self) -> Option<(bool, String)> {
        let p = &self.sequence;
        let name = p.steps.get(p.done)?;
        let what = if p.failed {
            "未成功"
        } else {
            "尚未执行"
        };
        let remaining = p.steps[p.done + 1..]
            .iter()
            .map(|n| label(n))
            .collect::<Vec<_>>()
            .join("、");
        let rest = if remaining.is_empty() {
            String::new()
        } else {
            format!("后续的{remaining}未执行。")
        };
        Some((
            p.done > 0,
            format!(
                "计划已完成 {}/{} 步。{}{}。{rest}",
                p.done,
                p.steps.len(),
                label(name),
                what
            ),
        ))
    }
}

#[test]
fn stages_only_advance_on_actual_success() {
    let valid = json!({"steps":["system_info","save_file"]});
    let schema = json!({"items":{"enum":SAFE},"maxItems":3});
    for steps in [
        json!(["system_info", "system_info"]),
        json!(["save_file", "jobs"]),
        json!(["jobs", "host_command"]),
        json!(["jobs"]),
    ] {
        assert!(validate(&json!({"steps":steps}), &schema).is_err());
    }
    let mut p = Planner::default();
    p.admit(0, "plan_steps", &valid, &[]).unwrap();
    p.begin_steps(&valid).unwrap();
    assert!(!p.allows("save_file"));
    p.feedback("system_info", false);
    assert!(!p.allows("save_file"));
    assert!(p.incomplete().unwrap().1.contains("保存文件未执行"));
}
