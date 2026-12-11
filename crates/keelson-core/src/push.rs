//! Notifications: an automation's `notify` action, the in-app list every
//! person has, and Web Push to the browsers and installed apps they enabled.
//!
//! ```yaml
//! automations:
//!   tell_the_owner:
//!     run_as: ops_bot
//!     when: { entity: Quotation, moves: issue }
//!     do:
//!       - notify:
//!           to: [owner, manager]            # a `user` field of the record, or a role; one or a list
//!           title: "Quotation {number} issued"
//!           body: "Total {total}"           # optional
//!           url: "#/Quotation/{id}"         # optional; default: the record
//! ```
//!
//! - A `notify` is a step of the automation's run, so it happens off the
//!   request, in the automation queue, and is not repeated if the run stops
//!   later. Each person it names gets a row in their notification list
//!   (`GET /api/v1/notifications`) and, on every device where they enabled
//!   notifications, a push.
//! - Never about a record they cannot read: a person who may not read the
//!   record, or one of the fields the title, body, link or the automation's
//!   `if` read, is left out. The push carries only the title, body and link.
//! - Web Push (RFC 8030, 8291, 8292): the server's VAPID key pair is made on
//!   the first start of the native program and kept in the database; only
//!   the public key is ever given out (`GET /api/v1/push/key`). The host
//!   sends what is due in `_push_outbox` (see the native `push_send.rs`),
//!   retrying after 1 minute, 10 minutes and an hour; a subscription the push
//!   service says is gone (404, 410) is deleted. Subscriptions are only to
//!   the browsers' push services (`PUSH_HOSTS`), so the server never posts to
//!   an address someone typed in.
//! - The Cloudflare Worker keeps the notification list but sends no pushes
//!   (it has no key: `GET /api/v1/push/key` gives `null`).
use crate::auth::Actor;
use crate::{access, dberr, labels, params, ApiErr, App, Connection};
use serde_json::{json, Map, Value};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _push_keys (id INTEGER PRIMARY KEY, public_key TEXT NOT NULL, private_key TEXT NOT NULL, created_at TEXT);
CREATE TABLE IF NOT EXISTS _push_subscriptions (id TEXT PRIMARY KEY, \"user\" TEXT NOT NULL, endpoint TEXT NOT NULL UNIQUE, p256dh TEXT NOT NULL, auth TEXT NOT NULL, created_at TEXT, last_ok_at TEXT);
CREATE INDEX IF NOT EXISTS kq_push_subscriptions_user ON _push_subscriptions (\"user\");
CREATE TABLE IF NOT EXISTS _notifications (id TEXT PRIMARY KEY, \"user\" TEXT NOT NULL, title TEXT NOT NULL, body TEXT, url TEXT, entity TEXT, record_id TEXT, automation TEXT, created_at TEXT NOT NULL, read_at TEXT, archived_at TEXT);
CREATE INDEX IF NOT EXISTS kq_notifications_user ON _notifications (\"user\", created_at);
CREATE TABLE IF NOT EXISTS _push_outbox (id TEXT PRIMARY KEY, notification_id TEXT NOT NULL, subscription_id TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, due_at BIGINT NOT NULL, status TEXT NOT NULL, error TEXT, created_at TEXT, updated_at TEXT);
CREATE INDEX IF NOT EXISTS kq_push_outbox_due ON _push_outbox (status, due_at);
";

/// The push services browsers use. A subscription's endpoint must be on one
/// of these (or a host in `KEELSON_PUSH_HOSTS`, comma-separated).
pub const PUSH_HOSTS: [&str; 5] = ["fcm.googleapis.com", "push.services.mozilla.com", "notify.windows.com", "push.apple.com", "android.googleapis.com"];

/// When a push that failed is tried again, by attempt (as automation runs).
pub const RETRY_MS: [u64; 3] = [60_000, 600_000, 3_600_000];

/// Pushes sent in one pass at most.
pub const SEND_SLICE: usize = 50;

pub fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch(DDL).map_err(|e| e.to_string())?;
    migrate(db);
    Ok(())
}

/// Databases from before "Clear read": the notification list gains `archived_at`.
pub fn migrate(db: &Connection) {
    let _ = db.execute(
        if db.is_postgres() { "ALTER TABLE _notifications ADD COLUMN IF NOT EXISTS archived_at TEXT" } else { "ALTER TABLE _notifications ADD COLUMN archived_at TEXT" },
        params![],
    );
}

// ---- base64url (no padding), as Web Push writes keys

const B64U: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn b64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(B64U[(n >> 18) as usize & 63] as char);
        out.push(B64U[(n >> 12) as usize & 63] as char);
        if c.len() > 1 {
            out.push(B64U[(n >> 6) as usize & 63] as char);
        }
        if c.len() > 2 {
            out.push(B64U[n as usize & 63] as char);
        }
    }
    out
}

/// Decodes base64url or standard base64, with or without padding.
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = vec![];
    for ch in s.trim().trim_end_matches('=').bytes() {
        let v = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
        bits = bits << 6 | v;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    Some(out)
}

// ---- the server's key pair

/// The VAPID public key (base64url of the 65-byte point), when there is one.
pub fn public_key(db: &Connection) -> Option<String> {
    db.query_row("SELECT public_key FROM _push_keys WHERE id = 1", params![], |r| r.get(0)).ok()
}

/// The private key (base64url of its PKCS#8), for the host that signs. Never served.
pub fn private_key(db: &Connection) -> Option<Vec<u8>> {
    db.query_row("SELECT private_key FROM _push_keys WHERE id = 1", params![], |r| r.get::<_, String>(0)).ok().and_then(|s| b64url_decode(&s))
}

/// Keeps a key pair made by the host; the first one stays.
pub fn store_keys(db: &Connection, public: &[u8], private_pkcs8: &[u8]) -> Result<(), String> {
    db.execute(
        "INSERT INTO _push_keys (id, public_key, private_key, created_at) VALUES (1, ?1, ?2, ?3) ON CONFLICT (id) DO NOTHING",
        params![b64url(public), b64url(private_pkcs8), crate::now()],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

// ---- subscriptions (per person, one per browser or installed app)

/// Longest endpoint accepted (real ones are a few hundred characters).
pub const MAX_ENDPOINT: usize = 1024;

/// The endpoint as it will be stored and posted to, or `None` when it is not
/// an https address on a browser push service. It is parsed once, by the
/// same WHATWG URL parser (`url`) the HTTP client uses, and only the
/// normalized result is ever stored and sent, so the check and the request
/// cannot read the address differently: https only, no port, no user name or
/// password, a DNS name (never an IP address), lower case, no trailing dot,
/// the host equal to an allowed one or under it.
pub fn normalize_endpoint(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_ENDPOINT || raw.chars().any(|c| c == '\\' || c.is_control() || c.is_whitespace()) {
        return None;
    }
    let mut u = url::Url::parse(raw).ok()?;
    if u.scheme() != "https" || u.port().is_some() || !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    // no explicit port at all, not even :443 (which the parser drops); the
    // characters that could make this split differ were refused above
    let authority = raw.get(8..).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
    if !raw.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) || authority.contains([':', '@', '%']) {
        return None;
    }
    let host = match u.host()? {
        url::Host::Domain(d) => d.to_ascii_lowercase(),
        url::Host::Ipv4(_) | url::Host::Ipv6(_) => return None,
    };
    let host = host.strip_suffix('.').unwrap_or(&host).to_string();
    // a domain the parser saw as an address in another notation, or with characters no DNS name has
    if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') || host.contains("..") {
        return None;
    }
    let extra = std::env::var("KEELSON_PUSH_HOSTS").unwrap_or_default();
    let allowed = PUSH_HOSTS.iter().map(|h| h.to_string()).chain(extra.split(',').map(|s| s.trim().trim_end_matches('.').to_ascii_lowercase()).filter(|s| !s.is_empty())).any(|h| host == h || host.ends_with(&format!(".{}", h)));
    if !allowed {
        return None;
    }
    u.set_host(Some(&host)).ok()?;
    u.set_fragment(None);
    Some(u.as_str().to_string())
}

fn person(actor: &Actor) -> Result<(), ApiErr> {
    if actor.key {
        return Err((403, "people_only", "notifications are for people who sign in, not API keys".into(), None));
    }
    Ok(())
}

/// `POST /api/v1/push/subscriptions` with the browser's `PushSubscription`
/// (`{ endpoint, keys: { p256dh, auth } }`).
pub fn subscribe(db: &Connection, actor: &Actor, body: &Map<String, Value>) -> Result<Value, ApiErr> {
    person(actor)?;
    if public_key(db).is_none() {
        return Err((501, "push_not_configured", "this server sends no push notifications (the notification list still works)".into(), None));
    }
    // only the normalized address is kept, and so only it is ever posted to
    let Some(endpoint) = body.get("endpoint").and_then(|e| e.as_str()).and_then(normalize_endpoint) else {
        return Err((422, "invalid_subscription", "the endpoint must be an https address of a browser's push service".into(), Some("endpoint".into())));
    };
    let key = |k: &str, len: usize| -> Result<String, ApiErr> {
        let s = body.get("keys").and_then(|x| x.get(k)).and_then(|v| v.as_str()).unwrap_or("");
        match b64url_decode(s) {
            Some(b) if b.len() == len => Ok(b64url(&b)),
            _ => Err((422, "invalid_subscription", format!("keys.{} is not a valid key", k), Some(format!("keys.{}", k)))),
        }
    };
    let (p256dh, auth) = (key("p256dh", 65)?, key("auth", 16)?);
    // the same browser signing in as someone else moves to them
    db.execute("DELETE FROM _push_subscriptions WHERE endpoint = ?1", params![endpoint]).map_err(dberr)?;
    let id = crate::new_id();
    db.execute(
        "INSERT INTO _push_subscriptions (id, \"user\", endpoint, p256dh, auth, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, actor.name, endpoint, p256dh, auth, crate::now()],
    )
    .map_err(dberr)?;
    Ok(json!({"id": id, "devices": devices(db, &actor.name)}))
}

/// `DELETE /api/v1/push/subscriptions` with `{ endpoint }`: this browser stops.
pub fn unsubscribe(db: &Connection, actor: &Actor, body: &Map<String, Value>) -> Result<Value, ApiErr> {
    person(actor)?;
    let raw = body.get("endpoint").and_then(|e| e.as_str()).unwrap_or("");
    let endpoint = normalize_endpoint(raw).unwrap_or_else(|| raw.to_string());
    let n = db.execute("DELETE FROM _push_subscriptions WHERE endpoint = ?1 AND \"user\" = ?2", params![endpoint, actor.name]).map_err(dberr)?;
    Ok(json!({"removed": n, "devices": devices(db, &actor.name)}))
}

fn devices(db: &Connection, user: &str) -> i64 {
    db.query_row("SELECT COUNT(*) FROM _push_subscriptions WHERE \"user\" = ?1", params![user], |r| r.get(0)).unwrap_or(0)
}

/// `GET /api/v1/push/key`: what a browser needs to subscribe.
pub fn key_info(db: &Connection, actor: &Actor) -> Value {
    json!({"public_key": public_key(db), "devices": devices(db, &actor.name)})
}

/// Seconds between two test notifications for one person.
pub const TEST_GAP_SECS: i64 = 30;

/// What to check when a test notification does not pop up.
pub const IF_NOT_SHOWN: [&str; 4] = [
    "In the app, open Notifications and turn on \"On this device\" on each device and browser. The app only sends to this device once you turn this on, even if the browser already allows notifications.",
    "Allow notifications for the browser on your computer or phone. On macOS, open System Settings > Notifications > Google Chrome. If Chrome is listed twice, allow both. An installed app may use the browser's notification settings.",
    "Turn off Focus or Do Not Disturb, or allow the browser in those settings.",
    "Check that the devices count includes this device. If it does not, use the first step to turn on notifications here.",
];

/// `POST /api/v1/push/test`: a "Test notification" to the caller's own devices
/// (and their list), so a person can see that notifications reach them. Takes
/// nothing: the title, body and link are fixed, and it names no record.
pub fn send_test(db: &Connection, actor: &Actor) -> Result<Value, ApiErr> {
    person(actor)?;
    if public_key(db).is_none() {
        return Err((501, "push_not_configured", "this server sends no push notifications (the notification list still works)".into(), None));
    }
    let n = devices(db, &actor.name);
    if n == 0 {
        return Err((409, "no_devices", "notifications are not turned on on any of your devices: turn them on first (Notifications, On this device)".into(), None));
    }
    // ISO times of one format sort as text
    let since = crate::iso(crate::unix_millis().saturating_sub(TEST_GAP_SECS as u64 * 1000));
    let recent: i64 = db.query_row(
        "SELECT COUNT(*) FROM _notifications WHERE \"user\" = ?1 AND automation = 'push_test' AND created_at > ?2",
        params![actor.name, since], |r| r.get(0)).map_err(dberr)?;
    if recent > 0 {
        return Err((429, "too_soon", format!("a test notification was sent in the last {} seconds; wait a moment and try again", TEST_GAP_SECS), None));
    }
    let id = crate::new_id();
    enqueue(db, &actor.name, &id, ("Test notification", Some("Notifications reach this device."), Some("#/Notifications")), None, Some("push_test"))?;
    Ok(json!({"id": id, "devices": n, "if_not_shown": IF_NOT_SHOWN}))
}

// ---- the notification list

/// A read notification drops off the list once it is this many days old
/// (by when it was made). Unread ones never do. Nothing is deleted: the row
/// stays in the database, only the list leaves it out.
pub const EXPIRE_DAYS: u64 = 30;

/// Rows one grouped list reads at most, newest first, before grouping.
pub const GROUP_SCAN: i64 = 1000;

/// What every list shows: the person's own rows, not cleared, and not read
/// and older than `EXPIRE_DAYS` (?2 is that cutoff).
const SHOWN: &str = "\"user\" = ?1 AND archived_at IS NULL AND (read_at IS NULL OR created_at >= ?2)";

fn cutoff() -> String {
    crate::iso(crate::unix_millis().saturating_sub(EXPIRE_DAYS * 86_400_000))
}

/// `GET /api/v1/notifications?unread=1|read=1&group=1&limit=&offset=`: the
/// person's own, newest first, without the cleared ones and the read ones
/// past `EXPIRE_DAYS`. `group=1` folds repeats into one item: the same rule
/// about the same record, or (with no record) the same title and link. A
/// group is shown as its newest member, with `count` and every member's id in
/// `ids`; it is unread while any member is. `limit` and `offset` count groups.
/// The answer also has `unread` (all unread), `read` (read ones still listed)
/// and `more` (another page follows).
pub fn list(db: &Connection, actor: &Actor, query: &str) -> Result<Value, ApiErr> {
    let (mut limit, mut offset, mut unread, mut read, mut group) = (50i64, 0i64, false, false, false);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = crate::pct(v);
        let yes = matches!(v.as_str(), "1" | "true" | "yes");
        let num = |n: &str| v.parse::<i64>().ok().filter(|x| *x >= 0).ok_or((400, "bad_request", format!("{} must be a number", n), Some(n.to_string())));
        match crate::pct(k).as_str() {
            "limit" => limit = num("limit")?.clamp(1, 200),
            "offset" => offset = num("offset")?,
            "unread" => unread = yes,
            "read" => read = yes,
            "group" => group = yes,
            other => return Err((400, "unknown_filter", format!("notifications take limit, offset, unread, read and group, not `{}`", other), Some(other.to_string()))),
        }
    }
    if unread && read {
        return Err((400, "bad_request", "give unread=1 or read=1, not both".into(), Some("read".into())));
    }
    let only = if unread { " AND read_at IS NULL" } else if read { " AND read_at IS NOT NULL" } else { "" };
    let cut = cutoff();
    // grouped: read a window of rows and fold them here, so a group is never split across pages
    let (lim, off) = if group { (GROUP_SCAN, 0) } else { (limit + 1, offset) };
    let mut st = db
        .prepare(&format!("SELECT id, title, body, url, entity, record_id, created_at, read_at, automation FROM _notifications WHERE {}{} ORDER BY created_at DESC, id DESC LIMIT ?3 OFFSET ?4", SHOWN, only))
        .map_err(dberr)?;
    let rows: Vec<(Value, String)> = st
        .query_map(params![actor.name, cut, lim, off], |r| {
            let (title, url, ent, rid, auto) = (r.get::<_, String>(1)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(8)?);
            // the rule's name stays on the server (it is the builder's word): it only decides the group
            let key = match &rid {
                Some(rid) => format!("r\u{1}{}\u{1}{}\u{1}{}", auto.as_deref().unwrap_or(""), ent.as_deref().unwrap_or(""), rid),
                None => format!("t\u{1}{}\u{1}{}", title, url.as_deref().unwrap_or("")),
            };
            Ok((json!({"id": r.get::<_, String>(0)?, "title": title, "body": r.get::<_, Option<String>>(2)?, "url": url,
                "entity": ent, "record_id": rid, "created_at": r.get::<_, String>(6)?, "read_at": r.get::<_, Option<String>>(7)?}), key))
        })
        .map_err(dberr)?
        .flatten()
        .collect();
    let (items, more): (Vec<Value>, bool) = if group {
        let mut groups: Vec<(String, Value)> = vec![];
        for (item, key) in rows {
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, g)) => {
                    g["count"] = json!(g["count"].as_i64().unwrap_or(1) + 1);
                    if let Some(ids) = g["ids"].as_array_mut() {
                        ids.push(item["id"].clone());
                    }
                    if item["read_at"].is_null() {
                        g["read_at"] = Value::Null;
                    }
                }
                None => {
                    let mut g = item.clone();
                    g["count"] = json!(1);
                    g["ids"] = json!([item["id"].clone()]);
                    groups.push((key, g));
                }
            }
        }
        let total = groups.len() as i64;
        (groups.into_iter().skip(offset as usize).take(limit as usize).map(|(_, g)| g).collect(), total > offset + limit)
    } else {
        let more = rows.len() as i64 > limit;
        (rows.into_iter().take(limit as usize).map(|(v, _)| v).collect(), more)
    };
    let count = |extra: &str| -> i64 { db.query_row(&format!("SELECT COUNT(*) FROM _notifications WHERE {}{}", SHOWN, extra), params![actor.name, cut], |r| r.get(0)).unwrap_or(0) };
    Ok(json!({"items": items, "unread": count(" AND read_at IS NULL"), "read": count(" AND read_at IS NOT NULL"), "more": more}))
}

