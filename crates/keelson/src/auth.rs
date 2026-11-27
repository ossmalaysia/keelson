//! API keys and scopes (spec §8.6, minimal): use < build < owner.
//! No keys in the database = open local mode (everything runs as local owner).
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
pub enum Scope {
    Use = 1,
    Build = 2,
    Owner = 3,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "use" => Some(Scope::Use),
            "build" => Some(Scope::Build),
            "owner" => Some(Scope::Owner),
            _ => None,
        }
    }
    pub fn min_with(self, cap: Scope) -> Scope {
        if self > cap {
            cap
        } else {
            self
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Use => "use",
            Scope::Build => "build",
            Scope::Owner => "owner",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Actor {
    pub name: String,
    pub scope: Scope,
}

pub fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS _keys (name TEXT PRIMARY KEY, scope TEXT NOT NULL, hash TEXT NOT NULL UNIQUE, created_at TEXT);")
        .map_err(|e| e.to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn hash(key: &str) -> String {
    hex(&Sha256::digest(key.as_bytes()))
}

/// Creates a key and returns the secret. Only its SHA-256 hash is stored.
pub fn create(db: &Connection, name: &str, scope: Scope) -> Result<String, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
        return Err("key name must be letters, digits, '-', '_' or '.'".into());
    }
    let mut buf = [0u8; 24];
    getrandom::getrandom(&mut buf).map_err(|e| format!("no secure random source: {}", e))?;
    let key = format!("kl_{}", hex(&buf));
    db.execute(
        "INSERT INTO _keys (name, scope, hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![name, scope.as_str(), hash(&key), crate::now()],
    )
    .map_err(|e| format!("cannot create key `{}`: {}", name, e))?;
    Ok(key)
}

pub fn list(db: &Connection) -> Vec<(String, String, String)> {
    let mut out = vec![];
    if let Ok(mut st) = db.prepare("SELECT name, scope, created_at FROM _keys ORDER BY created_at") {
        if let Ok(rows) = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))) {
            out.extend(rows.flatten());
        }
    }
    out
}

pub fn revoke(db: &Connection, name: &str) -> usize {
    db.execute("DELETE FROM _keys WHERE name = ?1", params![name]).unwrap_or(0)
}

pub fn count(db: &Connection) -> i64 {
    db.query_row("SELECT COUNT(*) FROM _keys", [], |r| r.get(0)).unwrap_or(0)
}

/// `Err(())` = credentials required or wrong. A database error fails closed.
pub fn authenticate(db: &Connection, bearer: Option<&str>) -> Result<Actor, ()> {
    let n: i64 = db.query_row("SELECT COUNT(*) FROM _keys", [], |r| r.get(0)).map_err(|_| ())?;
    if n == 0 {
        return Ok(Actor { name: "local".into(), scope: Scope::Owner });
    }
    let key = bearer.ok_or(())?;
    let (name, scope): (String, String) = db
        .query_row("SELECT name, scope FROM _keys WHERE hash = ?1", params![hash(key)], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| ())?;
    Ok(Actor { name, scope: Scope::parse(&scope).ok_or(())? })
}
