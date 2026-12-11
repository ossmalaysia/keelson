//! User accounts and browser sessions. The first account created on a server
//! is its admin (owner role). Passwords are stored as salted
//! PBKDF2-HMAC-SHA256 hashes; sessions as SHA-256 hashes of random tokens.
use crate::auth::{Actor, Scope};
use crate::db::Db as Connection;
use crate::params;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const ROUNDS: u32 = 600_000;
const SESSION_TTL: i64 = 14 * 24 * 3600;
const MAX_FAILS: u32 = 5;
const LOCK_SECS: i64 = 60;

pub fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS _users (name TEXT PRIMARY KEY, role TEXT NOT NULL, salt TEXT NOT NULL, hash TEXT NOT NULL, rounds INTEGER NOT NULL, created_at TEXT);
         CREATE TABLE IF NOT EXISTS _sessions (hash TEXT PRIMARY KEY, \"user\" TEXT NOT NULL, expires INTEGER NOT NULL);",
    )
    .map_err(|e| e.to_string())?;
    let _ = db.execute("ALTER TABLE _users ADD COLUMN roles TEXT", params![]); // databases from before roles
    Ok(())
}

fn epoch() -> i64 {
    (crate::unix_millis() / 1000) as i64
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

fn random_hex(n: usize) -> Result<String, String> {
    let mut buf = vec![0u8; n];
    getrandom::getrandom(&mut buf).map_err(|e| format!("no secure random source: {}", e))?;
    Ok(hex(&buf))
}

fn derive(password: &str, salt: &str, rounds: u32) -> String {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt.as_bytes(), rounds, &mut out);
    hex(&out)
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn count(db: &Connection) -> i64 {
    db.query_row("SELECT COUNT(*) FROM _users", params![], |r| r.get(0)).unwrap_or(0)
}

pub fn exists(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT 1 FROM _users WHERE name = ?1", params![name], |_| Ok(())).is_ok()
}

fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c)) {
        return Err("user name must be 1-64 letters, digits, '-', '_', '.' or '@'".into());
    }
    Ok(())
}

fn check_password(pw: &str) -> Result<(), String> {
    if pw.chars().count() < 10 {
        return Err("password must be at least 10 characters".into());
    }
    if pw.len() > 256 {
        return Err("password is too long".into());
    }
    Ok(())
}

pub fn create(db: &Connection, name: &str, password: &str, role: Scope) -> Result<(), String> {
    check_name(name)?;
    check_password(password)?;
    let salt = random_hex(16)?;
    db.execute(
        "INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![name, role.as_str(), salt, derive(password, &salt, ROUNDS), ROUNDS, crate::now()],
    )
    .map_err(|_| format!("a user named `{}` already exists", name))?;
    Ok(())
}

/// Create the very first account as admin. Atomic: fails if any user exists.
pub fn create_first_admin(db: &Connection, name: &str, password: &str) -> Result<(), String> {
    check_name(name)?;
    check_password(password)?;
    let salt = random_hex(16)?;
    let n = db
        .execute(
            "INSERT INTO _users (name, role, salt, hash, rounds, created_at) SELECT CAST(?1 AS TEXT), 'owner', CAST(?2 AS TEXT), CAST(?3 AS TEXT), CAST(?4 AS BIGINT), CAST(?5 AS TEXT) WHERE NOT EXISTS (SELECT 1 FROM _users)",
            params![name, salt, derive(password, &salt, ROUNDS), ROUNDS, crate::now()],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("this server already has an admin".into());
    }
    Ok(())
}

pub fn set_password(db: &Connection, name: &str, password: &str) -> Result<(), String> {
    check_password(password)?;
    let salt = random_hex(16)?;
    let n = db
        .execute("UPDATE _users SET salt = ?2, hash = ?3, rounds = ?4 WHERE name = ?1", params![name, salt, derive(password, &salt, ROUNDS), ROUNDS])
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("no user named `{}`", name));
    }
    // changing a password signs that user out everywhere
    sign_out_everywhere(db, name);
    Ok(())
}