fn counts(db: &Connection, actor: &Actor) -> Result<Value, ApiErr> {
    list(db, actor, "limit=1").map(|v| json!({"unread": v["unread"], "read": v["read"]}))
}

/// `POST /api/v1/notifications/{id}/read`, or `read-all`.
pub fn mark_read(db: &Connection, actor: &Actor, id: Option<&str>) -> Result<Value, ApiErr> {
    let now = crate::now();
    match id {
        Some(id) => {
            let n = db.execute("UPDATE _notifications SET read_at = COALESCE(read_at, ?3) WHERE id = ?1 AND \"user\" = ?2", params![id, actor.name, now]).map_err(dberr)?;
            if n == 0 {
                return Err((404, "not_found", format!("notification `{}` not found", id), None));
            }
        }
        None => {
            db.execute("UPDATE _notifications SET read_at = ?2 WHERE \"user\" = ?1 AND read_at IS NULL", params![actor.name, now]).map_err(dberr)?;
        }
    }
    counts(db, actor)
}

/// `POST /api/v1/notifications/{id}/clear` (one, marked read too), or
/// `clear-read` (every read one): takes them off the person's list. The rows
/// are kept (`archived_at`), never deleted, so the record of what was sent
/// stays.
pub fn clear(db: &Connection, actor: &Actor, id: Option<&str>) -> Result<Value, ApiErr> {
    let now = crate::now();
    match id {
        Some(id) => {
            let n = db
                .execute("UPDATE _notifications SET read_at = COALESCE(read_at, ?3), archived_at = COALESCE(archived_at, ?3) WHERE id = ?1 AND \"user\" = ?2", params![id, actor.name, now])
                .map_err(dberr)?;
            if n == 0 {
                return Err((404, "not_found", format!("notification `{}` not found", id), None));
            }
        }
        None => {
            db.execute("UPDATE _notifications SET archived_at = ?2 WHERE \"user\" = ?1 AND read_at IS NOT NULL AND archived_at IS NULL", params![actor.name, now]).map_err(dberr)?;
        }
    }
    counts(db, actor)
}

