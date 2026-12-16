//! The same authority applies to direct tools and indirect access via a script.
use super::*;

pub fn create(c: &V, who: Who) -> bool {
    c["tools"] == true
        && c["files"] == true
        && (who == Who::Admin || (who == Who::Owner && c["voice_create"] == true))
}
pub fn workspace_input(c: &V, who: Who) -> bool {
    create(c, who) && (who == Who::Admin || c["voice_read"] == true)
}
pub fn script(c: &V, who: Who) -> bool {
    create(c, who) && c["scripts"] == true
}
pub fn host(c: &V, who: Who) -> bool {
    who.personal()
        && c["tools"] == true
        && c["host_review"] == true
        && c["scripts"] == true
        && c["files"] == true
}
pub fn search(c: &V, who: Who, voice: bool) -> bool {
    c["tools"] == true
        && c["web"] == true
        && (who.personal() || (voice && c["guest_search"] == true))
}
pub fn permitted(c: &V, who: Who, voice: bool, name: &str) -> bool {
    match name {
        "goodbye" => voice,
        "search" => search(c, who, voice),
        _ if !who.personal() || c["tools"] != true => false,
        "host_command" => host(c, who),
        "request_script" | "script_status" => script(c, who),
        "list_files" | "read_file" => workspace_input(c, who),
        "save_file" | "save_last_reply" => create(c, who),
        "update_file" | "rename_file" | "trash_file" => {
            who == Who::Admin && create(c, who) && c["edit"] == true
        }
        "volume" | "brightness" => c["volume"] == true,
        "terminal_query" => c["terminal"] == true,
        "read_page" => c["web"] == true,
        "remember" | "correct_memory" | "system_info" | "telemetry" | "background" | "remind"
        | "schedule" | "condition" | "device_schedule" | "jobs" | "cancel" | "pause_job"
        | "resume_job" | "job_history" => true,
        _ => false,
    }
}