/// Ends every sign-in of this user: browser sessions and the OAuth grants AI
/// clients hold. Tokens are tied to the name only, so they must go too, or a
/// leaked password keeps working after a reset, and a re-created user of the
/// same name would inherit them.
fn sign_out_everywhere(db: &Connection, name: &str) {
    let _ = db.execute("DELETE FROM _sessions WHERE \"user\" = ?1", params![name]);
    let _ = db.execute("DELETE FROM _oauth_tokens WHERE actor = ?1", params![name]);
    let _ = db.execute("DELETE FROM _oauth_codes WHERE actor = ?1", params![name]);
}

fn owners(db: &Connection) -> i64 {
    db.query_row("SELECT COUNT(*) FROM _users WHERE role = 'owner'", params![], |r| r.get(0)).unwrap_or(0)
}

fn role_of(db: &Connection, name: &str) -> Option<Scope> {
    db.query_row("SELECT role FROM _users WHERE name = ?1", params![name], |r| r.get::<_, String>(0)).ok().and_then(|r| Scope::parse(&r))
}

pub fn set_role(db: &Connection, name: &str, role: Scope) -> Result<(), String> {
    let cur = role_of(db, name).ok_or(format!("no user named `{}`", name))?;
    if cur == Scope::Owner && role != Scope::Owner && owners(db) <= 1 {
        return Err("this is the only admin; make someone else an admin first".into());
    }
    db.execute("UPDATE _users SET role = ?2 WHERE name = ?1", params![name, role.as_str()]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Contract roles assigned to a person.
pub fn roles_of(db: &Connection, name: &str) -> Vec<String> {
    crate::auth::parse_roles(db.query_row("SELECT roles FROM _users WHERE name = ?1", params![name], |r| r.get::<_, Option<String>>(0)).ok().flatten())
}

pub fn set_roles(db: &Connection, name: &str, roles: &[String]) -> Result<(), String> {
    let n = db
        .execute("UPDATE _users SET roles = ?2 WHERE name = ?1", params![name, serde_json::to_string(roles).unwrap_or_default()])
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("no user named `{}`", name));
    }
    Ok(())
}

/// The person `name` as they act (their access, roles and contract roles), if they have an account.
pub fn actor_for(db: &Connection, name: &str) -> Option<Actor> {
    role_of(db, name).map(|s| actor(db, name, s))
}

fn actor(db: &Connection, name: &str, scope: Scope) -> Actor {
    Actor { via: crate::auth::Via::Screen, client: None, owner: Some(name.into()), key: false, name: name.to_string(), scope, roles: roles_of(db, name), all_data: scope == Scope::Owner }
}

pub fn remove(db: &Connection, name: &str) -> Result<(), String> {
    let cur = role_of(db, name).ok_or(format!("no user named `{}`", name))?;
    if cur == Scope::Owner && owners(db) <= 1 {
        return Err("this is the only admin and cannot be removed".into());
    }
    db.execute("DELETE FROM _users WHERE name = ?1", params![name]).map_err(|e| e.to_string())?;
    sign_out_everywhere(db, name);
    // their devices get no more notifications (the table may not exist on an old database)
    let _ = db.execute("DELETE FROM _push_subscriptions WHERE \"user\" = ?1", params![name]);
    Ok(())
}

pub fn list(db: &Connection) -> Vec<(String, String, String, Vec<String>)> {
    let mut out = vec![];
    if let Ok(mut st) = db.prepare("SELECT name, role, created_at, roles FROM _users ORDER BY created_at") {
        if let Ok(rows) = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, crate::auth::parse_roles(r.get(3)?)))) {
            out.extend(rows.flatten());
        }
    }
    out
}

/// Wrong passwords from one client address before that address is locked out
/// of every sign-in, and for how long (each wrong one restarts the window).
pub const IP_MAX_FAILS: u32 = 20;
pub const IP_WINDOW_SECS: i64 = 600;
/// Wrong passwords for one user name from all addresses together before the
/// name is locked even for addresses that have not failed yet. Caps guessing
/// spread over many addresses; one address alone (IP_MAX_FAILS) cannot reach it.
pub const NAME_MAX_FAILS_ALL: u32 = 50;