// ---- the `notify` action

/// A `to` entry that is a path through links ending at a `user` field, e.g.
/// `owner.login` (the deal's owner is a Staff record whose `login` is their
/// account): the entities it passes and whether it ends at a `user` field.
/// At most 3 links, like lookups.
fn user_path(c: &Value, ename: &str, path: &str) -> Result<Vec<String>, String> {
    let segs: Vec<&str> = path.split('.').collect();
    if segs.len() < 2 || segs.len() > 4 || segs.iter().any(|s| s.is_empty()) {
        return Err(format!("`{}` is neither a `user` field of {} nor a role", path, ename));
    }
    let mut ent = ename.to_string();
    let mut ents = vec![ent.clone()];
    for (i, seg) in segs.iter().enumerate() {
        let fd = c.pointer(&format!("/entities/{}/fields/{}", ent, seg)).ok_or_else(|| format!("`{}`: `{}` is not a field of {}", path, seg, ent))?;
        let ty = fd.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if i + 1 == segs.len() {
            if ty != "user" {
                return Err(format!("`{}` must end at a `user` field (`{}` of {} is {})", path, seg, ent, ty));
            }
        } else {
            if ty != "ref" {
                return Err(format!("`{}`: `{}` of {} is not a link", path, seg, ent));
            }
            ent = fd.get("entity").and_then(|e| e.as_str()).unwrap_or("").to_string();
            ents.push(ent.clone());
        }
    }
    Ok(ents)
}

