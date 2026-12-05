//! The connector service of the native host (settings, status, check, sync
//! now), shared by REST and MCP like backups (`backups.rs`). Reading the
//! status needs build scope; anything that changes or runs something needs
//! owner scope. The host returns public fields only: never a secret.
use crate::auth::{Actor, Scope};
use crate::remote_access::Refusal;
use serde_json::{json, Value};
use std::{cell::RefCell, sync::Arc};

pub trait Host: Send + Sync {
    /// `action`: status (all entities, `entity` None); for one entity:
    /// settings, check, sync, reread (mark items to be read again;
    /// `{"since": date}` optional), connect (start a sign-in), connect_state,
    /// disconnect, mailboxes (the choices after sign-in; `{"verify": address}`
    /// checks one address).
    fn call(&self, contract: &Value, action: &str, entity: Option<&str>, body: &Value) -> Result<Value, Refusal>;

    fn send_from(&self, _entity: &str) -> Vec<String> { vec![] }
}

thread_local! {
    static HOST: RefCell<Option<Arc<dyn Host>>> = const { RefCell::new(None) };
}

pub fn set_host(host: Option<Arc<dyn Host>>) {
    HOST.with(|h| *h.borrow_mut() = host);
}

pub(super) fn send_from(entity: &str) -> Vec<String> {
    HOST.with(|h| h.borrow().as_ref().map(|host| host.send_from(entity)).unwrap_or_default())
}

/// The connector entities of a contract: (entity, connector).
pub fn entities(contract: &Value) -> Vec<(String, String)> {
    contract
        .get("entities")
        .and_then(|e| e.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(n, d)| super::source_of(d).map(|c| (n.clone(), c.to_string())))
        .collect()
}

/// The settings and status list includes entities that only send.
pub fn configured(contract: &Value) -> Vec<(String, String)> {
    contract["entities"].as_object().into_iter().flatten()
        .filter_map(|(n, d)| super::source_of(d).or_else(|| super::sending::connector_of(d)).map(|c| (n.clone(), c.to_string())))
        .collect()
}

pub fn call(actor: &Actor, contract: &Value, action: &str, entity: Option<&str>, body: &Value) -> Result<Value, Refusal> {
    let scope = if action == "status" { Scope::Build } else { Scope::Owner };
    if actor.scope < scope {
        return Err((403, "forbidden", "connector status needs build scope; changing settings, checking, syncing and reading again need owner scope".into()));
    }
    if let Some(ent) = entity {
        match contract.get("entities").and_then(|e| e.get(ent)) {
            None => return Err((404, "unknown_entity", format!("unknown entity `{}`", ent))),
            Some(d) if super::source_of(d).is_none() && !(matches!(action, "settings" | "connect" | "connect_state" | "disconnect" | "mailboxes") && super::sending::connector_of(d).is_some()) => return Err((422, "not_a_connector_entity", format!("{} has no `source`: it is not filled by a connector", ent))),
            _ => {}
        }
    }
    HOST.with(|h| match h.borrow().as_ref() {
        Some(host) => host.call(contract, action, entity, body),
        None if action == "status" => Ok(json!({
            "available": false,
            "note": "Connectors sync only on the native Keelson server. This server validates contracts that use them but does not sync.",
            "connectors": configured(contract).into_iter().map(|(e, c)| json!({"entity": e, "connector": c, "syncs": false, "reason": "this server does not sync"})).collect::<Vec<_>>(),
        })),
        None => Err((409, "unavailable", "connectors sync only on the native Keelson server".into())),
    })
}