/// In-memory brute-force brake. Clones share one count, so a server answering
/// on several threads keeps one brake for all of them.
///
/// When the client address is known and reliable (`crate::throttle_ip`):
/// - MAX_FAILS wrong passwords for a name *from one address* lock that name for
///   that address for LOCK_SECS. A stranger cannot lock the real person out:
///   the person signs in from another address.
/// - IP_MAX_FAILS wrong passwords from one address (any names) lock that
///   address out of all sign-ins for IP_WINDOW_SECS.
/// - NAME_MAX_FAILS_ALL wrong passwords for a name from all addresses lock the
///   name for IP_WINDOW_SECS, so rotating addresses (or a forged
///   `X-Forwarded-For` behind a proxy that appends) gives no unlimited guesses.
///
/// When it is not (this machine, or a proxy that is not trusted, where every
/// client shares one address), MAX_FAILS wrong passwords lock the name for
/// LOCK_SECS, as before.
#[derive(Default, Clone)]
pub struct Throttle {
    fails: std::sync::Arc<std::sync::Mutex<HashMap<String, (u32, i64)>>>,
}

/// The counters one sign-in attempt is checked against: key, limit, window.
fn buckets(name: &str, ip: Option<&str>) -> Vec<(String, u32, i64)> {
    let name = name.to_lowercase();
    let ip = ip.map(address_block);
    match ip.as_deref() {
        Some(ip) => vec![
            (format!("ip:{}", ip), IP_MAX_FAILS, IP_WINDOW_SECS),
            (format!("all:{}", name), NAME_MAX_FAILS_ALL, IP_WINDOW_SECS),
            (format!("name-ip:{}|{}", name, ip), MAX_FAILS, LOCK_SECS),
        ],
        None => vec![(format!("name:{}", name), MAX_FAILS, LOCK_SECS)],
    }
}

/// What the brake counts as one client: an IPv4 address, or an IPv6 /64 (one
/// home or office line gets a whole /64 and can pick any address in it).
pub fn address_block(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        Ok(std::net::IpAddr::V6(v6)) => v6.to_ipv4_mapped().map(|v4| v4.to_string()).unwrap_or_default(),
        _ => ip.to_string(),
    }
}

