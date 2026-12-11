//! One row per send attempt. Provider outcomes survive a refused result move.
mod contract;
mod message;
pub(crate) mod preview;
mod quote;
mod queue;

pub(crate) use contract::check;
pub use message::{Attachment, Delivery, Message, Recipients, Reply};
pub(crate) use queue::{enqueue, is_on, list, migrate, stalled_record, DDL};
pub use queue::{connection_down, connection_up, resend_refused, tick, waiting, Settings, Waiting};

use super::{Fact, FactType};
use crate::auth::Actor;
use serde_json::{Map, Value};
use std::sync::RwLock;
use std::time::Duration;

pub const TAG_HEADER: &str = "X-Keelson-Send";

const STATES: [&str; 3] = ["sent", "failed", "unknown"];
const MAILBOX_NOT_ALLOWED: &str = "The From mailbox is not allowed to send for this connector";

const fn fact(name: &'static str, kind: FactType) -> Fact {
    Fact { name, kind, always: false }
}

pub(super) static INPUTS: &[Fact] = &[
    fact("from", FactType::Email),
    fact("from_name", FactType::Text),
    fact("subject", FactType::Text),
    fact("text", FactType::Text),
    fact("signature_html", FactType::Text),
    fact("reply_to", FactType::Ref),
    fact("attachments", FactType::File { multiple: true }),
    fact("attach_document", FactType::Ref),
];

pub(super) static RESULTS: &[Fact] = &[
    fact("error", FactType::Text),
    fact("sent_at", FactType::Datetime),
    fact("internet_message_id", FactType::Text),
];

#[derive(Debug)]
pub enum SendOutcome {
    Sent { sent_at: String, message_id: String },
    /// Not sent. Retried (1, 5, 30 minutes) when `code` is 429 or 5xx, or when
    /// `retry_after` is set: a connector marks "nothing reached the provider"
    /// with `retry_after: Some(Duration::ZERO)` and no code.
    Failed { error: String, code: Option<String>, retry_after: Option<Duration> },
    Unknown { error: String },
}

#[derive(Debug)]
pub enum Lookup {
    Found { sent_at: String, message_id: String },
    NotFound { complete: bool },
    CannotLook,
}

/// The host supplies the service that talks to the provider.
pub trait Sender: Send + Sync {
    fn connector(&self) -> &'static str;
    /// The final refusal text that identifies an expired or unusable sign-in.
    fn signin_error(&self) -> Option<&'static str> { None }
    /// Check that the connector is signed in and has permission to send.
    fn ready(&self, entity: &str, options: &Map<String, Value>) -> Result<(), String>;
    /// Write `message.tag_header()` on the outgoing mail.
    /// Error text and codes are safe to show, without credentials or mail content.
    fn send(&self, entity: &str, options: &Map<String, Value>, message: &Message) -> SendOutcome;
    fn lookup(&self, entity: &str, options: &Map<String, Value>, mailbox: &str, tag: &str, since: &str) -> Lookup;
}

static SENDERS: RwLock<Vec<&'static dyn Sender>> = RwLock::new(Vec::new());

pub fn register_sender(sender: &'static dyn Sender) {
    let mut list = SENDERS.write().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|s| s.connector() == sender.connector()) {
        list.push(sender);
    }
}

fn sender(connector: &str) -> Option<&'static dyn Sender> {
    SENDERS.read().unwrap_or_else(|e| e.into_inner()).iter().copied().find(|s| s.connector() == connector)
}

pub fn connector_of(edef: &Value) -> Option<&str> {
    edef.pointer("/send/connector")?.as_str()
}

pub(super) fn result_fact(edef: &Value, name: &str) -> Option<&'static Fact> {
    super::find(connector_of(edef)?)?.send_results().iter().find(|f| f.name == name)
}

/// At the send move: the record a `to: attach_document` or `to: reply_to` field names must be one
/// the person making the move may read, or its document or thread would go out under their name.
pub(crate) fn check_refs(db: &crate::Connection, contract: &Value, edef: &Value, actor: &Actor, rec: &Value) -> Result<(), crate::ApiErr> {
    for (f, def) in to_fields(edef) {
        let what = match text(def, "to") { "attach_document" => "attached", "reply_to" => "answered", _ => continue };
        let id = text(rec, f);
        if id.is_empty() { continue; }
        let target = text(def, "entity");
        let refused = || (403, "not_allowed", format!("You cannot read the {} {} by this email", target, what), Some(f.clone()));
        let found = crate::get_one(db, target, id).map_err(|_| refused())?;
        if !crate::access::can(db, contract, &contract["entities"][target], actor, "read", &found) {
            return Err(refused());
        }
    }
    Ok(())
}

fn to_fields(edef: &Value) -> Vec<(&String, &Value)> {
    ["fields", "computed"].into_iter().flat_map(|k| edef[k].as_object().into_iter().flatten()).filter(|(_, d)| d.get("to").is_some()).collect()
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn fills_result(actor: &Actor, edef: &Value, field: &str, old: &Value, new: &Map<String, Value>) -> bool {
    let Some(connector) = connector_of(edef) else { return false };
    let stage = text(&edef["lifecycle"], "field");
    let to = new.get(stage).and_then(Value::as_str).unwrap_or("");
    super::is_connector(actor) && actor.name == format!("connector:{}", connector)
        && result_fact(edef, text(&edef["fields"][field], "from")).is_some()
        && STATES.iter().any(|state| edef["send"]["results"][state] == to)
        && contract::moves(edef).any(|m| contract::from(m, text(old, stage)) && m["to"] == to && contract::allows_connector(m))
}