/// The account a link path names on this record (`owner.login`), or none.
fn follow_user_path(app: &App, rec: &Value, ents: &[String], path: &str) -> Option<String> {
    let segs: Vec<&str> = path.split('.').collect();
    let mut cur = rec.clone();
    for (i, seg) in segs.iter().enumerate() {
        let v = cur.get(*seg)?;
        if i + 1 == segs.len() {
            return v.as_str().map(String::from);
        }
        let id = v.as_str()?;
        cur = crate::get_one(&app.db, &ents[i + 1], id).ok()?;
    }
    None
}

fn recipients(app: &App, ent: &str, edef: &Value, rec: &Value, to: &Value) -> Vec<String> {
    let names: Vec<&str> = match to {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect(),
        _ => vec![],
    };
    let mut out: Vec<String> = vec![];
    let mut add = |n: String| {
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    };
    for n in names {
        if edef.pointer(&format!("/fields/{}/type", n)).and_then(|t| t.as_str()) == Some("user") {
            if let Some(u) = rec.get(n).and_then(|v| v.as_str()) {
                add(u.to_string());
            }
        } else if n.contains('.') {
            if let Ok(ents) = user_path(&app.contract, ent, n) {
                if let Some(u) = follow_user_path(app, rec, &ents, n) {
                    add(u);
                }
            }
        } else if app.contract.pointer(&format!("/roles/{}", n)).is_some() {
            for (user, _, _, roles) in crate::users::list(&app.db) {
                if access::effective(&app.contract, &roles).iter().any(|r| r.as_str() == n) {
                    add(user);
                }
            }
        }
    }
    out
}

