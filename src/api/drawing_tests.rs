//! Local SSE provider at the same boundary as a completed microphone transcript.
use super::*;

#[test]
fn echo_cannot_pass_as_a_generated_file() -> R<()> {
    let f = script_fixture()?;
    submit(&f, "画第二张")?;
    let echo = json!({"content":"[chat]draw.py · 已生成附件。"});
    answer(&f, echo.clone())?;
    let retry = answer(&f, echo)?;
    assert!(retry["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| matches!(
            field(&tool["function"], "name"),
            "request_script" | "save_file"
        )));
    let line = done(&f)?;
    assert!(line.get("files").is_none());
    assert_eq!(
        f.app.voice.queued_text(),
        "本轮没有生成新附件，请再试一次。"
    );
    assert_eq!(line["content"], f.app.voice.queued_text());
    assert!(f.app.db().recent_tools(10)?.is_empty());
    Ok(())
}
#[test]
#[ignore = "Requires the ARM64 Bubblewrap sandbox and Pillow. Run with --include-ignored on the board."]
fn consecutive_owner_drawings_survive_echo_collision_and_repeated_pixels() -> R<()> {
    let mut f = script_fixture()?;
    let root = workspace::test_root("voice-images");
    Arc::get_mut(&mut f.app).unwrap().files = root.clone();
    let mut hashes = Vec::new();
    for (i, color) in ["red", "blue", "red"].into_iter().enumerate() {
        submit(&f, if i == 0 { "画红色" } else { "再画一张" })?;
        if i == 1 {
            let first = answer(&f, json!({"content":"[chat]draw0.py · 已生成附件"}))?;
            let turns = &first["messages"].as_array().unwrap()[1..];
            assert_eq!(turns.len(), 3);
            assert_eq!(turns[1]["content"], "画好啦。");
            assert!(!turns
                .iter()
                .any(|m| field(m, "content").contains("已生成附件")));
            assert!(f.app.voice.queued_text().is_empty());
        }
        let name = format!("draw{i}.py");
        let source =
            format!("from PIL import Image\nImage.new('RGB',(40,40),'{color}').save('pic.png')\n");
        answer(&f, call("save_file", json!({"name":name,"content":source})))?;
        answer(&f, call("request_script", json!({"name":name})))?;
        let final_req = answer(&f, json!({"content":"画好啦。"}))?;
        let receipt: V = serde_json::from_str(field(
            final_req["messages"].as_array().unwrap().last().unwrap(),
            "content",
        ))?;
        assert_eq!(receipt["ok"], true, "{receipt}");
        assert_eq!(receipt["files"].as_array().unwrap().len(), 1);
        let line = done(&f)?;
        assert_eq!(line["files"].as_array().unwrap().len(), 2);
        let file = &line["files"][0];
        assert_eq!(file["name"], ["pic.png", "pic-2.png", "pic-3.png"][i]);
        assert_eq!(line["files"][1]["name"], name);
        assert_eq!(file, &receipt["files"][0]);
        let preview = request(
            &f.app,
            json!({"op":"file_preview","name":file["name"],"sha256":file["sha256"]}),
        )?;
        assert_eq!(preview["mime"], "image/png");
        hashes.push(file["sha256"].clone());
        assert_eq!(f.app.voice.queued_text(), "画好啦。");
        assert_eq!(
            state(&f.app)?["messages"].as_array().unwrap().len(),
            2 * (i + 1)
        );
    }
    assert_ne!(hashes[0], hashes[1]);
    assert_eq!(hashes[0], hashes[2]);
    fs::remove_dir_all(root)?;
    Ok(())
}
