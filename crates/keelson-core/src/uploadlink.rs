//! One-time upload links: a way to upload a file without writing it out as
//! base64. An AI agent over MCP can only send a file with `upload_file` as
//! base64 text inside the tool call, which costs about one token for every
//! 1.5 bytes (a 110 KB PDF is about 100,000 tokens) and is easy to get wrong.
//! Instead it asks for a link (`create_upload_link`, or `POST
//! /api/v1/uploads`) and its own code tool sends the raw bytes there
//! (`curl -T file <url>`), so the file never passes through the model.
//!
//! - The link is the credential for one upload: a random token (only its
//!   SHA-256 is stored), good for `TTL_SECS`, used once. `PUT` or `POST`
//!   `/api/v1/uploads/{token}` with the bytes as the body; no sign-in.
//! - The file is stored exactly as `POST /api/v1/files` stores it: a pending
//!   file of whoever asked for the link, which only they can see or attach.
//!   The answer is the same `{id, name, mime, size, sha256}`.
//! - Same limits: the server's upload cap; the field's `accept` and `max_mb`
//!   when the file is attached. At most `MAX_OPEN` unused links per caller.
//! - A token that is unknown, used or expired is refused before anything is
//!   stored; each says which, so the agent knows to ask for a new link.
use crate::auth::{Actor, Scope};
use crate::files;
use crate::{audit, now, params, ApiErr, App};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _upload_links (hash TEXT PRIMARY KEY, uploaded_by TEXT NOT NULL, name TEXT NOT NULL, mime TEXT NOT NULL, created_at TEXT NOT NULL, expires BIGINT NOT NULL, used_at TEXT, file_id TEXT);
";

/// How long a link stays good: 10 minutes.
pub const TTL_SECS: i64 = 600;
/// Unused, unexpired links one caller may hold at once.
pub const MAX_OPEN: i64 = 20;
/// The path a link points at; the token follows.
pub const PATH: &str = "/api/v1/uploads/";

thread_local! {
    /// The server's public address for the request being answered, so a
    /// link made over MCP points where the caller reached the server.
    static BASE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// The host sets the public base URL (`https://portal.example.com`) for this request.
pub fn set_base(base: &str) {
    BASE.with(|b| *b.borrow_mut() = base.trim_end_matches('/').to_string());
}

fn epoch() -> i64 {
    (crate::unix_millis() / 1000) as i64
}

fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect()
}

fn iso(secs: i64) -> String {
    crate::iso(secs.max(0) as u64 * 1000)
}

