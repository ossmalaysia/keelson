//! Read-only invalidation hints for open screens. The cursor's anchor checks
//! that it still names the same row after a restore or replacement.
use crate::{access, auth::{self, Actor}, db::{Db, DbErr, OptionalExtension}, params, ApiErr};
use pbkdf2::hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::sync::OnceLock;

// Work through a large backlog in bounded pages without skipping any rows.
const PAGE: i64 = 4096;
// PostgreSQL allocates seq before commit. Re-read the last 64 sequence slots
// below/at the cursor, remembering which were already visible. A transaction
// that commits behind this window can be missed. Gaps do not cost extra reads.
const OVERLAP: i64 = 64;

pub const STREAM_PATH: &str = "/api/v1/live/stream";

pub enum Credentials {
    Bearer { digest: String, oauth: bool },
    SessionHash(String),
    Dev,
}

impl Credentials {
    pub fn bearer(token: &str) -> Self {
        Self::Bearer { digest: format!("{:x}", Sha256::digest(token.as_bytes())), oauth: token.starts_with("kat_") }
    }

    pub fn session(token: &str) -> Self {
        Self::SessionHash(format!("{:x}", Sha256::digest(token.as_bytes())))
    }

    /// A lookup of an existing credential, with no password attempt or throttle update.
    /// The watcher retains only the database lookup digest.
    pub fn actor(&self, db: &Db) -> Option<Actor> {
        match self {
            Self::Bearer { digest, oauth } => {
                let person = if *oauth { crate::oauth::lookup_hash(db, digest) } else { None };
                person.or_else(|| auth::authenticate_hash(db, digest).ok())
            }
            Self::SessionHash(digest) => crate::users::session_hash(db, digest),
            Self::Dev => Some(auth::dev_actor()),
        }
    }
}

pub struct Subscription {
    pub credentials: Credentials,
    pub actor: Actor,
    pub since: Option<String>,
}

struct Cursor {
    position: i64,
    tag: u128,
    seen: u64,
}

// Mask the position and the PostgreSQL bitmap so the token itself does not
// report counts or sequence gaps. A different host process (or a cold Worker)
// uses a different key and resets the cursor. No key is written to the database.
fn cursor_key() -> Result<&'static [u8; 32], DbErr> {
    static KEY: OnceLock<Option<[u8; 32]>> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut key = [0; 32];
        getrandom::getrandom(&mut key).ok().map(|()| key)
    }).as_ref().ok_or_else(|| DbErr { message: "no secure random source for live cursors".into(), no_rows: false })
}

fn mac(key: &[u8; 32], domain: u8, data: &[u8]) -> u128 {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(&[domain]);
    mac.update(data);
    u128::from_be_bytes(mac.finalize().into_bytes()[..16].try_into().unwrap())
}

impl Cursor {
    fn parse(key: &[u8; 32], text: &str) -> Option<Self> {
        let mut fields = text.split('.');
        if fields.next()? != "l1" { return None; }
        let (tag, masked) = (fields.next()?, fields.next()?);
        if fields.next().is_some() || ![tag, masked].iter().all(|v| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit())) {
            return None;
        }
        let tag = u128::from_str_radix(tag, 16).ok()?;
        let state = u128::from_str_radix(masked, 16).ok()? ^ mac(key, 1, &tag.to_be_bytes());
        Some(Self { position: i64::try_from(state >> 64).ok()?, tag, seen: state as u64 })
    }

    fn encode(&self, key: &[u8; 32]) -> String {
        let state = (self.position as u128) << 64 | u128::from(self.seen);
        let masked = state ^ mac(key, 1, &self.tag.to_be_bytes());
        format!("l1.{:032x}.{masked:032x}", self.tag)
    }
}

fn anchor(db: &Db, position: i64) -> Result<Option<[u8; 32]>, DbErr> {
    if position == 0 { return Ok(Some([0; 32])); }
    let order = db.insertion_order();
    db.query_row(
        &format!("SELECT entity, record_id, action, at, actor, surface, ip FROM _audit WHERE {order} = ?1"),
        params![position], |r| {
            let fields: Vec<Option<String>> = (0..7).map(|i| r.get(i)).collect::<Result<_, _>>()?;
            Ok(Sha256::digest(json!(fields).to_string().as_bytes()).into())
        },
    ).optional()
}

fn tag(key: &[u8; 32], position: i64, seen: u64, anchor: [u8; 32]) -> u128 {
    let mut data = [0; 48];
    data[..8].copy_from_slice(&position.to_be_bytes());
    data[8..16].copy_from_slice(&seen.to_be_bytes());
    data[16..].copy_from_slice(&anchor);
    mac(key, 0, &data)
}

