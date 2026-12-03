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
    if !can_change {
        v["change_note"] = json!("Changes can only be made on the computer running Keelson.");
    } else if overridden {
        v["change_note"] = json!(format!("Remote access is set by {} when the server starts; remove it there to manage remote access here.", v["overridden_by"].as_str().unwrap_or("the command line")));
    }
    Ok(v)
}