/// The fields a text with `{field}` placeholders reads (first segment of a path).
fn reads(t: &str) -> Vec<String> {
    crate::blocks::placeholders(t).into_iter().map(|(n, _)| n.split('.').next().unwrap_or("").to_string()).collect()
}

/// Makes the notifications one `notify` action sends: a row in each
/// recipient's list and a push queued for each of their devices. Runs inside
/// the automation run's step (see automations/run.rs).
pub fn notify(app: &App, automation: &str, def: &Value, ent: &str, edef: &Value, rec: &Value, action: &Value) -> Result<usize, ApiErr> {
    notify_deciding(app, automation, &conditions(def), ent, edef, rec, action)
}

/// What decides whether an automation's actions happen at all: its `if`, a
/// date trigger's date, a schedule's `where` and named change fields, as
/// expressions on the record that fired.
pub fn conditions(def: &Value) -> Vec<String> {
    ["/if", "/when/date", "/for/where"].iter().filter_map(|p| def.pointer(p).and_then(Value::as_str))
        .chain(def["when"]["changed"].as_array().into_iter().flatten().filter_map(Value::as_str))
        .map(String::from).collect()
}

/// `notify`, where `deciding` are the expressions on `rec` (as `conditions`
/// gives them) that decided it is sent: a person who may not read a value
/// one of them reads is not told.
pub fn notify_deciding(app: &App, automation: &str, deciding: &[String], ent: &str, edef: &Value, rec: &Value, action: &Value) -> Result<usize, ApiErr> {
    notify_from(app, automation, deciding, ent, edef, rec, action, None)
}

/// A peer notification also depends on the record that fired, the fields
/// used to find peers and the conditions on that record.
pub(crate) fn notify_from(app: &App, automation: &str, deciding: &[String], ent: &str, edef: &Value, rec: &Value, action: &Value, peer_source: Option<(&Value, &[Value], &[String])>) -> Result<usize, ApiErr> {
    let n = action.get("notify").cloned().unwrap_or(Value::Null);
    let text = |k: &str| n.get(k).and_then(|v| v.as_str()).map(String::from);
    let title = text("title").unwrap_or_default();
    let body = text("body");
    let url = text("url").unwrap_or_else(|| format!("#/{}/{{id}}", ent));
    // everything that decides what is said, or whether it is said at all: the texts' placeholders
    // (whole paths, links included), the `if`, a date trigger's date and a schedule's `where`
    let mut read: Vec<String> = [Some(&title), body.as_ref(), Some(&url)]
        .into_iter()
        .flatten()
        .flat_map(|t| crate::blocks::placeholders(t).into_iter().map(|(n, _)| n))
        .collect();
    for t in match n.get("to") { Some(Value::Array(a)) => a.clone(), Some(v) => vec![v.clone()], None => vec![] } {
        if let Some(p) = t.as_str().filter(|p| p.contains('.')) {
            read.push(p.to_string());
        }
    }
    read.extend(deciding.iter().cloned());
    let rid = rec.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
    let mut sent = 0;
    // the records access rules read through links, read once for every recipient
    let links = access::Links::new(&app.db, &app.contract);
    for user in recipients(app, ent, edef, rec, n.get("to").unwrap_or(&Value::Null)) {
        let Some(who) = crate::users::actor_for(&app.db, &user) else { continue };
        // never about a record, or a value, they could not read
        if !access::can_with(&links, edef, &who, "read", rec) {
            continue;
        }
        // a value they may not see, on this record or read through a link (as explain checks)
        let meta_name = |p: &[String]| p.len() == 1 && crate::META.contains(&p[0].as_str());
        let reveals = |e: &String, peer: bool| match keelson_expr::parse(e) {
            Ok(ast) => keelson_expr::paths(&ast).iter().filter(|p| !meta_name(p) && !matches!(p[0].as_str(), "null" | "true" | "false")).any(|p| {
                let path = if peer && p[0] == "trigger" && p.len() > 1 { &p[1..] } else { p };
                access::lookup_hidden(&app.contract, edef, &who, path)
            }),
            Err(_) => true,
        };
        if let Some((source, same, conditions)) = peer_source {
            if !access::can_with(&links, edef, &who, "read", source) ||
                same.iter().filter_map(Value::as_str).any(|f| access::lookup_hidden(&app.contract, edef, &who, &[f.to_string()])) ||
                conditions.iter().any(|e| reveals(e, false))
            {
                continue;
            }
        }
        if read.iter().any(|e| reveals(e, peer_source.is_some())) {
            continue;
        }
        let fill = |t: &str| labels::of(t, rec);
        let t = fill(&title).unwrap_or_else(|| crate::display::humanise(ent));
        let t: String = t.chars().take(200).collect();
        let b: Option<String> = body.as_deref().and_then(fill).map(|b| b.chars().take(1000).collect());
        let u = fill(&url).filter(|u| u.starts_with('#') || u.starts_with('/'));
        enqueue(&app.db, &user, &crate::new_id(), (&t, b.as_deref(), u.as_deref()), Some((ent, &rid)), Some(automation))?;
        sent += 1;
    }
    Ok(sent)
}

