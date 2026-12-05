//! OAuth 2.1 authorization server for the MCP endpoint, so clients such as
//! claude.ai custom connectors can connect by signing in instead of holding a
//! static key: dynamic client registration (RFC 7591), authorization code with
//! PKCE S256, refresh token rotation, and discovery metadata (RFC 8414, RFC 9728).
//!
//! The person signs in on the consent page with their Keelson user account (or
//! is already signed in to the UI in that browser). The client only receives
//! short-lived tokens tied to that user; removing the user kills them. Tokens
//! issued this way are capped at `build` scope and at the user's own role: an
//! AI client can never approve a change.
use crate::auth::{Actor, Scope};
use crate::users::{self, Login, Throttle};
use crate::db::{Db as Connection, OptionalExtension};
use crate::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const CODE_TTL: i64 = 300;
const ACCESS_TTL: i64 = 3600;
const REFRESH_TTL: i64 = 30 * 24 * 3600;

pub type Form = BTreeMap<String, String>;

pub fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS _oauth_clients (client_id TEXT PRIMARY KEY, name TEXT, redirect_uris TEXT NOT NULL, created_at INTEGER);
         CREATE TABLE IF NOT EXISTS _oauth_codes (hash TEXT PRIMARY KEY, client_id TEXT, redirect_uri TEXT, challenge TEXT, actor TEXT, scope TEXT, expires INTEGER);
         CREATE TABLE IF NOT EXISTS _oauth_tokens (hash TEXT PRIMARY KEY, kind TEXT, client_id TEXT, actor TEXT, scope TEXT, expires INTEGER);",
    )
    .map_err(|e| e.to_string())
}

fn epoch() -> i64 {
    (crate::unix_millis() / 1000) as i64
}

fn b64url(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(T[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(T[n as usize & 63] as char);
        }
    }
    out
}

fn secret(prefix: &str) -> Result<String, String> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).map_err(|e| format!("no secure random source: {}", e))?;
    Ok(format!("{}{}", prefix, b64url(&buf)))
}

