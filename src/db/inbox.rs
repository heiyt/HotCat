//! One unread entry per job and outcome. Replacing its token prevents a stale
//! browser from acknowledging a newer occurrence. No audio replay on restart.
use super::*;

pub(super) fn initialize(c: &Connection) -> R<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS task_inbox(
            job INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            kind TEXT NOT NULL, body TEXT NOT NULL, at INTEGER NOT NULL,
            token TEXT NOT NULL UNIQUE, hits INTEGER NOT NULL,
            PRIMARY KEY(job,kind));
         CREATE INDEX IF NOT EXISTS inbox_at ON task_inbox(at);
         ",
    )?;
    Ok(())
}

pub(super) fn record(c: &Connection, id: i64, kind: &str, body: &str) -> R<()> {
    c.execute(
        "INSERT INTO task_inbox(job,kind,body,at,token,hits)
        VALUES(?,?,substr(?,1,300),unixepoch(),lower(hex(randomblob(16))),1)
        ON CONFLICT(job,kind) DO UPDATE SET body=excluded.body,at=excluded.at,
            token=excluded.token,hits=hits+1",
        params![id, kind, body],
    )?;
    Ok(())
}

impl Store {
    pub fn inbox(&self) -> R<Vec<V>> {
        self.list(
            "SELECT json_object('kind',kind,'text',body,'at',at,'token',token,'count',hits)
            FROM task_inbox ORDER BY at DESC,rowid DESC LIMIT 20",
        )
    }
    pub fn ack_notice(&self, token: &str) -> R<()> {
        if self
            .0
            .execute("DELETE FROM task_inbox WHERE token=?", [token])?
            != 1
        {
            return Err("通知已更新或已读，请刷新后查看".into());
        }
        Ok(())
    }
}

#[test]
fn restart_merge_and_stale_ack() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    let t = now() + 600;
    let id = d.job("提醒", "休息", t, 60)?;
    d.due(t)?;
    let first = d.inbox()?.remove(0);
    jobs::initialize(&d.0)?;
    assert_eq!(d.inbox()?, std::slice::from_ref(&first));
    d.due(t + 60)?;
    assert!(d.ack_notice(field(&first, "token")).is_err());
    let latest = d.inbox()?.remove(0);
    assert_eq!(latest["count"], 2);
    d.ack_notice(field(&latest, "token"))?;
    assert!(d.inbox()?.is_empty());
    d.due(t + 120)?;
    d.0.execute("DELETE FROM jobs WHERE id=?", [id])?;
    assert!(d.inbox()?.is_empty());
    Ok(())
}

#[test]
fn failed_notice_rolls_back_due() -> R<()> {
    let d = Store::open(":memory:".as_ref())?;
    let t = now() + 60;
    d.job("提醒", "休息", t, 0)?;
    d.0.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON task_inbox BEGIN SELECT RAISE(ABORT,'test'); END;",
    )?;
    assert!(d.due(t).is_err());
    d.0.execute_batch("DROP TRIGGER fail;")?;
    assert_eq!(d.due(t)?, ["休息"]);
    Ok(())
}