/// Tell every admin (owner scope): an in-app notification and a push to each
/// of their devices. The id is `<id>-<admin>`, so the same id tells each
/// admin once. Returns how many admins are newly told.
pub fn notify_admins(db: &Connection, id: &str, title: &str, body: &str, url: &str) -> usize {
    notify_admins_checked(db, id, title, body, url).unwrap_or_default()
}

/// Queue the notifications and their device deliveries together, so callers
/// can retry the same id after a failed write, including a full disk.
pub fn notify_admins_checked(db: &Connection, id: &str, title: &str, body: &str, url: &str) -> Result<usize, ApiErr> {
    ensure(db).map_err(|message| (500, "db_error", message, None))?;
    db.transaction(|| {
        let mut query = db.prepare("SELECT name FROM _users WHERE role = 'owner'").map_err(dberr)?;
        let admins = query.query_map(params![], |row| row.get::<_, String>(0)).map_err(dberr)?
            .collect::<Result<Vec<_>, _>>().map_err(dberr)?;
        let mut told = 0;
        for name in admins {
            let nid = format!("{}-{}", id, name);
            let before: i64 = db.query_row("SELECT COUNT(*) FROM _notifications WHERE id = ?1", params![nid], |r| r.get(0)).map_err(dberr)?;
            enqueue(db, &name, &nid, (title, Some(body), Some(url)), None, None)?;
            if before == 0 { told += 1; }
        }
        Ok(told)
    }).map_err(dberr)?
}

/// Whether any admin was already told under this id (see `notify_admins`).
pub fn admins_told(db: &Connection, id: &str) -> bool {
    let _ = ensure(db);
    db.query_row("SELECT COUNT(*) FROM _notifications WHERE id LIKE ?1 ESCAPE '\\'", params![format!("{}-%", id.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))], |r| r.get::<_, i64>(0))
        .map(|n| n > 0)
        .unwrap_or(false)
}

/// Store an in-app notification and queue it for each of the user's devices.
pub(crate) fn enqueue(db: &Connection, user: &str, id: &str, (title, body, url): (&str, Option<&str>, Option<&str>), record: Option<(&str, &str)>, automation: Option<&str>) -> Result<(), ApiErr> {
    let (ent, rid) = record.unzip();
    let now = crate::now();
    let inserted = db.execute(
        "INSERT INTO _notifications (id, \"user\", title, body, url, entity, record_id, automation, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT (id) DO NOTHING",
        params![id, user, title, body, url, ent, rid, automation, now],
    ).map_err(dberr)?;
    if inserted == 0 { return Ok(()); }
    let mut st = db.prepare("SELECT id FROM _push_subscriptions WHERE \"user\" = ?1").map_err(dberr)?;
    for s in st.query_map(params![user], |r| r.get::<_, String>(0)).map_err(dberr)? {
        db.execute(
            "INSERT INTO _push_outbox (id, notification_id, subscription_id, attempts, due_at, status, created_at) VALUES (?1, ?2, ?3, 0, ?4, 'queued', ?5)",
            params![crate::new_id(), id, s.map_err(dberr)?, crate::unix_millis() as i64, now],
        ).map_err(dberr)?;
    }
    Ok(())
}

/// A record was deleted (or merged away and deleted): its notifications would
/// only lead to "not found", so they are cleared (read and archived) for
/// everyone. Kept on the server like any cleared notification, not deleted.
/// Runs inside the delete's transaction.
pub fn on_delete(db: &Connection, ent: &str, id: &str) -> Result<(), ApiErr> {
    let now = crate::now();
    db.execute(
        "UPDATE _notifications SET read_at = COALESCE(read_at, ?3), archived_at = COALESCE(archived_at, ?3) WHERE entity = ?1 AND record_id = ?2",
        params![ent, id, now],
    )
    .map_err(dberr)?;
    Ok(())
}

