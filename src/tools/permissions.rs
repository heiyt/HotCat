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
    registry::lookup(name).is_some_and(|spec| spec.permitted(c, who, voice))
}

pub(crate) fn job_tool(name: &str, scheduled: bool) -> bool {
    registry::lookup(name).is_some_and(|spec| spec.job(scheduled))
}
