//! Remote access (a Cloudflare Tunnel run beside the server): who may see it
//! and who may change it. The work itself (settings file, cloudflared,
//! Cloudflare's API) is the host's: the native program registers a `Host`;
//! a host without one (the Cloudflare Worker) answers that it has none.
//!
//! Reading the status is for admins, on every surface (REST, MCP). Changing
//! it is only for an admin signed in to the UI on the computer running
//! Keelson, over a direct connection: never through the tunnel or another
//! proxy, never with an API key or an AI client's token, never over MCP and
//! never in dev mode (see `http.rs`). Nothing here ever returns a token.
use crate::auth::{Actor, Scope};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::sync::Arc;

/// A refusal or failure: HTTP status, error code, message for a person.
pub type Refusal = (u16, &'static str, String);

/// What the host does. Every `Value` it returns must be free of secrets.
pub trait Host: Send + Sync {
    /// The current state: mode, public address, connected, source ...
    fn status(&self) -> Value;
    /// Whether settings made here are ignored because `--tunnel` or
    /// KEELSON_TUNNEL set remote access (`Some("--tunnel")` / `Some("KEELSON_TUNNEL")`).
    fn overridden_by(&self) -> Option<String>;
    /// `GET login`: the Cloudflare sign-in in progress, and the domains it allows.
    fn login_state(&self) -> Value;
    /// `POST <action>` with its JSON body: login, named, quick, off, token.
    fn change(&self, action: &str, body: &Value, by: &str) -> Result<Value, Refusal>;
}

thread_local! {
    static HOST: RefCell<Option<Arc<dyn Host>>> = const { RefCell::new(None) };
}

/// The host for requests answered on this thread (set around each request by
/// `http::Server::handle`, once by a single-threaded host such as stdio MCP).
pub fn set_host(h: Option<Arc<dyn Host>>) {
    HOST.with(|c| *c.borrow_mut() = h);
}

pub fn host() -> Option<Arc<dyn Host>> {
    HOST.with(|c| c.borrow().clone())
}

/// An admin: owner scope, or a person (not a key) who sees all data because
/// their account is an admin (an admin's AI client is capped at Builder but
/// still reads this), or the trusted local stdio tool.
pub fn is_admin(a: &Actor) -> bool {
    a.scope == Scope::Owner || (!a.key && a.all_data)
}

pub const LOCAL_ONLY: &str = "Remote access can only be changed on the computer running Keelson, by an admin signed in to Keelson there \
     (open http://localhost:<port> on that computer, or use `keelson remote-access` there). It cannot be changed through the tunnel, \
     another proxy, an API key or an AI client.";

/// The status for `actor`, with `can_change` as the caller decided it.
pub fn status(actor: &Actor, can_change: bool) -> Result<Value, Refusal> {
    if !is_admin(actor) {
        return Err((403, "forbidden", "remote access is shown to admins only".into()));
    }
    let mut v = match host() {
        Some(h) => {
            let mut v = h.status();
            if let Some(src) = h.overridden_by() {
                v["overridden_by"] = json!(src);
            }
            v
        }
        None => json!({"available": false, "mode": "off", "source": "none", "running": false, "connected": false, "healthy": false,
            "note": "This server is not run by the keelson program, so it has no tunnel of its own: how it is reached is set where it is hosted."}),
    };
    let overridden = v.get("overridden_by").map(|o| !o.is_null()).unwrap_or(false);
    let available = v.get("available").and_then(|a| a.as_bool()).unwrap_or(true);
    v["can_change"] = json!(can_change && available && !overridden);
    v["gate"] = gate_status();
    if !can_change {
        v["change_note"] = json!("Changes can only be made on the computer running Keelson.");
    } else if overridden {
        v["change_note"] = json!(format!("Remote access is set by {} when the server starts; remove it there to manage remote access here.", v["overridden_by"].as_str().unwrap_or("the command line")));
    }
    Ok(v)
}

// ------------------------------------------------------------ a sign-in gate in front

/// Request headers a sign-in gate in front of the server (an identity-aware
/// proxy) adds to the requests it let through, with the gate's name. Only the
/// header's presence is looked at: its value is never read for meaning, kept,
/// logged or returned, and nothing is trusted because of it.
pub const GATE_HEADERS: &[(&str, &str)] = &[("Cf-Access-Jwt-Assertion", "cloudflare-access")];

/// The paths AI clients use without a person's browser. A gate must let these
/// through for AI clients to connect (the consent page `/oauth/authorize` is
/// opened in the person's browser and can stay behind the gate).
/// A path ending in `/` stands for everything under it (an upload link carries its token).
pub const AI_PATHS: &[&str] = &["/mcp", "/oauth/token", "/oauth/register", "/api/v1/uploads/"];

/// Is this one of the AI paths?
pub fn is_ai_path(path: &str) -> bool {
    AI_PATHS.iter().any(|p| path == *p || (p.ends_with('/') && path.starts_with(p)))
}

/// What this process has noticed about a sign-in gate, in memory only (no
/// database write per request; gone after a restart). One per server process,
/// shared by every request thread. Informational: "seen" means a request
/// carried a gate's header, which anyone who can reach the server could add.
pub struct Gate {
    since: u64,
    seen_at: std::sync::atomic::AtomicU64,
    kind: std::sync::atomic::AtomicUsize,
    ai_open_at: std::sync::atomic::AtomicU64,
}

impl Default for Gate {
    fn default() -> Self {
        Gate { since: crate::unix_millis(), seen_at: Default::default(), kind: Default::default(), ai_open_at: Default::default() }
    }
}

impl Gate {
    /// Notes one request. `forwarded`: it came through a tunnel or proxy.
    /// `signed_in`: it carries a valid Keelson session, so a stranger cannot
    /// make the screen say a gate is in front by adding the header.
    pub fn note(&self, path: &str, headers: &[(String, String)], forwarded: bool, signed_in: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        if !forwarded {
            return;
        }
        // presence only: the value is not copied
        let gate = GATE_HEADERS.iter().position(|(h, _)| headers.iter().any(|(k, v)| k.eq_ignore_ascii_case(h) && !v.trim().is_empty()));
        let now = crate::unix_millis().max(1);
        match gate {
            Some(i) if signed_in => {
                self.seen_at.store(now, Relaxed);
                self.kind.store(i, Relaxed);
            }
            Some(_) => {}
            None if is_ai_path(path) => self.ai_open_at.store(now, Relaxed),
            None => {}
        }
    }

    pub fn status(&self) -> Value {
        use std::sync::atomic::Ordering::Relaxed;
        let at = |v: u64| if v == 0 { Value::Null } else { json!(crate::iso(v)) };
        let seen = self.seen_at.load(Relaxed);
        json!({
            "seen": seen != 0,
            "kind": if seen != 0 { json!(GATE_HEADERS[self.kind.load(Relaxed)].1) } else { Value::Null },
            "last_seen_at": at(seen),
            "ai_paths_open_last_at": at(self.ai_open_at.load(Relaxed)),
            "watching_since": at(self.since),
            "note": GATE_NOTE,
        })
    }
}

const GATE_NOTE: &str = "Informational only: what this server noticed since it started, kept in memory. `seen` means a signed-in request \
     arrived through the tunnel carrying a sign-in gate's header; Keelson does not check that header and never uses it to decide who someone is. \
     `ai_paths_open_last_at` is the last request to /mcp, /oauth/token, /oauth/register or an upload link (/api/v1/uploads/...) through the tunnel without that header: AI clients get past the gate.";

thread_local! {
    static GATE: RefCell<Option<Arc<Gate>>> = const { RefCell::new(None) };
}

/// The gate notes for requests answered on this thread (set around each request
/// by `http::Server::handle`, like `set_host`).
pub fn set_gate(g: Option<Arc<Gate>>) {
    GATE.with(|c| *c.borrow_mut() = g);
}

fn gate_status() -> Value {
    GATE.with(|c| c.borrow().as_ref().map(|g| g.status())).unwrap_or_else(|| {
        json!({"seen": false, "kind": null, "last_seen_at": null, "ai_paths_open_last_at": null, "watching_since": null,
            "note": "This answer did not come through the web server, so nothing about a sign-in gate is known here."})
    })
}