/// Contract check for a `notify` action.
pub fn check_action(c: &Value, ename: &str, edef: &Value, at: &str, n: &Value) -> Vec<String> {
    let Some(o) = n.as_object() else { return vec![format!("{}: give to and title, e.g. {{ to: owner, title: \"Quote {{number}} issued\" }}", at)] };
    let mut errs = vec![];
    for k in o.keys() {
        if !["to", "title", "body", "url"].contains(&k.as_str()) {
            errs.push(format!("{}: `{}` is not part of a notify (use to, title, body, url)", at, k));
        }
    }
    let to: Vec<&Value> = match o.get("to") {
        Some(Value::Array(a)) if !a.is_empty() => a.iter().collect(),
        Some(v @ Value::String(_)) => vec![v],
        _ => {
            errs.push(format!("{}.to: name who is told: a `user` field of {} or a role, or a list of them", at, ename));
            vec![]
        }
    };
    for t in to {
        let s = t.as_str().unwrap_or("");
        let is_user = edef.pointer(&format!("/fields/{}/type", s)).and_then(|t| t.as_str()) == Some("user");
        if s.contains('.') {
            if let Err(e) = user_path(c, ename, s) {
                errs.push(format!("{}.to: {}", at, e));
            }
        } else if !is_user && c.pointer(&format!("/roles/{}", s)).is_none() {
            errs.push(format!("{}.to: `{}` is neither a `user` field of {} nor a role (or a path through links to one, e.g. owner.login)", at, s, ename));
        }
    }
    match o.get("title").and_then(|t| t.as_str()) {
        Some(t) if !t.trim().is_empty() => {}
        _ => errs.push(format!("{}.title: the notification's title, e.g. \"Quotation {{number}} issued\"", at)),
    }
    for k in ["title", "body", "url"] {
        let Some(v) = o.get(k) else { continue };
        let Some(t) = v.as_str() else {
            errs.push(format!("{}.{}: must be text", at, k));
            continue;
        };
        for (full, _) in crate::blocks::placeholders(t) {
            if full.contains('.') {
                errs.push(format!("{}.{}: `{{{}}}` reads through a link; a notification uses {}'s own fields (add a computed value for it)", at, k, full, ename));
            }
        }
        for f in reads(t) {
            let known = crate::META.contains(&f.as_str()) || edef.pointer(&format!("/fields/{}", f)).is_some() || edef.pointer(&format!("/computed/{}", f)).is_some();
            if !known {
                errs.push(format!("{}.{}: `{{{}}}` is not a field of {}", at, k, f, ename));
            }
        }
    }
    if let Some(u) = o.get("url").and_then(|u| u.as_str()) {
        if !(u.starts_with('#') || u.starts_with('/')) {
            errs.push(format!("{}.url: a link inside this app, starting with # or / (e.g. \"#/{}/{{id}}\")", at, ename));
        }
    }
    errs
}

// ---- delivery, for the host that sends

/// One push to send.
pub struct Due {
    pub id: String,
    pub endpoint: String,
    pub p256dh: Vec<u8>,
    pub auth: Vec<u8>,
    /// The JSON the service worker shows: title, body, url, and the notification's id.
    pub payload: Vec<u8>,
    pub attempts: i64,
}

/// The pushes due now, at most `max`.
/// How long a push may stay claimed (`sending`) before another runner may
/// take it again (its sender stopped part way).
pub const CLAIM_MS: u64 = 5 * 60_000;

/// Takes push `d` for this sender; `false` when another runner has it. Only
/// a push that was still queued (or whose claim ran out) is taken, by one
/// compare-and-set, so two runners on one database never both send it.
pub fn claim(db: &Connection, d: &Due) -> bool {
    let now = crate::unix_millis();
    db.execute(
        "UPDATE _push_outbox SET status = 'sending', due_at = ?2, updated_at = ?3 WHERE id = ?1 AND (status = 'queued' OR (status = 'sending' AND due_at <= ?4))",
        params![d.id, (now + CLAIM_MS) as i64, crate::now(), now as i64],
    )
    .map(|n| n == 1)
    .unwrap_or(false)
}

/// The pushes due now (queued, or claimed by a sender that stopped), at most `max`.
pub fn due(db: &Connection, max: usize) -> Vec<Due> {
    let sql = "SELECT o.id, s.endpoint, s.p256dh, s.auth, n.id, n.title, n.body, n.url, o.attempts FROM _push_outbox o JOIN _push_subscriptions s ON s.id = o.subscription_id JOIN _notifications n ON n.id = o.notification_id WHERE o.status IN ('queued', 'sending') AND o.due_at <= ?1 ORDER BY o.due_at LIMIT ?2";
    let Ok(mut st) = db.prepare(sql) else { return vec![] };
    let rows = st.query_map(params![crate::unix_millis() as i64, max as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            json!({"id": r.get::<_, String>(4)?, "title": r.get::<_, String>(5)?, "body": r.get::<_, Option<String>>(6)?, "url": r.get::<_, Option<String>>(7)?}),
            r.get::<_, i64>(8)?,
        ))
    });
    let mut out = vec![];
    for (id, endpoint, p, a, payload, attempts) in rows.into_iter().flatten().flatten() {
        if let (Some(p256dh), Some(auth)) = (b64url_decode(&p), b64url_decode(&a)) {
            out.push(Due { id, endpoint, p256dh, auth, payload: payload.to_string().into_bytes(), attempts });
        }
    }
    // a push whose subscription went away has nothing to go to
    let _ = db.execute("UPDATE _push_outbox SET status = 'dropped', updated_at = ?1 WHERE status IN ('queued', 'sending') AND subscription_id NOT IN (SELECT id FROM _push_subscriptions)", params![crate::now()]);
    out
}

/// What became of one push.
pub enum Outcome {
    /// The push service took it (2xx).
    Sent,
    /// The subscription is gone (404 or 410): it is deleted.
    Gone,
    /// Try again later (a 429 or 5xx, or no answer), while retries remain.
    Retry(String),
    /// Refused for good (another 4xx).
    Failed(String),
}