fn sha(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect()
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(v) => {
                    out.push(v);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn pct_encode(s: &str) -> String {
    s.bytes()
        .map(|c| if c.is_ascii_alphanumeric() || b"-._~".contains(&c) { (c as char).to_string() } else { format!("%{:02X}", c) })
        .collect()
}

/// Parse `a=b&c=d` (query string or form body).
pub fn parse_form(s: &str) -> Form {
    s.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (pct_decode(k), pct_decode(v))
        })
        .collect()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

const SCOPES: [&str; 2] = ["use", "build"];

pub fn resource_metadata(base: &str) -> Value {
    json!({
        "resource": format!("{}/mcp", base),
        "authorization_servers": [base],
        "bearer_methods_supported": ["header"],
        "scopes_supported": SCOPES,
        "resource_name": "Keelson",
    })
}

pub fn server_metadata(base: &str) -> Value {
    json!({
        "issuer": base,
        "authorization_endpoint": format!("{}/oauth/authorize", base),
        "token_endpoint": format!("{}/oauth/token", base),
        "registration_endpoint": format!("{}/oauth/register", base),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": SCOPES,
    })
}

fn loopback(host: &str) -> bool {
    let h = host.rsplit_once(':').map(|(h, p)| if p.chars().all(|c| c.is_ascii_digit()) { h } else { host }).unwrap_or(host);
    matches!(h, "localhost" | "127.0.0.1" | "[::1]")
}

/// https anywhere, or http on loopback only (native clients such as Claude Code).
fn redirect_ok(uri: &str) -> bool {
    if uri.contains('#') || uri.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if let Some(rest) = uri.strip_prefix("https://") {
        return !rest.is_empty() && !rest.starts_with('/');
    }
    if let Some(rest) = uri.strip_prefix("http://") {
        return loopback(rest.split('/').next().unwrap_or(""));
    }
    false
}

/// Exact match, except the port may differ for loopback redirects (RFC 8252).
fn redirect_matches(registered: &str, given: &str) -> bool {
    if registered == given {
        return true;
    }
    let split = |u: &str| -> Option<(String, String)> {
        let rest = u.strip_prefix("http://")?;
        let (host, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{}", p))).unwrap_or((rest, "/".to_string()));
        if !loopback(host) {
            return None;
        }
        let h = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
        Some((h.to_string(), path))
    };
    matches!((split(registered), split(given)), (Some(a), Some(b)) if a == b)
}

fn oauth_err(status: u16, error: &str, desc: &str) -> (u16, Value) {
    (status, json!({"error": error, "error_description": desc}))
}

/// Dynamic client registration (public clients only; PKCE is mandatory).
pub fn register(db: &Connection, body: &str) -> (u16, Value) {
    let b: Value = match serde_json::from_str(body) {
        Ok(v @ Value::Object(_)) => v,
        _ => return oauth_err(400, "invalid_client_metadata", "body must be a JSON object"),
    };
    let uris: Vec<String> = b.get("redirect_uris").and_then(|u| u.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
    if uris.is_empty() || uris.len() > 10 || !uris.iter().all(|u| redirect_ok(u)) {
        return oauth_err(400, "invalid_redirect_uri", "redirect_uris must be https URLs, or http on localhost");
    }
    let name: String = b.get("client_name").and_then(|n| n.as_str()).unwrap_or("MCP client").chars().take(80).collect();
    let n: i64 = db.query_row("SELECT COUNT(*) FROM _oauth_clients", params![], |r| r.get(0)).unwrap_or(0);
    if n >= 500 {
        // registration is unauthenticated by design; keep the table bounded
        let _ = db.execute("DELETE FROM _oauth_clients WHERE client_id NOT IN (SELECT DISTINCT client_id FROM _oauth_tokens) AND created_at < ?1", params![epoch() - 3600]);
    }
    let client_id = match secret("kc_") {
        Ok(s) => s,
        Err(e) => return oauth_err(500, "server_error", &e),
    };
    if let Err(e) = db.execute(
        "INSERT INTO _oauth_clients (client_id, name, redirect_uris, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![client_id, name, json!(uris).to_string(), epoch()],
    ) {
        return oauth_err(500, "server_error", &e.to_string());
    }
    (201, json!({
        "client_id": client_id,
        "client_id_issued_at": epoch(),
        "client_name": name,
        "redirect_uris": uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    }))
}

struct Request {
    client_name: String,
    client_id: String,
    redirect_uri: String,
    state: String,
    challenge: String,
}

/// Validate an authorization request. Errors here are shown to the person and
/// never redirected, because the redirect target itself is not trusted yet.
fn check_request(db: &Connection, f: &Form) -> Result<Request, String> {
    let get = |k: &str| f.get(k).cloned().unwrap_or_default();
    let client_id = get("client_id");
    let (name, uris): (String, String) = db
        .query_row("SELECT name, redirect_uris FROM _oauth_clients WHERE client_id = ?1", params![client_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| "This client is not registered with this Keelson server. Remove the connector and add it again.".to_string())?;
    let uris: Vec<String> = serde_json::from_str(&uris).unwrap_or_default();
    let redirect_uri = get("redirect_uri");
    if !uris.iter().any(|u| redirect_matches(u, &redirect_uri)) {
        return Err("The redirect address does not match the one this client registered.".into());
    }
    if get("response_type") != "code" {
        return Err("Unsupported response_type (only `code` is supported).".into());
    }
    let challenge = get("code_challenge");
    if challenge.len() < 43 || get("code_challenge_method") != "S256" {
        return Err("This client did not send a PKCE S256 challenge, which Keelson requires.".into());
    }
    Ok(Request { client_name: name, client_id, redirect_uri, state: get("state"), challenge })
}

fn page(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} - Keelson</title><link rel="icon" href="/assets/icon.png"><style>
:root{{--bg:#f3f5f8;--card:#fff;--fg:#1c1f23;--mut:#6a7280;--bd:#d8dce2;--acc:#2f6fed;--err:#c62828}}
@media (prefers-color-scheme:dark){{:root{{--bg:#16181c;--card:#1d2025;--fg:#e6e8eb;--mut:#9099a6;--bd:#33383f;--acc:#6b9bff;--err:#ff7b72}}}}
*{{box-sizing:border-box}}body{{margin:0;font:15px/1.5 system-ui,sans-serif;background:var(--bg);color:var(--fg);display:flex;min-height:100vh;align-items:center;justify-content:center;padding:16px}}
main{{background:var(--card);border:1px solid var(--bd);border-radius:12px;padding:26px;width:min(440px,100%)}}
h1{{font-size:19px;margin:10px 0 6px}}p{{margin:8px 0}}.mut{{color:var(--mut);font-size:13px}}.err{{color:var(--err)}}
img{{width:40px;height:40px;border-radius:9px}}code{{background:var(--bg);padding:1px 5px;border-radius:4px;word-break:break-all}}
label{{display:block;margin:14px 0 4px;font-size:13px;color:var(--mut)}}
input[type=password],input[type=text]{{width:100%;font:inherit;padding:8px 10px;border:1px solid var(--bd);border-radius:6px;background:var(--card);color:var(--fg)}}
.opt{{display:flex;gap:8px;align-items:flex-start;margin:6px 0}}.opt input{{margin-top:5px}}
.row{{display:flex;gap:8px;margin-top:18px}}button{{font:inherit;padding:8px 16px;border-radius:6px;border:1px solid var(--bd);background:var(--card);color:var(--fg);cursor:pointer}}
button.p{{background:var(--acc);border-color:var(--acc);color:#fff;flex:1}}
</style></head><body><main><img src="/assets/icon.png" alt="">{body}</main></body></html>"#,
        title = esc(title),
        body = body
    )
}

fn error_page(msg: &str) -> String {
    page("Cannot connect", &format!("<h1>Cannot connect</h1><p class=\"err\">{}</p><p class=\"mut\">Nothing was shared. You can close this window.</p>", esc(msg)))
}

/// GET /oauth/authorize: the sign-in and consent page.
pub fn authorize_page(db: &Connection, app_title: &str, f: &Form, error: Option<&str>, signed_in: Option<&Actor>) -> (u16, String) {
    let req = match check_request(db, f) {
        Ok(r) => r,
        Err(e) => return (400, error_page(&e)),
    };
    let host = req.redirect_uri.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
    let mut hidden = String::new();
    for k in ["response_type", "client_id", "redirect_uri", "state", "code_challenge", "code_challenge_method", "resource"] {
        if let Some(v) = f.get(k) {
            hidden.push_str(&format!("<input type=\"hidden\" name=\"{}\" value=\"{}\">", k, esc(v)));
        }
    }
    let want_build = f.get("grant_scope").map(|s| s == "build").unwrap_or(false);
    let key_field = match signed_in {
        Some(a) => format!("<p class=\"mut\">Signed in to Keelson as <b>{}</b>.</p>", esc(&a.name)),
        None => "<label for=\"u\">Keelson user name</label><input id=\"u\" name=\"username\" type=\"text\" autocomplete=\"username\" required autofocus>\
                 <label for=\"pw\">Password</label><input id=\"pw\" name=\"password\" type=\"password\" autocomplete=\"current-password\" required>\
                 <p class=\"mut\">Your password stays with Keelson. The client receives its own access, which stops working if your account is removed.</p>"
            .to_string(),
    };
    let body = format!(
        "<h1>Connect {client} to {app}</h1>\
         <p><b>{client}</b> wants to work with the data in <b>{app}</b> on your behalf. After you allow it, you return to <code>{host}</code>.</p>\
         {err}<form method=\"post\" action=\"/oauth/authorize\">{hidden}{key_field}\
         <label>What may it do?</label>\
         <div class=\"opt\"><input type=\"radio\" id=\"s1\" name=\"grant_scope\" value=\"use\" {c1}><label for=\"s1\" style=\"margin:0;color:inherit;font-size:15px\">Work with records<br><span class=\"mut\">Read, create, update and delete records, and explain values.</span></label></div>\
         <div class=\"opt\"><input type=\"radio\" id=\"s2\" name=\"grant_scope\" value=\"build\" {c2}><label for=\"s2\" style=\"margin:0;color:inherit;font-size:15px\">Also propose changes to the app<br><span class=\"mut\">Proposals still need an owner's approval in Keelson. Needs a builder or admin account.</span></label></div>\
         <div class=\"row\"><button class=\"p\" name=\"action\" value=\"allow\">Allow</button><button name=\"action\" value=\"deny\" formnovalidate>Cancel</button></div></form>",
        client = esc(&req.client_name),
        app = esc(app_title),
        host = esc(host),
        err = error.map(|e| format!("<p class=\"err\">{}</p>", esc(e))).unwrap_or_default(),
        hidden = hidden,
        key_field = key_field,
        c1 = if want_build { "" } else { "checked" },
        c2 = if want_build { "checked" } else { "" },
    );
    (if error.is_some() { 400 } else { 200 }, page("Connect", &body))
}

fn with_params(uri: &str, params: &[(&str, &str)]) -> String {
    let mut out = uri.to_string();
    for (k, v) in params {
        if v.is_empty() {
            continue;
        }
        out.push(if out.contains('?') { '&' } else { '?' });
        out.push_str(&format!("{}={}", k, pct_encode(v)));
    }
    out
}

/// POST /oauth/authorize. `Ok(location)` = redirect back to the client;
/// `Err((status, html))` = show the page again.
pub fn authorize_submit(db: &Connection, throttle: &mut Throttle, app_title: &str, f: &Form, signed_in: Option<&Actor>) -> Result<String, (u16, String)> {
    let req = check_request(db, f).map_err(|e| (400, error_page(&e)))?;
    if f.get("action").map(|a| a.as_str()) != Some("allow") {
        return Ok(with_params(&req.redirect_uri, &[("error", "access_denied"), ("state", &req.state)]));
    }
    let person = match signed_in {
        Some(a) => a.clone(),
        None => match users::verify(db, throttle, f.get("username").map(|s| s.trim()).unwrap_or(""), f.get("password").map(|s| s.as_str()).unwrap_or(""), crate::throttle_ip().as_deref()) {
            Login::Ok(a) => a,
            Login::Wrong => return Err(authorize_page(db, app_title, f, Some("That user name and password were not accepted."), None)),
            Login::Locked(secs) => return Err(authorize_page(db, app_title, f, Some(&format!("Too many wrong attempts. Try again in {} seconds.", secs)), None)),
        },
    };
    let wanted = if f.get("grant_scope").map(|s| s.as_str()) == Some("build") { Scope::Build } else { Scope::Use };
    if wanted > person.scope {
        return Err(authorize_page(db, app_title, f, Some("Your account only allows working with records. Choose that option, or ask an admin for a builder role."), signed_in));
    }
    let code = secret("kcode_").map_err(|e| (500, error_page(&e)))?;
    let _ = db.execute("DELETE FROM _oauth_codes WHERE expires < ?1", params![epoch()]);
    db.execute(
        "INSERT INTO _oauth_codes (hash, client_id, redirect_uri, challenge, actor, scope, expires) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![sha(&code), req.client_id, req.redirect_uri, req.challenge, person.name, wanted.as_str(), epoch() + CODE_TTL],
    )
    .map_err(|e| (500, error_page(&e.to_string())))?;
    crate::set_ctx(&person.name, "oauth");
    crate::audit(db, "_oauth", &req.client_name, &format!("authorize client with {} scope", wanted.as_str()));
    Ok(with_params(&req.redirect_uri, &[("code", &code), ("state", &req.state)]))
}

fn issue(db: &Connection, client_id: &str, actor: &str, scope: &str) -> (u16, Value) {
    let (access, refresh) = match (secret("kat_"), secret("krt_")) {
        (Ok(a), Ok(r)) => (a, r),
        _ => return oauth_err(500, "server_error", "no secure random source"),
    };
    let now = epoch();
    let _ = db.execute("DELETE FROM _oauth_tokens WHERE expires < ?1", params![now]);
    let ins = |tok: &str, kind: &str, ttl: i64| {
        db.execute(
            "INSERT INTO _oauth_tokens (hash, kind, client_id, actor, scope, expires) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![sha(tok), kind, client_id, actor, scope, now + ttl],
        )
    };
    if ins(&access, "access", ACCESS_TTL).is_err() || ins(&refresh, "refresh", REFRESH_TTL).is_err() {
        return oauth_err(500, "server_error", "cannot store token");
    }
    (200, json!({"access_token": access, "token_type": "Bearer", "expires_in": ACCESS_TTL, "refresh_token": refresh, "scope": scope}))
}

/// Is the person behind a grant still allowed in?
fn still_valid(db: &Connection, actor: &str) -> bool {
    users::exists(db, actor)
}

/// POST /oauth/token
pub fn token(db: &Connection, f: &Form) -> (u16, Value) {
    let get = |k: &str| f.get(k).cloned().unwrap_or_default();
    match get("grant_type").as_str() {
        "authorization_code" => {
            let hash = sha(&get("code"));
            let row: Option<(String, String, String, String, String, i64)> = db
                .query_row("SELECT client_id, redirect_uri, challenge, actor, scope, expires FROM _oauth_codes WHERE hash = ?1", params![hash], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })
                .optional()
                .unwrap_or(None);
            let _ = db.execute("DELETE FROM _oauth_codes WHERE hash = ?1", params![hash]); // single use
            let (client_id, redirect_uri, challenge, actor, scope, expires) = match row {
                Some(r) => r,
                None => return oauth_err(400, "invalid_grant", "unknown or already used authorization code"),
            };
            if expires < epoch() || client_id != get("client_id") || redirect_uri != get("redirect_uri") {
                return oauth_err(400, "invalid_grant", "authorization code expired or does not match this client");
            }
            if b64url(&Sha256::digest(get("code_verifier").as_bytes())) != challenge {
                return oauth_err(400, "invalid_grant", "PKCE verification failed");
            }
            if !still_valid(db, &actor) {
                return oauth_err(400, "invalid_grant", "the account behind this sign-in was removed");
            }
            issue(db, &client_id, &actor, &scope)
        }
        "refresh_token" => {
            let hash = sha(&get("refresh_token"));
            let row: Option<(String, String, String, i64)> = db
                .query_row("SELECT client_id, actor, scope, expires FROM _oauth_tokens WHERE hash = ?1 AND kind = 'refresh'", params![hash], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .optional()
                .unwrap_or(None);
            let (client_id, actor, scope, expires) = match row {
                Some(r) => r,
                None => return oauth_err(400, "invalid_grant", "unknown refresh token"),
            };
            if expires < epoch() || client_id != get("client_id") || !still_valid(db, &actor) {
                return oauth_err(400, "invalid_grant", "refresh token expired, revoked, or for another client");
            }
            let _ = db.execute("DELETE FROM _oauth_tokens WHERE hash = ?1", params![hash]); // rotate
            issue(db, &client_id, &actor, &scope)
        }
        _ => oauth_err(400, "unsupported_grant_type", "use authorization_code or refresh_token"),
    }
}

/// Resolve an OAuth access token to the person it acts for.
pub fn lookup(db: &Connection, bearer: &str) -> Option<Actor> {
    if !bearer.starts_with("kat_") {
        return None;
    }
    let (actor, scope, expires, client): (String, String, i64, Option<String>) = db
        .query_row(
            "SELECT t.actor, t.scope, t.expires, c.name FROM _oauth_tokens t
             LEFT JOIN _oauth_clients c ON c.client_id = t.client_id
             WHERE t.hash = ?1 AND t.kind = 'access'",
            params![sha(bearer)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok()?;
    if expires < epoch() || !still_valid(db, &actor) {
        return None;
    }
    let role = users::list(db).into_iter().find(|u| u.0 == actor).and_then(|u| Scope::parse(&u.1))?;
    // An AI client can never approve (capped at build), but it sees the same
    // records as the person it acts for.
    Some(Actor { via: crate::auth::Via::Api, owner: Some(actor.clone()), client, key: false, roles: users::roles_of(db, &actor), all_data: role == Scope::Owner, name: actor, scope: Scope::parse(&scope)?.min_with(Scope::Build).min_with(role) })
}

pub fn is_loopback_host(host: &str) -> bool {
    loopback(host)
}