impl Throttle {
    fn fails(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u32, i64)>> {
        // a thread that panicked while holding it left valid data behind
        self.fails.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Seconds left if this attempt is locked out, `None` if it may go ahead.
    pub fn locked(&self, name: &str, ip: Option<&str>, now: i64) -> Option<i64> {
        let fails = self.fails();
        buckets(name, ip)
            .iter()
            .filter_map(|(k, max, _)| fails.get(k).filter(|(n, until)| *n >= *max && *until > now).map(|(_, until)| *until - now))
            .max()
    }

    /// Counts one wrong password.
    pub fn record_failure(&self, name: &str, ip: Option<&str>, now: i64) {
        let mut fails = self.fails();
        if fails.len() > 10_000 {
            fails.retain(|_, (_, until)| *until > now);
            if fails.len() > 10_000 {
                fails.clear();
            }
        }
        for (k, _, window) in buckets(name, ip) {
            let e = fails.entry(k).or_insert((0, 0));
            if e.1 <= now {
                e.0 = 0; // a quiet window: start counting again
            }
            e.0 += 1;
            e.1 = now + window;
        }
    }

    /// A right password: the name's own counters start again. The address
    /// counter and the all-addresses one do not, so one valid account cannot
    /// be used to reset them.
    pub fn record_success(&self, name: &str, ip: Option<&str>) {
        let mut fails = self.fails();
        for (k, _, _) in buckets(name, ip) {
            if k.starts_with("name:") || k.starts_with("name-ip:") {
                fails.remove(&k);
            }
        }
    }
}

pub enum Login {
    Ok(Actor),
    Wrong,
    Locked(i64),
}

/// Checks a user name and password, under the brute-force brake. `ip` is the
/// client address when it is reliable (`crate::throttle_ip`), else `None`.
pub fn verify(db: &Connection, throttle: &mut Throttle, name: &str, password: &str, ip: Option<&str>) -> Login {
    let now = epoch();
    if let Some(secs) = throttle.locked(name, ip, now) {
        return Login::Locked(secs);
    }
    // the slow password check runs without holding the brake's lock
    let row: Option<(String, String, String, u32)> =
        db.query_row("SELECT role, salt, hash, rounds FROM _users WHERE name = ?1", params![name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).ok();
    let ok = match &row {
        Some((_, salt, hash, rounds)) => same(&derive(password, salt, *rounds), hash),
        None => {
            // spend the same time for unknown names
            let _ = derive(password, "0000000000000000", ROUNDS);
            false
        }
    };
    if ok {
        throttle.record_success(name, ip);
        let role = row.and_then(|r| Scope::parse(&r.0)).unwrap_or(Scope::Use);
        return Login::Ok(actor(db, name, role));
    }
    throttle.record_failure(name, ip, now);
    Login::Wrong
}

/// Start a browser session; returns the cookie value.
pub fn start_session(db: &Connection, user: &str) -> Result<String, String> {
    let token = random_hex(32)?;
    let _ = db.execute("DELETE FROM _sessions WHERE expires < ?1", params![epoch()]);
    db.execute("INSERT INTO _sessions (hash, \"user\", expires) VALUES (?1, ?2, ?3)", params![hex(&Sha256::digest(token.as_bytes())), user, epoch() + SESSION_TTL])
        .map_err(|e| e.to_string())?;
    Ok(token)
}

pub fn end_session(db: &Connection, token: &str) {
    let _ = db.execute("DELETE FROM _sessions WHERE hash = ?1", params![hex(&Sha256::digest(token.as_bytes()))]);
}

pub fn session(db: &Connection, token: &str) -> Option<Actor> {
    session_hash(db, &hex(&Sha256::digest(token.as_bytes())))
}

pub(crate) fn session_hash(db: &Connection, digest: &str) -> Option<Actor> {
    let (user, expires): (String, i64) = db
        .query_row("SELECT \"user\", expires FROM _sessions WHERE hash = ?1", params![digest], |r| Ok((r.get(0)?, r.get(1)?)))
        .ok()?;
    if expires < epoch() {
        return None;
    }
    Some(actor(db, &user, role_of(db, &user)?))
}

pub const COOKIE: &str = "keelson_session";

pub fn cookie_from(header: Option<&str>) -> Option<String> {
    header?.split(';').filter_map(|p| p.trim().split_once('=')).find(|(k, _)| *k == COOKIE).map(|(_, v)| v.to_string())
}

pub fn set_cookie(token: &str, secure: bool) -> String {
    format!("{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}", COOKIE, token, SESSION_TTL, if secure { "; Secure" } else { "" })
}

pub fn clear_cookie() -> String {
    format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0", COOKIE)
}

/// Short code printed on the server console; needed to create the admin
/// account from anywhere other than this machine.
pub fn setup_code() -> String {
    let h = random_hex(4).unwrap_or_else(|_| "00000000".into()).to_uppercase();
    format!("{}-{}", &h[..4], &h[4..])
}

/// The form a setup code is compared in: surrounding spaces, letter case and
/// stray marks (such as the byte-order mark Windows PowerShell adds when a
/// code is piped into `wrangler secret put`) make no difference.
pub fn normalize_setup_code(code: &str) -> String {
    code.trim().trim_start_matches(['\u{feff}', '\u{ef}', '\u{bb}', '\u{bf}']).trim().to_uppercase()
}

#[cfg(test)]
mod setup_code_tests {
    use super::normalize_setup_code;

    #[test]
    fn setup_code_ignores_case_spaces_and_byte_order_marks() {
        assert_eq!(normalize_setup_code(" ab12-cd34\r\n"), "AB12-CD34");
        assert_eq!(normalize_setup_code("\u{feff}AB12-CD34"), "AB12-CD34");
        // A byte-order mark read as Latin-1, as Windows PowerShell 5.1 pipes it.
        assert_eq!(normalize_setup_code("\u{ef}\u{bb}\u{bf}AB12-CD34"), "AB12-CD34");
        assert_eq!(normalize_setup_code("my-own-code"), "MY-OWN-CODE");
    }
}