pub fn since(query: &str) -> Result<Option<String>, ApiErr> {
    let mut since = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = crate::pct(key);
        if key != "since" {
            return Err((400, "unknown_filter", format!("live takes since, not `{key}`"), Some(key)));
        }
        since = Some(crate::pct(value));
    }
    Ok(since)
}

pub struct Delta {
    pub cursor: String,
    pub reset: bool,
    types: BTreeSet<String>,
}

impl Delta {
    pub fn has_changes(&self) -> bool {
        self.reset || !self.types.is_empty()
    }

    pub fn visible_types(&self, contract: &Value, actor: &Actor) -> Vec<&str> {
        self.types.iter().filter_map(|name| {
            let entity = contract["entities"].get(name)?;
            access::may_ever(contract, entity, actor, "read").then_some(name.as_str())
        }).collect()
    }

    pub fn answer(&self, types: Vec<&str>, unread: i64, contract_version: i64, build: &str) -> Value {
        json!({"cursor": self.cursor, "reset": self.reset, "types": types, "unread": unread,
            "contract_version": contract_version, "build": build})
    }
}

/// Call in a read snapshot so the page and overlap see the same commits.
pub fn delta(db: &Db, since: Option<&str>) -> Result<Delta, DbErr> {
    let key = cursor_key()?;
    let previous = match since.and_then(|v| Cursor::parse(key, v)) {
        Some(c) if anchor(db, c.position)?.is_some_and(|a| tag(key, c.position, c.seen, a) == c.tag) => Some(c),
        _ => None,
    };
    let order = db.insertion_order();
    let head: i64 = db.query_row(&format!("SELECT COALESCE(MAX({order}), 0) FROM _audit"), [], |r| r.get(0))?;
    let mut position = head;
    let mut types = BTreeSet::new();
    if let Some(c) = &previous {
        // Usually the indexed seek to the head suffices. Only a long backlog
        // reaches the end of this limited index walk.
        if c.position < head {
            position = db.query_row(
                &format!("SELECT {order} FROM _audit WHERE {order} > ?1 ORDER BY {order} LIMIT 1 OFFSET {}", PAGE - 1),
                params![c.position], |r| r.get(0),
            ).optional()?.unwrap_or(head);
            let mut rows = db.prepare(&format!("SELECT DISTINCT entity FROM _audit WHERE {order} > ?1 AND {order} <= ?2"))?;
            for entity in rows.query_map(params![c.position, position], |r| r.get::<_, Option<String>>(0))? {
                types.extend(entity?);
            }
        }
    }
    let mut seen = 0;
    if db.is_postgres() && position > 0 {
        let low = previous.as_ref().map_or(position, |c| c.position).saturating_sub(OVERLAP - 1).max(1);
        // Read the old and new windows only, even when the page crossed large
        // sequence gaps. The middle of the page was read by DISTINCT above.
        let mut rows = db.prepare("SELECT seq, entity FROM _audit WHERE seq BETWEEN ?1 AND ?2
                                  UNION ALL SELECT seq, entity FROM _audit WHERE seq BETWEEN ?3 AND ?4")?;
        let old_end = previous.as_ref().map_or(0, |c| c.position);
        let new_start = (position - (OVERLAP - 1)).max(old_end.saturating_add(1));
        for row in rows.query_map(params![low, old_end, new_start, position], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)))? {
            let (seq, entity) = row?;
            if position - seq < OVERLAP { seen |= 1 << (position - seq); }
            if let Some(c) = &previous {
                if seq <= c.position && c.seen & (1 << (c.position - seq)) == 0 {
                    types.extend(entity);
                }
            }
        }
    }
    types.retain(|name| !name.starts_with('_'));
    let anchor = anchor(db, position)?.ok_or_else(|| DbErr { message: "audit anchor disappeared".into(), no_rows: true })?;
    let cursor = Cursor { position, tag: tag(key, position, seen, anchor), seen }.encode(key);
    Ok(Delta { cursor, reset: previous.is_none(), types })
}

/// The feed follows approved versions without the schema and file writes of
/// the request server's contract reload.
#[derive(Default)]
pub struct Contract(Option<(i64, Value)>);

impl Contract {
    pub fn get(&mut self, db: &Db) -> Result<(i64, &Value), DbErr> {
        let version = db.query_row("SELECT COALESCE(MAX(version), 0) FROM _contract_versions", [], |r| r.get(0))?;
        if self.0.as_ref().is_none_or(|(v, _)| *v != version) {
            let contract = if version == 0 {
                Value::Null
            } else {
                let yaml: String = db.query_row("SELECT yaml FROM _contract_versions WHERE version = ?1", params![version], |r| r.get(0))?;
                crate::changes::parse_and_check(&yaml).map_err(|errors| DbErr { message: errors.join("\n"), no_rows: false })?
            };
            self.0 = Some((version, contract));
        }
        let (version, contract) = self.0.as_ref().unwrap();
        Ok((*version, contract))
    }
}
