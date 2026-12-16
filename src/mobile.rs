//! Single-use pairing for the HTTPS endpoint. The desktop token stays on the host.
use super::*;
use ring::digest::{digest, SHA256};
const LIFE: i64 = 30 * 24 * 3600;
const COOKIE: &str = "__Host-hotcat";
struct Code {
    value: String,
    expires: i64,
    attempts: u8,
}
#[derive(Default)]
pub struct Pairing(Option<Code>);
fn random(size: usize) -> R<String> {
    let mut bytes = vec![0u8; size];
    getrandom::getrandom(&mut bytes).map_err(|_| "随机数不可用")?;
    Ok(bytes.iter().map(|x| format!("{x:02x}")).collect())
}
fn hash(key: &str) -> Vec<u8> {
    digest(&SHA256, key.as_bytes()).as_ref().to_vec()
}
impl Pairing {
    pub fn issue(&mut self, now: i64) -> R<V> {
        let value = random(8)?;
        self.0 = Some(Code {
            value: value.clone(),
            expires: now + 600,
            attempts: 8,
        });
        Ok(json!({"code":value,"expires":now+600}))
    }
    fn accept(&mut self, code: &str, now: i64) -> bool {
        let Some(c) = self.0.as_mut() else {
            return false;
        };
        if c.expires <= now || c.attempts == 0 {
            return false;
        }
        c.attempts -= 1;
        if !c.value.eq_ignore_ascii_case(code.trim()) {
            return false;
        }
        self.0 = None;
        true
    }
}
fn cookie(value: &str, age: i64) -> String {
    format!("{COOKIE}={value}; Path=/; Max-Age={age}; HttpOnly; Secure; SameSite=Strict")
}
pub fn authorize(
    store: &db::Store,
    pair: &mut Pairing,
    cookies: &str,
    input: &V,
    now: i64,
) -> R<Option<String>> {
    let op = field(input, "op");
    if op == "pair" && pair.accept(field(input, "code"), now) {
        let key = random(32)?;
        store
            .0
            .execute("DELETE FROM mobile WHERE expires<=?", [now])?;
        store.0.execute(
            "INSERT INTO mobile VALUES(?,?)",
            rusqlite::params![hash(&key), now + LIFE],
        )?;
        return Ok(Some(cookie(&key, LIFE)));
    }
    let key = cookies
        .split(';')
        .filter_map(|v| v.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, v)| v)
        .unwrap_or("");
    if key.len() != 64
        || !store.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM mobile WHERE hash=? AND expires>?)",
            rusqlite::params![hash(key), now],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err("请重新配对".into());
    }
    if op == "logout" {
        store
            .0
            .execute("DELETE FROM mobile WHERE hash=?", [hash(key)])?;
        return Ok(Some(cookie("", 0)));
    }
    if matches!(op, "pair" | "pair-code" | "revoke-phones") {
        return Err("仅本机可操作".into());
    }
    Ok(None)
}
#[test]
fn mobile_sessions() -> R<()> {
    let store = db::Store::open(":memory:".as_ref())?;
    let mut pair = Pairing::default();
    let key = pair.issue(5)?;
    assert!(!pair.accept(field(&key, "code"), 605));
    let key = pair.issue(8)?;
    let login = json!({"op":"pair","code":key["code"]});
    let cookie = authorize(&store, &mut pair, "", &login, 9)?.unwrap();
    assert!(cookie.contains("HttpOnly; Secure; SameSite=Strict"));
    assert!(authorize(&store, &mut pair, "", &login, 10).is_err());
    let state = json!({"op":"state"});
    assert!(authorize(&store, &mut pair, &cookie, &state, 11)?.is_none());
    assert!(authorize(&store, &mut pair, &cookie, &state, 9 + LIFE).is_err());
    assert!(authorize(&store, &mut pair, &cookie, &json!({"op":"pair-code"}), 12).is_err());
    authorize(&store, &mut pair, &cookie, &json!({"op":"logout"}), 13)?;
    assert!(authorize(&store, &mut pair, &cookie, &state, 14).is_err());
    let k = pair.issue(50)?;
    for _ in 0..8 {
        assert!(!pair.accept("wrong", 50));
    }
    assert!(!pair.accept(field(&k, "code"), 51));
    Ok(())
}