/// `POST /api/v1/uploads {name, mime?}` and MCP `create_upload_link`.
pub fn create(app: &App, actor: &Actor, a: &Value) -> Result<Value, ApiErr> {
    if let Some(k) = a.as_object().into_iter().flatten().map(|(k, _)| k).find(|k| !["name", "mime"].contains(&k.as_str())) {
        return Err((400, "bad_request", format!("unknown argument `{k}`: send name and, if known, mime"), Some(k.clone())));
    }
    crate::need(actor, Scope::Use)?;
    app.files.as_ref().ok_or_else(files::not_configured)?;
    let name = a.get("name").and_then(Value::as_str).unwrap_or("").trim();
    if name.is_empty() {
        return Err((422, "required", "name is required: the file name with its extension, e.g. proposal.pdf".into(), Some("name".into())));
    }
    let mime = a.get("mime").and_then(Value::as_str).unwrap_or("").trim();
    let t = epoch();
    let _ = app.db.execute("DELETE FROM _upload_links WHERE expires < ?1", params![t - 86_400]);
    let open: i64 = app
        .db
        .query_row("SELECT COUNT(*) FROM _upload_links WHERE uploaded_by = ?1 AND used_at IS NULL AND expires > ?2", params![actor.name, t], |r| r.get(0))
        .map_err(crate::dberr)?;
    if open >= MAX_OPEN {
        return Err((429, "too_many_links", format!("you already have {open} unused upload links: use one, or wait up to {} minutes for them to expire", TTL_SECS / 60), None));
    }
    let mut buf = [0u8; 24];
    getrandom::getrandom(&mut buf).map_err(|e| (500, "server_error", format!("no secure random source: {e}"), None))?;
    let token = format!("ul_{}", buf.iter().map(|b| format!("{:02x}", b)).collect::<String>());
    app.db
        .execute(
            "INSERT INTO _upload_links (hash, uploaded_by, name, mime, created_at, expires) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![hash(&token), actor.name, name, mime, now(), t + TTL_SECS],
        )
        .map_err(crate::dberr)?;
    audit(&app.db, "_upload_link", name, "create upload link");
    let base = BASE.with(|b| b.borrow().clone());
    if base.is_empty() {
        return Err((500, "no_public_address", "this server cannot tell its own address here, so it cannot make an upload link; use upload_file".into(), None));
    }
    let url = format!("{base}{PATH}{token}");
    let max_mb = files::upload_max() as f64 / (1024.0 * 1024.0);
    let shell_name = name.replace('\'', "'\\''");
    Ok(json!({
        "url": url,
        "expires_at": iso(t + TTL_SECS),
        "name": name,
        "max_mb": (max_mb * 10.0).round() / 10.0,
        "how": format!("Send the file's raw bytes (not base64) to url with PUT or POST, once, within {} minutes, for example: curl -sS -T '{}' '{}'. The answer is {{id, name, mime, size, sha256}}: then set a file field to that id with create_record or update_record. No sign-in is needed: the link is the permission, so do not share it.", TTL_SECS / 60, shell_name, url),
    }))
}

/// `PUT` or `POST /api/v1/uploads/{token}` with the file as the body.
pub fn take(app: &App, token: &str, content_type: &str, bytes: &[u8]) -> Result<Value, ApiErr> {
    let h = hash(token);
    let row = app
        .db
        .query_row("SELECT uploaded_by, name, mime, expires, used_at FROM _upload_links WHERE hash = ?1", params![h], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, Option<String>>(4)?))
        })
        .ok();
    let Some((who, name, mime, expires, used)) = row else {
        return Err((404, "not_found", "this upload link is not known: ask for a new one (create_upload_link)".into(), None));
    };
    if used.is_some() {
        return Err((409, "link_used", "this upload link was already used: each link takes one file; ask for a new one".into(), None));
    }
    if expires <= epoch() {
        return Err((410, "link_expired", format!("this upload link has expired (links last {} minutes): ask for a new one", TTL_SECS / 60), None));
    }
    if bytes.is_empty() {
        return Err((400, "empty_file", "the upload is empty: send the file's bytes as the request body (curl -T file url)".into(), None));
    }
    let max = files::upload_max();
    if bytes.len() as u64 > max {
        return Err((413, "too_large", format!("the file is {} bytes, more than this server's upload limit of {} bytes (KEELSON_MAX_UPLOAD_MB)", bytes.len(), max), None));
    }
    // claim it: one upload, even if two arrive at once
    let claimed = app.db.execute("UPDATE _upload_links SET used_at = ?1 WHERE hash = ?2 AND used_at IS NULL", params![now(), h]).map_err(crate::dberr)?;
    if claimed != 1 {
        return Err((409, "link_used", "this upload link was already used: each link takes one file; ask for a new one".into(), None));
    }
    crate::set_ctx(&who, "api");
    let mime = if mime.is_empty() { content_type.split(';').next().unwrap_or("").trim().to_string() } else { mime };
    match files::upload_as(app, &who, &name, &mime, bytes) {
        Ok(v) => {
            let _ = app.db.execute("UPDATE _upload_links SET file_id = ?1 WHERE hash = ?2", params![v["id"].as_str().unwrap_or(""), h]);
            Ok(v)
        }
        Err(e) => {
            // nothing was stored: the link may be tried again
            let _ = app.db.execute("UPDATE _upload_links SET used_at = NULL WHERE hash = ?1", params![h]);
            Err(e)
        }
    }
}