/// Records what became of push `id`.
pub fn delivered(db: &Connection, d: &Due, outcome: Outcome) {
    let now = crate::now();
    match outcome {
        Outcome::Sent => {
            let _ = db.execute("UPDATE _push_outbox SET status = 'sent', attempts = attempts + 1, error = NULL, updated_at = ?2 WHERE id = ?1", params![d.id, now]);
            let _ = db.execute("UPDATE _push_subscriptions SET last_ok_at = ?2 WHERE endpoint = ?1", params![d.endpoint, now]);
        }
        Outcome::Gone => {
            let _ = db.execute("UPDATE _push_outbox SET status = 'gone', attempts = attempts + 1, updated_at = ?2 WHERE id = ?1", params![d.id, now]);
            let _ = db.execute("DELETE FROM _push_subscriptions WHERE endpoint = ?1", params![d.endpoint]);
        }
        Outcome::Retry(e) => {
            let attempts = d.attempts + 1;
            let (status, due) = match usize::try_from(attempts).ok().and_then(|a| RETRY_MS.get(a - 1)) {
                Some(ms) => ("queued", crate::unix_millis() + ms),
                None => ("failed", crate::unix_millis()),
            };
            let _ = db.execute("UPDATE _push_outbox SET status = ?2, attempts = ?3, due_at = ?4, error = ?5, updated_at = ?6 WHERE id = ?1", params![d.id, status, attempts, due as i64, e, now]);
        }
        Outcome::Failed(e) => {
            let _ = db.execute("UPDATE _push_outbox SET status = 'failed', attempts = attempts + 1, error = ?2, updated_at = ?3 WHERE id = ?1", params![d.id, e, now]);
        }
    }
}

/// The outcome a push service's status code means.
pub fn outcome_of(status: u16, body: &str) -> Outcome {
    match status {
        200..=299 => Outcome::Sent,
        404 | 410 => Outcome::Gone,
        429 | 500..=599 => Outcome::Retry(format!("push service answered {}", status)),
        _ => Outcome::Failed(format!("push service answered {}: {}", status, body.chars().take(200).collect::<String>())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_round_trips_and_reads_standard_base64() {
        for b in [&b""[..], b"f", b"fo", b"foo", b"\xff\xfe\xfd\xfc"] {
            assert_eq!(b64url_decode(&b64url(b)).as_deref(), Some(b));
        }
        assert_eq!(b64url(b"\xfb\xff"), "-_8");
        assert_eq!(b64url_decode("+/8=").as_deref(), Some(&b"\xfb\xff"[..]));
        assert_eq!(b64url_decode("a b"), None);
    }

    #[test]
    fn only_browser_push_services_are_posted_to() {
        let ok = |s: &str| normalize_endpoint(s);
        // a real endpoint of each service passes, as itself
        for e in [
            "https://fcm.googleapis.com/fcm/send/dH4gkbHC4gs:APA91bGL8MOCoUZ5ugg5nJOBxx",
            "https://updates.push.services.mozilla.com/wpush/v2/gAAAAABk",
            "https://web.push.apple.com/QGxP8x2Qg",
            "https://wns2-db5p.notify.windows.com/w/?token=BQYAAAB",
        ] {
            assert_eq!(ok(e).as_deref(), Some(e), "{}", e);
        }
        // upper case and a trailing dot are the same host, stored normalized
        assert_eq!(ok("https://FCM.GoogleAPIs.com./fcm/send/x").as_deref(), Some("https://fcm.googleapis.com/fcm/send/x"));
        for bad in [
            "http://fcm.googleapis.com/x",                       // https only
            "https://evil.com\\@fcm.googleapis.com/x",           // backslash tricks
            "https://evil.com\\fcm.googleapis.com/x",
            "https://fcm.googleapis.com\\@evil.com/x",
            "https://user@fcm.googleapis.com/x",                 // userinfo
            "https://fcm.googleapis.com@evil.com/x",
            "https://user:pw@fcm.googleapis.com/x",
            "https://fcm.googleapis.com:8443/x",                 // a port
            "https://fcm.googleapis.com:443/x",
            "https://169.254.169.254/latest",                    // IP literals, in any notation
            "https://[::1]/x",
            "https://2852039166/x",
            "https://0xa9.0xfe.0xa9.0xfe/x",
            "https://fcm.googleapis.com.evil.com/x",             // a look-alike suffix
            "https://evilfcm.googleapis.com.example/x",
            "https://evil.example/fcm.googleapis.com",
            "https://fcm%2Egoogleapis%2Ecom/x",                  // percent-encoded host
            "https://%66cm.googleapis.com/x",
            "https://fcm.googleapis.com /x",                     // whitespace and control characters
            "https://fcm.googleapis.com/x\n",
            "https://fcm.googleapis.com\t/x",
            "https://fcm.googleapis.com..evil/x",
            "fcm.googleapis.com/x",
            "",
        ] {
            assert_eq!(ok(bad), None, "{:?} must be refused", bad);
        }
        assert_eq!(ok(&format!("https://fcm.googleapis.com/{}", "a".repeat(MAX_ENDPOINT))), None, "too long");
    }

    #[test]
    fn a_push_service_answer_decides_what_happens() {
        assert!(matches!(outcome_of(201, ""), Outcome::Sent));
        assert!(matches!(outcome_of(410, ""), Outcome::Gone));
        assert!(matches!(outcome_of(404, ""), Outcome::Gone));
        assert!(matches!(outcome_of(503, ""), Outcome::Retry(_)));
        assert!(matches!(outcome_of(429, ""), Outcome::Retry(_)));
        assert!(matches!(outcome_of(400, "bad"), Outcome::Failed(_)));
    }
}
