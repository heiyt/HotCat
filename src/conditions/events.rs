//! Edge detection, never interpret the initial state or a restart as an event.
use crate::{workspace, App, R};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    BoardOffline,
    BoardOnline,
    FileAdded,
}
impl Event {
    pub fn description(self) -> &'static str {
        match self {
            Self::BoardOffline => "控制板已掉线",
            Self::BoardOnline => "控制板已恢复连接",
            Self::FileAdded => "工作区有新增文件",
        }
    }
}

#[derive(Default)]
pub struct Watcher {
    board: Option<bool>,
    files: Option<HashSet<String>>,
    armed: HashSet<(i64, i64)>,
}

impl Watcher {
    // Compare a single snapshot across all rules. Never persist filenames or
    // include them in task input. A batch of new files counts as one event.
    fn changes(&mut self, board: Option<bool>, files: Option<HashSet<String>>) -> Vec<Event> {
        let mut changes = Vec::new();
        match (self.board, board) {
            (Some(true), Some(false)) => changes.push(Event::BoardOffline),
            (Some(false), Some(true)) => changes.push(Event::BoardOnline),
            _ => (),
        }
        if let (Some(old), Some(new)) = (&self.files, &files) {
            if !new.is_subset(old) {
                changes.push(Event::FileAdded);
            }
        }
        self.board = board;
        self.files = files;
        changes
    }

    pub fn poll(&mut self, app: &App) -> R<Vec<String>> {
        let rules = app.db().event_rules()?;
        if rules.is_empty() {
            *self = Self::default();
            return Ok(vec![]);
        }
        let board = app.live.lock().unwrap().board_online;
        let watch_files = rules.iter().any(|(_, _, event)| *event == Event::FileAdded);
        let files = if watch_files && app.db().setting()?["files"] == true {
            let _guard = app.file_lock.lock().unwrap();
            match workspace::catalog(&app.files) {
                Ok(entries) => Some(
                    entries
                        .into_iter()
                        .filter_map(|e| e["name"].as_str().map(String::from))
                        .collect(),
                ),
                Err(e) => {
                    // Only reset the file baseline. A board edge cannot be replayed.
                    app.error(format!("工作区事件采集失败 · {e}"));
                    None
                }
            }
        } else {
            None
        };
        let changes = self.changes(board, files);
        let previous = std::mem::replace(
            &mut self.armed,
            rules.iter().map(|&(id, rev, _)| (id, rev)).collect(),
        );
        let mut notices = vec![];
        for (id, rev, event) in rules {
            if previous.contains(&(id, rev)) && changes.contains(&event) {
                if let Some(line) = app.db().fire_event(id, rev, event)? {
                    // A notification updates its own revision. Keep it armed for
                    // a different file arriving on the very next tick.
                    self.armed.insert((id, rev + 1));
                    notices.push(line);
                }
            }
        }
        Ok(notices)
    }
}

#[test]
fn initial_connection_and_existing_files_are_not_events() {
    use Event::*;
    let mut w = Watcher::default();
    let snapshot = |names: &[&str]| Some(names.iter().map(|s| s.to_string()).collect());
    assert!(w.changes(Some(true), snapshot(&["a"])).is_empty());
    assert_eq!(
        w.changes(Some(false), snapshot(&["a", "b", "c"])),
        [BoardOffline, FileAdded]
    );
    assert!(w.changes(Some(false), snapshot(&["a"])).is_empty());
    assert_eq!(w.changes(Some(true), None), [BoardOnline]);
    assert!(w.changes(None, None).is_empty());
    assert!(w.changes(Some(false), snapshot(&["new"])).is_empty());
}

#[test]
fn missing_workspace_does_not_swallow_board_edges() -> R<()> {
    use crate::{conditions::Rule, db, workspace::test_root};
    let root = test_root("event-sources");
    let files = root.join("files");
    let db = db::Store::open(":memory:".as_ref())?;
    db.patch(&serde_json::json!({"files":true}))?;
    for event in [Event::BoardOffline, Event::FileAdded] {
        db.create_plan(
            &db::Plan {
                kind: "条件触发".into(),
                text: event.description().into(),
                rule: Rule::Event { event },
                ..Default::default()
            },
            0,
            "text",
        )?;
    }
    let app = App::new(db, files.clone(), std::sync::mpsc::sync_channel(1).0);
    let mut w = Watcher::default();
    app.live.lock().unwrap().board_online = Some(true);
    assert!(w.poll(&app)?.is_empty());
    assert!(app.live.lock().unwrap().error.contains("工作区"));
    app.live.lock().unwrap().board_online = Some(false);
    let notices = w.poll(&app)?;
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains(Event::BoardOffline.description()));
    std::fs::create_dir(&files)?;
    std::fs::write(files.join("old"), "old")?;
    assert!(w.poll(&app)?.is_empty());
    std::fs::write(files.join("new"), "new")?;
    assert_eq!(w.poll(&app)?.len(), 1);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
