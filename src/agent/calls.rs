//! Decode native tool calls only. A model's prose never becomes a plan.
use super::*;
use std::collections::HashSet;

pub struct Call {
    pub id: String,
    pub name: String,
    pub args: V,
}
impl Call {
    pub(super) fn resolve(mut self, previous: Option<&V>) -> R<Self> {
        if self.name == "save_last_reply" {
            self.name = "save_file".into();
            self.args = json!({"name":field(&self.args,"name"),"content":previous.ok_or("没有可保存的上一条回复")?});
        }
        Ok(self)
    }
}
fn parse(calls: &[V], allowed: &[&str]) -> R<Vec<Call>> {
    let mut ids = HashSet::new();
    calls
        .iter()
        .map(|tool| {
            let name = field(&tool["function"], "name");
            if !allowed.contains(&name) {
                return Err("模型请求了当前未授权的功能".into());
            }
            let args: V = serde_json::from_str(field(&tool["function"], "arguments"))?;
            let id = field(tool, "id");
            if !args.is_object() || id.is_empty() || !ids.insert(id) {
                return Err("工具调用格式无效".into());
            }
            // No sibling action can rely on the outcome of a pending approval.
            if id.len() > 256 || id.chars().any(char::is_control) {
                return Err("无效的调用编号".into());
            }
            if matches!(name, "host_command" | "request_script")
                && args.as_object().unwrap().len() != 1
            {
                return Err("命令或脚本申请不能包含额外参数".into());
            }
            if name == "host_command" && (calls.len() != 1 || !args["command"].is_string()) {
                return Err("主机命令必须单独提交".into());
            }
            Ok(Call {
                id: id.into(),
                name: name.into(),
                args,
            })
        })
        .collect()
}

// Validate the whole batch before its first effect. Some compatible endpoints
// repeat irrelevant keys from a previous tool. Drop those before deduplication,
// never from commands, script requests or nested condition specifications.
pub(crate) fn prepare(raw: &[V], allowed: &[&str], tools: &[V]) -> R<Vec<Call>> {
    let mut calls = parse(raw, allowed)?;
    for call in &mut calls {
        let schema = &tools
            .iter()
            .find(|x| x["function"]["name"] == call.name)
            .ok_or("工具未开放")?["function"]["parameters"];
        let props = &schema["properties"];
        if call.name == "plan_steps" {
            if raw.len() != 1 {
                return Err("分步计划需要单独提交".into());
            }
            super::steps::validate(&call.args, &props["steps"])?;
            continue;
        }
        let object = call.args.as_object_mut().ok_or("参数应为对象")?;
        if call.name == "background"
            && object.contains_key("output_name")
            && props.get("output_name").is_none()
        {
            return Err("未开放任务输出文件".into());
        }
        if call.name.starts_with("mcp_")
            && (raw.len() != 1
                || object.keys().any(|k| props.get(k).is_none())
                || schema["required"]
                    .as_array()
                    .ok_or("缺少 MCP 定义")?
                    .iter()
                    .any(|key| !key.as_str().is_some_and(|k| object.contains_key(k))))
        {
            return Err("MCP 必须单独调用并严格匹配参数".into());
        }
        object.retain(|key, _| props.get(key).is_some());
        for (key, value) in object.iter() {
            let spec = &props[key];
            let valid = match field(spec, "type") {
                "string" => {
                    value.is_string()
                        && spec["enum"]
                            .as_array()
                            .is_none_or(|items| items.contains(value))
                }
                "integer" => value.as_i64().is_some_and(|v| {
                    v >= spec["minimum"].as_i64().unwrap_or(i64::MIN)
                        && v <= spec["maximum"].as_i64().unwrap_or(i64::MAX)
                }),
                "boolean" => value.is_boolean(),
                "object" if key == "second" => value.as_object().is_some_and(|obj| {
                    obj.len() == 3
                        && value["metric"].is_string()
                        && value["comparison"].is_string()
                        && value["threshold"].is_i64()
                }),
                _ => false,
            };
            if !valid {
                return Err("工具参数类型或范围无效".into());
            }
        }
        for key in schema["required"].as_array().ok_or("缺少工具定义")? {
            let name = key.as_str().ok_or("无效工具定义")?;
            // Older models rely on local defaults for these optional fields.
            if !object.contains_key(name)
                && !matches!(name, "title" | "output_name" | "readout" | "explicit")
                && !(name == "value"
                    && matches!(call.name.as_str(), "condition" | "device_schedule")
                    && !matches!(
                        object.get("op").and_then(V::as_str).unwrap_or_default(),
                        "volume" | "brightness"
                    ))
            {
                return Err("工具缺少必要参数".into());
            }
        }
        if matches!(call.name.as_str(), "volume" | "brightness") {
            tools::device_action(&call.name, &call.args)?.validate_value()?;
        }
    }
    Ok(calls)
}

#[test]
fn host_approval_cannot_be_batched_or_preplanned() {
    let proposed = |id| json!({"id":id,"function":{"name":"host_command","arguments":r#"{"command":"true"}"#}});
    let allowed = ["host_command", "system_info"];
    assert!(parse(&[proposed("a"), proposed("b")], &allowed).is_err());
    let query = json!({"id":"t","function":{"name":"system_info","arguments":"{}"}});
    assert!(parse(&[query, proposed("a")], &allowed).is_err());
    assert!(parse(&[proposed("a")], &[]).is_err());
}

#[test]
fn reject_incomplete_or_ambiguous_calls_before_dispatch() {
    let a = json!({"id":"a","function":{"name":"volume","arguments":"{\"value\":1}"}});
    let b = json!({"id":"b","function":{"name":"brightness","arguments":"{\"value\":10}"}});
    let allowed = ["volume", "brightness"];
    assert!(parse(&[a.clone(), a.clone()], &allowed).is_err());
    assert!(parse(&[a.clone(), b.clone()], &["volume"]).is_err());
    let batch = parse(&[a, b], &allowed).unwrap();
    assert_eq!(batch[0].args["value"], 1);
    assert_eq!(batch[1].args["value"], 10);
    use system::Action;
    let decoded = batch
        .iter()
        .map(|c| tools::device_action(&c.name, &c.args))
        .collect::<R<Vec<_>>>()
        .unwrap();
    assert_eq!(
        decoded,
        [
            Action::Volume { value: 1 },
            Action::Brightness { value: 10 }
        ]
    );
    for (value, op) in [(-1, Action::Mute), (-2, Action::Unmute)] {
        assert_eq!(
            tools::device_action("volume", &json!({"value":value})).unwrap(),
            op
        );
    }
}

#[test]
fn validate_types_before_batch_and_normalize_repeated_arguments() {
    let tools = tools::catalog(&json!({"tools":true,"volume":true}), Who::Admin, false);
    let call = |id: &str, args: V| json!({"id":id, "function":{"name":"volume","arguments":args.to_string()}});
    let first = call("a", json!({"value":12}));
    for invalid in [json!({"value":"12"}), json!({}), json!({"value":110})] {
        assert!(prepare(&[first.clone(), call("b", invalid)], &["volume"], &tools).is_err());
    }
    let ok = prepare(
        &[first, call("b", json!({"value":12,"extra":"ignored"}))],
        &["volume"],
        &tools,
    )
    .unwrap();
    assert_eq!(ok[0].args, ok[1].args);
}
