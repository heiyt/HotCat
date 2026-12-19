//! Local authority and execution semantics. Tool descriptions and model output
//! can never grant access. Unknown tools have no route.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Query,
    Write,
    Memory,
    FileChange,
    Plan,
    JobChange,
    Device,
    Script,
    Host,
    Goodbye,
}

#[derive(Clone, Copy)]
enum Access {
    Mcp,
    Planning,
    Personal,
    Voice,
    Search,
    Web,
    Terminal,
    Script,
    Host,
    Read,
    Create,
    Edit,
    Device,
}

#[derive(Clone, Copy)]
enum Scope {
    Conversation,
    Background,
    Scheduled,
}

#[derive(Clone, Copy)]
pub(crate) struct Spec {
    pub effect: Effect,
    access: Access,
    scope: Scope,
}

impl Spec {
    pub fn short_mutation(self) -> bool {
        use Effect::*;
        matches!(self.effect, Write | Memory | FileChange | Plan | JobChange)
    }

    pub fn job(self, scheduled: bool) -> bool {
        match self.scope {
            Scope::Conversation => false,
            Scope::Background => !scheduled,
            Scope::Scheduled => true,
        }
    }

    pub fn permitted(self, c: &V, who: Who, voice: bool) -> bool {
        use permissions::*;
        match self.access {
            Access::Voice => voice,
            Access::Search => search(c, who, voice),
            _ if !who.personal() || c["tools"] != true => false,
            Access::Personal => true,
            Access::Planning => who == Who::Admin && !voice,
            Access::Mcp => crate::mcp::enabled(c, who, voice),
            Access::Host => host(c, who),
            Access::Script => script(c, who),
            Access::Read => workspace_input(c, who),
            Access::Create => create(c, who),
            Access::Edit => who == Who::Admin && create(c, who) && c["edit"] == true,
            Access::Device => c["volume"] == true,
            Access::Terminal => c["terminal"] == true,
            Access::Web => c["web"] == true,
        }
    }
}

pub(crate) fn lookup(name: &str) -> Option<Spec> {
    use Effect::*;
    use Scope::*;
    let (effect, access, scope) = match name {
        n if n.starts_with("mcp_") => (Query, Access::Mcp, Conversation),
        "plan_steps" => (Query, Access::Planning, Conversation),
        "goodbye" => (Goodbye, Access::Voice, Conversation),
        "search" => (Query, Access::Search, Scheduled),
        "read_page" => (Query, Access::Web, Scheduled),
        "system_info" | "telemetry" => (Query, Access::Personal, Scheduled),
        "terminal_query" => (Query, Access::Terminal, Scheduled),
        "host_command" => (Host, Access::Host, Conversation),
        "request_script" => (Script, Access::Script, Conversation),
        "script_status" => (Query, Access::Script, Conversation),
        "list_files" | "read_file" => (Query, Access::Read, Background),
        "save_file" => (Write, Access::Create, Background),
        "save_last_reply" => (Write, Access::Create, Conversation),
        "update_file" => (Write, Access::Edit, Conversation),
        "rename_file" | "trash_file" => (FileChange, Access::Edit, Conversation),
        "volume" | "brightness" => (Device, Access::Device, Conversation),
        "remember" | "correct_memory" => (Memory, Access::Personal, Conversation),
        "background" | "remind" | "schedule" | "condition" | "device_schedule" => {
            (Plan, Access::Personal, Conversation)
        }
        "jobs" | "job_history" => (Query, Access::Personal, Conversation),
        "cancel" | "pause_job" | "resume_job" => (JobChange, Access::Personal, Conversation),
        _ => return None,
    };
    Some(Spec {
        effect,
        access,
        scope,
    })
}

// Transport-neutral definition. Keep provider-specific keys at the export boundary.
// Access and job scope are always assigned by local policy, never by a remote schema.
pub(crate) struct Definition {
    pub name: &'static str,
    pub description: String,
    pub input_schema: V,
}

impl Definition {
    pub fn new(name: &'static str, description: &str, keys: &[(&str, &str)]) -> Self {
        let mut properties = json!({});
        let mut required = vec![];
        for (key, ty) in keys {
            properties[key] = json!({"type":ty});
            required.push(key);
        }
        Self {
            name,
            description: description.into(),
            input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        }
    }
}

pub(super) fn export(defs: Vec<Definition>, c: &V, who: Who, voice: bool) -> Vec<V> {
    defs.into_iter().filter(|d| permissions::permitted(c, who, voice, d.name))
        .map(|d| json!({"type":"function","function":{"name":d.name,"description":d.description,"parameters":d.input_schema}}))
        .collect()
}
