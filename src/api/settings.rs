//! Apply only changes that need lifecycle transitions. Called under dispatch.
use super::*;

pub(super) fn apply(app: &App, before: &V, after: &V) {
    let changed = |keys: &[&str]| keys.iter().any(|k| before[*k] != after[*k]);
    if changed(&[
        "chat_url",
        "chat_key",
        "model",
        "daily_url",
        "daily_key",
        "daily_model",
        "astra_high",
        "model_fallback",
    ]) {
        app.model.reset_routes();
    }
    if changed(&[
        "persona",
        "name",
        "tone_continuity",
        "identity",
        "engine",
        "print",
        "reply_style",
    ]) {
        app.emit(Event::ForgetTone);
    }
    if changed(&["serial"]) {
        app.board.configure(field(after, "serial"));
    }
    let classic = after["engine"] == "classic";
    let identity = changed(&["identity", "print", "voice", "engine"]);
    let common = changed(&["tools", "scripts", "files"]);
    app.access.revoke(
        common || changed(&["host_review"]),
        common || changed(&["script_mode"]),
        identity || changed(&["voice_create", "voice_read"]),
    );
    if identity
        || changed(&["wake", "idle", "save_guest_voice"])
        || (classic && changed(&["pause", "asr", "asr_key", "asr_url", "asr_model"]))
        || (!classic && changed(&["seed_key", "seed_voice"]))
    {
        app.invalidate_capture();
        if before["voice"] == true && after["voice"] != true {
            app.voice.interrupt_device();
        }
    }
    if changed(&[
        "notify",
        "voice",
        "engine",
        "tts_key",
        "quiet_start",
        "quiet_end",
    ]) {
        let permitted = behavior::may_notify(&app.db(), after).unwrap_or_else(|e| {
            app.error(e);
            false
        });
        if !permitted && app.behavior.clear() {
            // Never cancel a text reply just to stop a pending announcement.
            app.stop_voice();
        }
    }
}
