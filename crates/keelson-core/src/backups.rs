//! Backup permissions shared by REST and MCP. Hosts return only public fields.
use crate::{auth::{Actor, Scope}, remote_access::Refusal};
use serde_json::{json, Value};
use std::{cell::RefCell, sync::Arc};

pub trait Host: Send + Sync {
    fn call(&self, action: &str, body: &Value) -> Result<Value, Refusal>;
}
thread_local! {
    static HOST: RefCell<Option<Arc<dyn Host>>> = const { RefCell::new(None) };
}
pub fn set_host(host: Option<Arc<dyn Host>>) { HOST.with(|h| *h.borrow_mut() = host); }
pub fn call(actor: &Actor, action: &str, body: &Value) -> Result<Value, Refusal> {
    let scope = if action == "status" { Scope::Build } else { Scope::Owner };
    if actor.scope < scope { return Err((403, "forbidden", "backup status needs build scope; changes need owner scope".into())); }
    HOST.with(|h| match h.borrow().as_ref() {
        Some(host) => host.call(action, body),
        None if action == "status" => Ok(json!({"available": false, "note": "Backups need the native Keelson server. Cloudflare Workers have no local files or background scheduler."})),
        None => Err((409, "unavailable", "backups need the native Keelson server".into())),
    })
}
