//! Connectors: an entity that an outside source fills (plan: docs/plans/connectors.md).
//!
//! ```yaml
//! Mail:
//!   source: { connector: microsoft365.mail, folders: [inbox, sent] }
//!   fields:
//!     subject:  { type: text, from: subject }
//!     customer: { type: ref, entity: Customer }   # ordinary: people, rules or an agent fill it
//! ```
//!
//! A connector says which facts it gives about each outside item and their
//! types, checks its own options under `source`, and hands over batches of
//! changes since a saved position. The framework turns each change into a
//! record write made by the app itself (actor `connector:<name>`, surface
//! `connector`) through the normal write path, so validation, unique keys,
//! refs, automations and the audit log all apply.
//!
//! Each outside item is one record, found again by its provider id in
//! `_connector_items`. A known item updates only the `from:` fields whose value
//! changed, and writes nothing when none did. An item removed at the source is
//! kept and flagged (the `removed` fact, if mapped, and the items table). One
//! transaction per item: an item that fails is recorded with its error and the
//! batch goes on; it is tried again the next time the item comes. The saved
//! position (`_connector_state`) is written only after every item of the batch
//! is done, so a crash repeats the batch, which the provider id makes harmless.
//!
//! The read-only rule lives in the shared write path (`lib.rs`): no one but the
//! entity's own connector creates or deletes its records or changes a `from:`
//! field. Its other fields are written under the normal access rules.
//!
//! Nothing here knows about any particular provider: the descriptions of the
//! built-in connectors are modules of their own (`connectors/`), listed below,
//! and the pullers that talk to a provider come from the host.
use crate::auth::{Actor, Scope};
use crate::{label, params, ApiErr, App, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::RwLock;

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _connector_items (entity TEXT NOT NULL, provider_id TEXT NOT NULL, record_id TEXT, removed INTEGER NOT NULL DEFAULT 0, error TEXT, reread INTEGER NOT NULL DEFAULT 0, first_seen TEXT NOT NULL, last_seen TEXT NOT NULL, PRIMARY KEY (entity, provider_id));\
CREATE TABLE IF NOT EXISTS _connector_state (entity TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (entity, key));";

/// The fact every connector may declare: the item was removed at the source.
/// The framework fills it (false on an upsert, true on a removal).
pub const REMOVED: &str = "removed";

/// The type of a fact, which decides the field types it may fill.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FactType {
    Text,
    Ref,
    Email,
    Url,
    Number,
    Bool,
    Date,
    /// ISO 8601 with a time zone.
    Datetime,
    /// One of these values.
    Enum(&'static [&'static str]),
    /// Files: `{name, mime, data}` with `data` in base64; a list when `multiple`.
    File { multiple: bool },
}

impl FactType {
    fn describe(&self) -> String {
        match self {
            FactType::Text => "text".into(),
            FactType::Ref => "a record reference".into(),
            FactType::Email => "an email address".into(),
            FactType::Url => "a web address".into(),
            FactType::Number => "a number".into(),
            FactType::Bool => "true or false".into(),
            FactType::Date => "a date".into(),
            FactType::Datetime => "a date and time".into(),
            FactType::Enum(v) => format!("one of {}", v.join(", ")),
            FactType::File { multiple: true } => "a list of files".into(),
            FactType::File { multiple: false } => "a file".into(),
        }
    }
    /// The field types this fact fits.
    fn field_types(&self) -> &'static [&'static str] {
        match self {
            FactType::Text => &["text"],
            FactType::Ref => &["ref"],
            FactType::Email => &["email", "text"],
            FactType::Url => &["url", "text"],
            FactType::Number => &["number", "money"],
            FactType::Bool => &["bool"],
            FactType::Date => &["date", "text"],
            FactType::Datetime => &["datetime", "text"],
            FactType::Enum(_) => &["enum", "text"],
            FactType::File { .. } => &["file"],
        }
    }
}

/// One fact a connector gives about each item.
#[derive(Clone, Copy, Debug)]
pub struct Fact {
    pub name: &'static str,
    pub kind: FactType,
    /// Filled for every item, so it may fill a `required` field.
    pub always: bool,
}

/// One change at the source.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// An item that is new or changed: its provider id and its facts. A fact
    /// left out leaves its field as it is (on a new record, empty); `null`
    /// empties it.
    Upsert { id: String, facts: Map<String, Value> },
    /// The item is gone at the source. Its record is kept and flagged.
    Remove { id: String },
    /// The source could not give this item now (an attachment could not be
    /// read): recorded as failed, so the next pull asks for it again.
    Failed { id: String, error: String },
}

impl Change {
    /// The provider id of the item it is about.
    pub fn id(&self) -> &str {
        match self {
            Change::Upsert { id, .. } | Change::Remove { id } | Change::Failed { id, .. } => id,
        }
    }
}

/// What a connector hands over at a time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Batch {
    pub changes: Vec<Change>,
    /// The position to save once every change is applied (keys the connector
    /// chooses, such as one delta link per folder). Keys left out keep their value.
    pub position: BTreeMap<String, String>,
    /// More changes are waiting: ask again.
    pub more: bool,
}

/// What a contract may name in `source.connector`: pure data, the same in
/// every build (the Cloudflare Worker too), so a contract validates anywhere.
pub trait Connector: Send + Sync {
    /// The name a contract uses in `source.connector`, such as `microsoft365.mail`.
    fn name(&self) -> &'static str;
    /// The facts it gives about each item.
    fn facts(&self) -> &'static [Fact];
    fn can_send(&self) -> bool { false }
    fn is_mail(&self) -> bool { self.can_send() }
    fn send_facts(&self) -> &'static [Fact] {
        if self.can_send() { sending::INPUTS } else { &[] }
    }
    fn send_results(&self) -> &'static [Fact] {
        if self.can_send() { sending::RESULTS } else { &[] }
    }
    /// Problems with its options in the contract (`source` without `connector`).
    fn check_options(&self, options: &Map<String, Value>) -> Vec<String>;
}

/// Is this provider id already filed (it made its record and its last change
/// did not fail, and it is not marked to be read again)? A puller may then leave out facts that never change once an
/// item exists (a mail's attachments), and their fields stay as they are.
pub type Filed<'a> = &'a dyn Fn(&str) -> bool;

/// The part that talks to the source, supplied by the host (only it has an
/// HTTP client and the private settings). `entity` says which entity is being
/// filled, so the host can find that entity's settings.
pub trait Puller: Send + Sync {
    /// The connector it pulls for.
    fn connector(&self) -> &'static str;
    /// The next batch of changes since `position` (empty the first time).
    fn next(&self, entity: &str, options: &Map<String, Value>, position: &BTreeMap<String, String>, filed: Filed) -> Result<Batch, String>;
    /// These items again, by provider id (the ones that failed before, or
    /// marked to be read again: `filed` is false for both). A
    /// puller that cannot fetch by id gives none back. An item that is gone is
    /// a `Remove`; one it still cannot read, a `Failed`.
    fn fetch(&self, _entity: &str, _options: &Map<String, Value>, _ids: &[String], _filed: Filed) -> Result<Vec<Change>, String> {
        Ok(vec![])
    }
}

/// Is `provider_id` filed: an item with a record, no error, and not marked
/// to be read again (that one is read in full, as if new)?
pub fn is_filed(db: &Connection, ent: &str, provider_id: &str) -> bool {
    db.query_row(
        "SELECT COUNT(*) FROM _connector_items WHERE entity = ?1 AND provider_id = ?2 AND record_id IS NOT NULL AND error IS NULL AND reread = 0",
        params![ent, provider_id],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

/// How many failed items one pull asks for again, before the next batch.
pub const RETRY_PER_PULL: usize = 20;
/// How many items marked to be read again one run asks for (on its first
/// pull, after the failed ones); the rest wait for the next run.
pub const REREAD_PER_RUN: usize = 100;

pub mod microsoft365_mail;
pub mod service;
pub mod sending;
pub use sending::{Lookup, SendOutcome, Sender};

/// Connectors this build has besides the built-in ones, added at start-up (or by tests).
static REGISTERED: RwLock<Vec<&'static dyn Connector>> = RwLock::new(Vec::new());

/// Pullers the host added at start-up.
static PULLERS: RwLock<Vec<&'static dyn Puller>> = RwLock::new(Vec::new());

/// The connectors that come with every build.
fn built_in() -> Vec<&'static dyn Connector> {
    vec![&microsoft365_mail::DESCRIPTION]
}

/// Adds the puller for a connector (a second one for the same connector is ignored).
pub fn register_puller(p: &'static dyn Puller) {
    let mut list = PULLERS.write().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|x| x.connector() == p.connector()) {
        list.push(p);
    }
}

/// The puller this build has for a connector, if it syncs it.
pub fn puller(connector: &str) -> Option<&'static dyn Puller> {
    PULLERS.read().unwrap_or_else(|e| e.into_inner()).iter().copied().find(|p| p.connector() == connector)
}

/// Adds a connector to this build (a second one with the same name is ignored).
pub fn register(c: &'static dyn Connector) {
    let mut list = REGISTERED.write().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|x| x.name() == c.name()) {
        list.push(c);
    }
}

/// Every connector this build knows.
pub fn known() -> Vec<&'static dyn Connector> {
    let mut all = built_in();
    all.extend(REGISTERED.read().unwrap_or_else(|e| e.into_inner()).iter().copied());
    all
}

pub fn find(name: &str) -> Option<&'static dyn Connector> {
    known().into_iter().find(|c| c.name() == name)
}

/// The connector that fills this entity, as the contract names it.
pub fn source_of(edef: &Value) -> Option<&str> {
    edef.get("source").and_then(|s| s.get("connector")).and_then(|c| c.as_str())
}

/// The `from:` fields of an entity: (field, its definition, the fact).
pub fn from_fields(edef: &Value) -> Vec<(&String, &Value, &str)> {
    edef.get("fields")
        .and_then(|f| f.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(k, d)| d.get("from").and_then(|f| f.as_str()).map(|f| (k, d, f)))
        .collect()
}

/// The app itself, acting for a connector. Key and user names cannot hold
/// ':', so no person or key can be this actor.
pub fn actor(connector: &str) -> Actor {
    Actor { via: crate::auth::Via::System, client: Some(connector.to_string()), owner: None, name: format!("connector:{}", connector), scope: Scope::Use, roles: vec![], all_data: true, key: true }
}

/// Is this the connector that fills the entity?
pub fn is_own(actor: &Actor, edef: &Value) -> bool {
    is_connector(actor) && source_of(edef).is_some_and(|c| actor.name == format!("connector:{}", c))
}

pub(crate) fn is_connector(actor: &Actor) -> bool {
    actor.via == crate::auth::Via::System && actor.key && actor.name.starts_with("connector:")
}

/// The connector that owns a particular `from:` fact.
pub(crate) fn from_connector<'a>(edef: &'a Value, fact: &str) -> Option<&'a str> {
    if sending::result_fact(edef, fact).is_some() {
        sending::connector_of(edef)
    } else {
        source_of(edef).or_else(|| sending::connector_of(edef))
    }
}

fn connector_word(edef: &Value) -> String {
    source_of(edef).map(|c| format!("the connector `{}`", c)).unwrap_or_else(|| "its connector".into())
}

/// Refuses a create of a connector entity by anyone but its connector.
pub fn check_create(ent: &str, edef: &Value, actor: &Actor) -> Result<(), ApiErr> {
    if edef.get("source").is_some() && !is_own(actor, edef) {
        return Err((403, "connector_records", format!("{} records come from {}; they cannot be created here", ent, connector_word(edef)), None));
    }
    Ok(())
}

/// Refuses a delete of a connector entity's record: one removed at the source is kept and flagged.
pub fn check_delete(ent: &str, edef: &Value) -> Result<(), ApiErr> {
    if edef.get("source").is_some() {
        return Err((403, "connector_records", format!("{} records come from {} and cannot be deleted; one removed at the source is kept and flagged", ent, connector_word(edef)), None));
    }
    Ok(())
}

/// In the write path, after validation: a `from:` field keeps the value it has
/// unless the connector writes it. A field sent back with its current value is
/// fine (a form sends every field).
pub fn protect(edef: &Value, actor: &Actor, old: Option<&Value>, rec: &Value) -> Result<(), ApiErr> {
    for (fname, fdef, fact) in from_fields(edef) {
        let connector = from_connector(edef, fact);
        let own = is_connector(actor) && connector.is_some_and(|c| actor.name == format!("connector:{}", c));
        if !own && !same(fdef, rec.get(fname), old.and_then(|o| o.get(fname))) {
            let connector = connector.map(|c| format!("the connector `{}`", c)).unwrap_or_else(|| "its connector".into());
            return Err((403, "read_only", format!("{} comes from {} and cannot be changed", label(fname, fdef), connector), Some(fname.clone())));
        }
    }
    Ok(())
}

/// Does a value sent for a field equal the value stored? Files by their ids,
/// times by the instant, numbers by value, no value and '' alike.
fn same(fdef: &Value, new: Option<&Value>, old: Option<&Value>) -> bool {
    let null = Value::Null;
    let (new, old) = (new.unwrap_or(&null), old.unwrap_or(&null));
    match fdef.get("type").and_then(|t| t.as_str()) {
        Some("file") => crate::files::ids_in(Some(new)) == crate::files::ids_in(Some(old)),
        Some("datetime") => {
            let n = |v: &Value| v.as_str().and_then(keelson_expr::normalize_datetime).map(Value::String).unwrap_or_else(|| v.clone());
            crate::same_value(&n(new), &n(old))
        }
        _ => crate::same_value(new, old),
    }
}

/// Contract checks for `source:` on an entity and `from:` on its fields.
pub fn check(c: &Value) -> Vec<String> {
    let mut errs = sending::check(c);
    for (ename, edef) in c.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        let fields = edef.get("fields").and_then(|f| f.as_object());
        let Some(source) = edef.get("source") else {
            if edef.get("send").is_some() { continue; }
            for (fname, _) in fields.into_iter().flatten().filter(|(_, d)| d.get("from").is_some()) {
                errs.push(format!("{}.{}: `from` takes a value from the entity's connector, but {} has no `source`", ename, fname, ename));
            }
            continue;
        };
        let Some(name) = source.get("connector").and_then(|n| n.as_str()).filter(|_| source.is_object()) else {
            errs.push(format!("{}.source: must be a map naming its connector, e.g. {{ connector: microsoft365.mail }}", ename));
            continue;
        };
        let Some(conn) = find(name) else {
            let names: Vec<&str> = known().iter().map(|c| c.name()).collect();
            let has = if names.is_empty() { "none".to_string() } else { names.join(", ") };
            errs.push(format!("{}.source.connector: `{}` is not a connector this build has (it has: {})", ename, name, has));
            continue;
        };
        let mut options = source.as_object().cloned().unwrap_or_default();
        options.remove("connector");
        errs.extend(conn.check_options(&options).into_iter().map(|e| format!("{}.source: {}", ename, e)));
        for (fname, fdef) in fields.into_iter().flatten() {
            let at = format!("{}.{}", ename, fname);
            if crate::numbering::is_numbered(fdef) {
                errs.push(format!("{}: an entity filled by a connector cannot have numbered fields", at));
            }
            if fdef.get("part_of").and_then(|p| p.as_bool()) == Some(true) {
                errs.push(format!("{}: an entity filled by a connector cannot be a part of another record (`part_of`)", at));
            }
            let required = fdef.get("required").and_then(|r| r.as_bool()) == Some(true);
            let Some(from) = fdef.get("from") else {
                // `default: current_user` names a person, and the connector is none
                let default = fdef.get("default").filter(|d| d.as_str() != Some("current_user"));
                if required && default.is_none() {
                    errs.push(format!("{}: required, but {} records are made by the connector, which does not fill it; give it a `default` or make it optional", at, ename));
                }
                continue;
            };
            let Some(from) = from.as_str() else {
                errs.push(format!("{}.from: must be the name of a fact of `{}`", at, name));
                continue;
            };
            if sending::connector_of(edef).and_then(find).is_some_and(|c| c.send_results().iter().any(|f| f.name == from)) {
                if required {
                    errs.push(format!("{}: a send result field must be optional", at));
                }
                continue;
            }
            let Some(fact) = conn.facts().iter().find(|f| f.name == from) else {
                let names: Vec<&str> = conn.facts().iter().map(|f| f.name).collect();
                errs.push(format!("{}.from: `{}` is not a fact of `{}` (it has: {})", at, from, name, names.join(", ")));
                continue;
            };
            let ftype = fdef.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if !fact.kind.field_types().contains(&ftype) {
                errs.push(format!("{}.from: fact `{}` is {}; it does not fit a `{}` field (use {})", at, from, fact.kind.describe(), ftype, fact.kind.field_types().join(" or ")));
            } else if let (FactType::Enum(values), "enum") = (fact.kind, ftype) {
                let have = fdef.get("values").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let missing: Vec<&str> = values.iter().copied().filter(|v| !have.contains(&json!(v))).collect();
                if !missing.is_empty() {
                    errs.push(format!("{}.from: fact `{}` can be {}; the field's values must include {}", at, from, values.join(", "), missing.join(", ")));
                }
            } else if let (FactType::File { multiple: true }, false) = (fact.kind, fdef.get("multiple").and_then(|m| m.as_bool()) == Some(true)) {
                errs.push(format!("{}.from: fact `{}` is a list of files; the field needs `multiple: true`", at, from));
            }
            if required && !fact.always {
                errs.push(format!("{}: required, but fact `{}` of `{}` is not always filled; make the field optional", at, from, name));
            }
        }
        if let Some(lc) = edef.get("lifecycle").filter(|l| l.is_object()) {
            if lc.get("lock_terminal").and_then(|l| l.as_bool()) == Some(true) || lc.get("lock_states").is_some() {
                errs.push(format!("{}.lifecycle: an entity filled by a connector cannot lock its records (`lock_terminal`, `lock_states`): the connector must still be able to update its `from:` fields", ename));
            }
        }
    }
    errs
}

/// What applying changes did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Report {
    pub created: usize,
    pub updated: usize,
    /// Known items whose facts had not changed: nothing written.
    pub unchanged: usize,
    /// Items newly flagged as removed.
    pub removed: usize,
    /// Removals of items never seen: nothing to flag.
    pub skipped: usize,
    /// (provider id, error) of the items that failed; recorded, tried again next time.
    pub failed: Vec<(String, String)>,
}

impl Report {
    /// Adds what another application of changes did.
    pub fn add(&mut self, o: Report) {
        self.created += o.created;
        self.updated += o.updated;
        self.unchanged += o.unchanged;
        self.removed += o.removed;
        self.skipped += o.skipped;
        self.failed.extend(o.failed);
    }
    pub fn to_json(&self) -> Value {
        json!({
            "created": self.created, "updated": self.updated, "unchanged": self.unchanged, "removed": self.removed, "skipped": self.skipped,
            "failed": self.failed.iter().map(|(id, e)| json!({"id": id, "error": e})).collect::<Vec<_>>(),
        })
    }
}

enum Outcome {
    Created,
    Updated,
    Unchanged,
    Removed,
    Skipped,
}

fn not_found(ent: &str) -> ApiErr {
    (404, "unknown_entity", format!("unknown entity `{}`", ent), None)
}

/// The entity's definition and its connector.
fn target<'a>(app: &'a App, ent: &str) -> Result<(&'a Value, &'static dyn Connector), ApiErr> {
    let edef = app.contract.get("entities").and_then(|e| e.get(ent)).ok_or_else(|| not_found(ent))?;
    let name = source_of(edef).ok_or_else(|| (422, "not_a_connector_entity", format!("{} has no `source`: it is not filled by a connector", ent), None))?;
    let conn = find(name).ok_or_else(|| (422, "unknown_connector", format!("`{}` is not a connector this build has", name), None))?;
    Ok((edef, conn))
}

/// The framework's own note in the state table: the last batch said more
/// was waiting (so the run is still going). Not part of the position.
const MORE_KEY: &str = "~more";

/// The saved position of an entity's connector.
pub fn position(db: &Connection, ent: &str) -> Result<BTreeMap<String, String>, ApiErr> {
    let mut rows = all_state(db, ent)?;
    rows.remove(MORE_KEY);
    Ok(rows)
}

fn all_state(db: &Connection, ent: &str) -> Result<BTreeMap<String, String>, ApiErr> {
    let rows = db
        .prepare("SELECT key, value FROM _connector_state WHERE entity = ?1")
        .map_err(crate::dberr)?
        .query_map(params![ent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(crate::dberr)?
        .collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(crate::dberr)?;
    Ok(rows)
}

/// One row of `_connector_items`.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub provider_id: String,
    pub record_id: Option<String>,
    pub removed: bool,
    pub error: Option<String>,
    pub first_seen: String,
    pub last_seen: String,
}

/// The item kept for a provider id, if any.
pub fn item(db: &Connection, ent: &str, provider_id: &str) -> Result<Option<Item>, ApiErr> {
    let r = db.query_row(
        "SELECT record_id, removed, error, first_seen, last_seen FROM _connector_items WHERE entity = ?1 AND provider_id = ?2",
        params![ent, provider_id],
        |r| {
            Ok(Item {
                provider_id: provider_id.to_string(),
                record_id: r.get(0)?,
                removed: r.get::<_, i64>(1)? != 0,
                error: r.get(2)?,
                first_seen: r.get(3)?,
                last_seen: r.get(4)?,
            })
        },
    );
    match r {
        Ok(i) => Ok(Some(i)),
        Err(e) if e.no_rows => Ok(None),
        Err(e) => Err(crate::dberr(e)),
    }
}

/// Adds the `reread` column to databases made before it (SQLite and PostgreSQL).
pub fn migrate(db: &Connection) {
    let _ = db.execute(
        if db.is_postgres() { "ALTER TABLE _connector_items ADD COLUMN IF NOT EXISTS reread INTEGER NOT NULL DEFAULT 0" } else { "ALTER TABLE _connector_items ADD COLUMN reread INTEGER NOT NULL DEFAULT 0" },
        params![],
    );
}

/// Marks an entity's items to be read again from the source on the next
/// runs (after a connector fix, to refresh their facts). Not a failure: they
/// are never counted as failed. Only items that are neither failed (those are
/// asked for again anyway) nor removed; with `since`, only those first seen
/// on or after it (a date or a datetime). Returns how many were marked.
pub fn mark_reread(db: &Connection, ent: &str, since: Option<&str>) -> Result<usize, ApiErr> {
    let n = match since {
        Some(s) => db.execute("UPDATE _connector_items SET reread = 1 WHERE entity = ?1 AND error IS NULL AND removed = 0 AND first_seen >= ?2", params![ent, s]),
        None => db.execute("UPDATE _connector_items SET reread = 1 WHERE entity = ?1 AND error IS NULL AND removed = 0", params![ent]),
    }
    .map_err(crate::dberr)?;
    Ok(n as usize)
}

/// How many items of an entity are still waiting to be read again.
pub fn rereading(db: &Connection, ent: &str) -> Result<i64, ApiErr> {
    db.query_row("SELECT COUNT(*) FROM _connector_items WHERE entity = ?1 AND reread = 1 AND error IS NULL", params![ent], |r| r.get::<_, i64>(0)).map_err(crate::dberr)
}

/// The items marked to be read again, oldest first, at most `limit`.
pub fn reread_ids(db: &Connection, ent: &str, limit: usize) -> Result<Vec<String>, ApiErr> {
    db.prepare("SELECT provider_id FROM _connector_items WHERE entity = ?1 AND reread = 1 AND error IS NULL ORDER BY first_seen, provider_id LIMIT ?2")
        .map_err(crate::dberr)?
        .query_map(params![ent, limit as i64], |r| r.get::<_, String>(0))
        .map_err(crate::dberr)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(crate::dberr)
}

/// Every write of an item clears its mark to be read again: it was read
/// (or it failed, and is then an ordinary failure).
fn save_item(db: &Connection, ent: &str, id: &str, record: Option<&str>, removed: bool, error: Option<&str>) -> Result<(), ApiErr> {
    let t = crate::now();
    db.execute(
        "INSERT INTO _connector_items (entity, provider_id, record_id, removed, error, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6) \
         ON CONFLICT (entity, provider_id) DO UPDATE SET record_id = COALESCE(?3, _connector_items.record_id), removed = ?4, error = ?5, last_seen = ?6, reread = 0",
        params![ent, id, record, removed as i64, error, t],
    )
    .map_err(crate::dberr)?;
    Ok(())
}

/// Is this refusal the item's own (bad facts, a rule), rather than the
/// database or the file store failing? Only the item's own is recorded and
/// passed over; anything else stops the batch, so its position is not saved
/// and the item comes again.
fn items_fault(e: &ApiErr) -> bool {
    e.0 < 500 && e.1 != "db_error"
}

/// Applies changes to an entity as its connector, one transaction per item.
/// Does not touch the saved position (see `apply_batch`). An `Err` is the
/// database or the file store failing; the items done before it stay done.
pub fn apply(app: &App, ent: &str, changes: &[Change]) -> Result<Report, ApiErr> {
    let (edef, conn) = target(app, ent)?;
    if !app.db.transactional() {
        return Err((501, "connector_needs_transactions", "this database cannot undo a failed write, so connectors do not run on it".into(), None));
    }
    let who = actor(conn.name());
    let saved = crate::ctx();
    crate::set_ctx(&who.name, "connector");
    crate::set_clock(&app.contract);
    let mut report = Report::default();
    let mut result = Ok(());
    for ch in changes {
        let pid = ch.id().to_string();
        let pid = &pid;
        let mut uploaded: Vec<String> = vec![];
        let done = app.db.transaction(|| apply_one(app, ent, edef, conn, &who, ch, &mut uploaded));
        if !matches!(done, Ok(Ok(_))) {
            // the file rows went with the rollback; the bytes go too
            if let Some(store) = &app.files {
                for id in &uploaded {
                    let _ = store.delete(id);
                }
            }
        }
        match done {
            Ok(Ok(o)) => match o {
                Outcome::Created => report.created += 1,
                Outcome::Updated => report.updated += 1,
                Outcome::Unchanged => report.unchanged += 1,
                Outcome::Removed => report.removed += 1,
                Outcome::Skipped => report.skipped += 1,
            },
            Ok(Err(e)) if !items_fault(&e) => {
                result = Err(e);
                break;
            }
            Ok(Err(e)) => {
                // the item's writes were undone; note the failure, keep its record and flag as they were
                let removed = item(&app.db, ent, pid).ok().flatten().map(|i| i.removed).unwrap_or(false);
                if let Err(e) = save_item(&app.db, ent, pid, None, removed, Some(&e.2)) {
                    result = Err(e);
                    break;
                }
                report.failed.push((pid.clone(), e.2));
            }
            Err(e) => {
                result = Err(crate::dberr(e));
                break;
            }
        }
    }
    crate::set_ctx(&saved.0, &saved.1);
    result.map(|_| report)
}

/// Applies a batch, then saves its position: only when every item is done.
pub fn apply_batch(app: &App, ent: &str, batch: &Batch) -> Result<Report, ApiErr> {
    let report = apply(app, ent, &batch.changes)?;
    if !batch.position.is_empty() {
        app.db
            .transaction(|| -> Result<(), ApiErr> {
                for (k, v) in &batch.position {
                    app.db
                        .execute(
                            "INSERT INTO _connector_state (entity, key, value) VALUES (?1, ?2, ?3) ON CONFLICT (entity, key) DO UPDATE SET value = ?3",
                            params![ent, k, v],
                        )
                        .map_err(crate::dberr)?;
                }
                Ok(())
            })
            .map_err(crate::dberr)??;
    }
    Ok(report)
}

/// One pull with the puller this build has for the entity's connector (see
/// `pull_with`). A build without one validates the contract but does not sync.
pub fn pull_once(app: &App, ent: &str) -> Result<(Report, bool), ApiErr> {
    let (_, conn) = target(app, ent)?;
    let p = puller(conn.name()).ok_or_else(|| (501, "connector_not_synced", format!("this build does not sync `{}`: {} records can only be ingested from a file here", conn.name(), ent), None))?;
    pull_with(app, ent, p)
}

/// The failed items of an entity, oldest first, at most `limit`.
pub fn failed_ids(db: &Connection, ent: &str, limit: usize) -> Result<Vec<String>, ApiErr> {
    db.prepare("SELECT provider_id FROM _connector_items WHERE entity = ?1 AND error IS NOT NULL ORDER BY last_seen, provider_id LIMIT ?2")
        .map_err(crate::dberr)?
        .query_map(params![ent, limit as i64], |r| r.get::<_, String>(0))
        .map_err(crate::dberr)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(crate::dberr)
}

/// One pull, no loop: on the first pull of a run (the last batch said nothing
/// more was waiting), the items that failed before are asked for again (at
/// most `RETRY_PER_PULL`); then the next batch from the saved position.
/// The caller decides when to ask again (`more` in the result).
pub fn pull_with(app: &App, ent: &str, p: &dyn Puller) -> Result<(Report, bool), ApiErr> {
    let (edef, _) = target(app, ent)?;
    let mut options = edef.get("source").and_then(|s| s.as_object()).cloned().unwrap_or_default();
    options.remove("connector");
    let failed = |e: String| (502, "connector_failed", e, None);
    let mut report = Report::default();
    // failed items are asked for again once per run: on its first pull, not on each page of it
    let run_going = all_state(&app.db, ent)?.get(MORE_KEY).map(|m| m == "1").unwrap_or(false);
    let retry = if run_going { vec![] } else { failed_ids(&app.db, ent, RETRY_PER_PULL)? };
    if !retry.is_empty() {
        let again = p.fetch(ent, &options, &retry, &|id: &str| is_filed(&app.db, ent, id)).map_err(failed)?;
        report.add(apply(app, ent, &again)?);
    }
    // items marked to be read again, the same way; counted as failed only if reading one fails
    let reread = if run_going { vec![] } else { reread_ids(&app.db, ent, REREAD_PER_RUN)? };
    if !reread.is_empty() {
        let again = p.fetch(ent, &options, &reread, &|id: &str| is_filed(&app.db, ent, id)).map_err(failed)?;
        report.add(apply(app, ent, &again)?);
        // one the source did not give back is not asked for again and again
        for id in &reread {
            app.db.execute("UPDATE _connector_items SET reread = 0 WHERE entity = ?1 AND provider_id = ?2", params![ent, id]).map_err(crate::dberr)?;
        }
    }
    let mut batch = p.next(ent, &options, &position(&app.db, ent)?, &|id: &str| is_filed(&app.db, ent, id)).map_err(failed)?;
    batch.position.retain(|k, _| k != MORE_KEY);
    let more = batch.more;
    batch.position.insert(MORE_KEY.into(), if more { "1" } else { "0" }.into());
    report.add(apply_batch(app, ent, &batch)?);
    Ok((report, more))
}

fn apply_one(app: &App, ent: &str, edef: &Value, conn: &dyn Connector, who: &Actor, ch: &Change, uploaded: &mut Vec<String>) -> Result<Outcome, ApiErr> {
    let db = &app.db;
    let (pid, facts, removing) = match ch {
        Change::Upsert { id, facts } => (id, Some(facts), false),
        Change::Remove { id } => (id, None, true),
        // recorded as the item's failure by the caller; its record and flag stay as they are
        Change::Failed { error, .. } => return Err((422, "source_failed", error.clone(), None)),
    };
    if pid.trim().is_empty() {
        return Err((422, "invalid_change", "a change needs the item's provider id".into(), None));
    }
    let known = item(db, ent, pid)?;
    // the record it made, if it is still there
    let current = match known.as_ref().and_then(|i| i.record_id.as_deref()) {
        Some(rid) => crate::get_one(db, ent, rid).ok(),
        None => None,
    };
    let path = |rid: &str| format!("/api/v1/records/{}/{}", ent, crate::path_encode(rid));
    let mapped: Vec<_> = from_fields(edef).into_iter().filter(|(_, _, f)| sending::result_fact(edef, f).is_none()).collect();
    if removing {
        let Some(cur) = current else {
            // an item that failed before it ever made a record: nothing to keep, nothing to retry
            if known.is_some() {
                save_item(db, ent, pid, None, true, None)?;
            }
            return Ok(Outcome::Skipped);
        };
        let rid = cur["id"].as_str().unwrap_or_default().to_string();
        if known.as_ref().map(|i| i.removed).unwrap_or(false) {
            save_item(db, ent, pid, Some(&rid), true, None)?;
            return Ok(Outcome::Unchanged);
        }
        let mut body = Map::new();
        for (fname, fdef, fact) in &mapped {
            if *fact == REMOVED && !same(fdef, Some(&json!(true)), cur.get(*fname)) {
                body.insert((*fname).clone(), json!(true));
            }
        }
        if !body.is_empty() {
            crate::handle(db, &app.contract, who, "PATCH", &path(&rid), &Value::Object(body).to_string())?;
        }
        save_item(db, ent, pid, Some(&rid), true, None)?;
        return Ok(Outcome::Removed);
    }
    let facts = facts.expect("an upsert has facts");
    for k in facts.keys() {
        if k == REMOVED || !conn.facts().iter().any(|f| f.name == k) {
            return Err((422, "unknown_fact", format!("`{}` is not a fact of `{}`", k, conn.name()), None));
        }
    }
    let mut body = Map::new();
    for (fname, fdef, fact) in &mapped {
        let value = if *fact == REMOVED {
            json!(false)
        } else {
            match facts.get(*fact) {
                Some(v) => v.clone(),
                None => continue,
            }
        };
        if fdef.get("type").and_then(|t| t.as_str()) == Some("file") {
            let multiple = fdef.get("multiple").and_then(|m| m.as_bool()) == Some(true);
            let wanted = file_facts(fname, &value)?;
            let have = current.as_ref().map(|c| attached(db, c.get(*fname))).unwrap_or_default();
            let same_files = wanted.iter().map(|f| (crate::files::clean_name(&f.0), f.3.clone())).collect::<Vec<_>>() == have;
            if current.is_some() && same_files {
                continue;
            }
            if current.is_none() && wanted.is_empty() {
                continue;
            }
            let mut ids = vec![];
            for (name, mime, bytes, _) in &wanted {
                let up = crate::files::upload(app, who, name, mime, bytes)?;
                uploaded.extend(up["id"].as_str().map(String::from));
                ids.push(up["id"].clone());
            }
            let v = if multiple { Value::Array(ids) } else { ids.into_iter().next().unwrap_or(Value::Null) };
            body.insert((*fname).clone(), v);
            continue;
        }
        if let Some(cur) = &current {
            if same(fdef, Some(&value), cur.get(*fname)) {
                continue;
            }
        }
        body.insert((*fname).clone(), value);
    }
    match current {
        None => {
            let (_, rec) = crate::handle(db, &app.contract, who, "POST", &format!("/api/v1/records/{}", ent), &Value::Object(body).to_string())?;
            let rid = rec["id"].as_str().unwrap_or_default().to_string();
            save_item(db, ent, pid, Some(&rid), false, None)?;
            Ok(Outcome::Created)
        }
        Some(cur) => {
            let rid = cur["id"].as_str().unwrap_or_default().to_string();
            let was_removed = known.as_ref().map(|i| i.removed).unwrap_or(false);
            let changed = !body.is_empty();
            if changed {
                crate::handle(db, &app.contract, who, "PATCH", &path(&rid), &Value::Object(body).to_string())?;
            }
            save_item(db, ent, pid, Some(&rid), false, None)?;
            Ok(if changed || was_removed { Outcome::Updated } else { Outcome::Unchanged })
        }
    }
}

/// A file fact's value as (name, mime, bytes, sha256): `{name, mime, data}`
/// with `data` in base64, or a list of them; `null` is none.
type FileFact = (String, String, Vec<u8>, String);

fn file_facts(field: &str, v: &Value) -> Result<Vec<FileFact>, ApiErr> {
    let bad = || (422, "invalid_file_fact", format!("`{}`: a file is {{name, mime, data}} with data in base64", field), Some(field.to_string()));
    let list: Vec<&Value> = match v {
        Value::Null => vec![],
        Value::Array(a) => a.iter().collect(),
        x => vec![x],
    };
    list.into_iter()
        .map(|f| {
            let name = f.get("name").and_then(|n| n.as_str()).filter(|n| !n.trim().is_empty()).ok_or_else(bad)?;
            let mime = f.get("mime").and_then(|n| n.as_str()).unwrap_or("application/octet-stream");
            let bytes = f.get("data").and_then(|d| d.as_str()).and_then(crate::push::b64url_decode).ok_or_else(bad)?;
            let sha: String = Sha256::digest(&bytes).iter().map(|b| format!("{:02x}", b)).collect();
            Ok((name.to_string(), mime.to_string(), bytes, sha))
        })
        .collect()
}

/// The files a field holds now, as (name, sha256), in order.
fn attached(db: &Connection, v: Option<&Value>) -> Vec<(String, String)> {
    crate::files::ids_in(v)
        .iter()
        .map(|id| {
            db.query_row("SELECT name, sha256 FROM _files WHERE id = ?1", params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))
                .unwrap_or_default()
        })
        .collect()
}

/// Reads a file of changes (`keelson connector ingest`): a list, or
/// `{"changes": [...]}`, of `{"id": "...", "facts": {...}}` (an upsert) and
/// `{"id": "...", "removed": true}` (a removal). Nothing is applied when any
/// entry is malformed.
pub fn parse_changes(v: &Value) -> Result<Vec<Change>, String> {
    let list = match v {
        Value::Array(a) => a,
        Value::Object(o) => o.get("changes").and_then(|c| c.as_array()).ok_or("the file must be a list of changes, or {\"changes\": [...]}")?,
        _ => return Err("the file must be a list of changes, or {\"changes\": [...]}".into()),
    };
    let mut out = vec![];
    for (i, c) in list.iter().enumerate() {
        let at = format!("change {}", i + 1);
        let o = c.as_object().ok_or_else(|| format!("{}: must be an object", at))?;
        if let Some(k) = o.keys().find(|k| !["id", "facts", "removed"].contains(&k.as_str())) {
            return Err(format!("{}: `{}` is not part of a change (use id, facts, removed)", at, k));
        }
        let id = o.get("id").and_then(|i| i.as_str()).filter(|i| !i.trim().is_empty()).ok_or_else(|| format!("{}: `id` (the provider's id of the item) is missing", at))?;
        match (o.get("removed"), o.get("facts")) {
            (Some(Value::Bool(true)), None) => out.push(Change::Remove { id: id.to_string() }),
            (None, Some(Value::Object(f))) => out.push(Change::Upsert { id: id.to_string(), facts: f.clone() }),
            _ => return Err(format!("{}: give either `facts` (an object) or `removed: true`", at)),
        }
    }
    Ok(out)
}

/// A connector for tests only, named so no real contract would use it. It
/// gives a few facts of each kind, and its batches are queued by the test
/// (per thread).
pub mod testing {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    pub const NAME: &str = "test.items";

    pub struct TestConnector;

    static FACTS: [Fact; 9] = [
        Fact { name: "title", kind: FactType::Text, always: true },
        Fact { name: "note", kind: FactType::Text, always: false },
        Fact { name: "sender", kind: FactType::Email, always: false },
        Fact { name: "at", kind: FactType::Datetime, always: true },
        Fact { name: "direction", kind: FactType::Enum(&["IN", "OUT"]), always: true },
        Fact { name: "size", kind: FactType::Number, always: false },
        Fact { name: "flagged", kind: FactType::Bool, always: false },
        Fact { name: "files", kind: FactType::File { multiple: true }, always: false },
        Fact { name: REMOVED, kind: FactType::Bool, always: true },
    ];

    thread_local! {
        static QUEUE: RefCell<VecDeque<Result<Batch, String>>> = const { RefCell::new(VecDeque::new()) };
        static ASKED: RefCell<Vec<BTreeMap<String, String>>> = const { RefCell::new(Vec::new()) };
        static FETCHES: RefCell<VecDeque<Vec<Change>>> = const { RefCell::new(VecDeque::new()) };
        static FETCHED: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
    }

    /// Queue what the next `fetch` call returns (this thread only).
    pub fn queue_fetch(c: Vec<Change>) {
        FETCHES.with(|q| q.borrow_mut().push_back(c));
    }

    /// The ids `fetch` was asked for so far (this thread only).
    pub fn fetched() -> Vec<Vec<String>> {
        FETCHED.with(|a| a.borrow().clone())
    }

    /// Queue what the next `next` call returns (this thread only).
    pub fn queue(b: Result<Batch, String>) {
        QUEUE.with(|q| q.borrow_mut().push_back(b));
    }

    /// The positions `next` was called with so far (this thread only).
    pub fn asked() -> Vec<BTreeMap<String, String>> {
        ASKED.with(|a| a.borrow().clone())
    }

    impl Connector for TestConnector {
        fn name(&self) -> &'static str {
            NAME
        }
        fn facts(&self) -> &'static [Fact] {
            &FACTS
        }
        fn check_options(&self, options: &Map<String, Value>) -> Vec<String> {
            let mut errs = vec![];
            for (k, v) in options {
                match k.as_str() {
                    "channel" if v.is_string() => {}
                    "channel" => errs.push("`channel` must be text".into()),
                    _ => errs.push(format!("`{}` is not an option of {} (it takes: channel)", k, NAME)),
                }
            }
            errs
        }
    }

    pub struct TestPuller;

    impl Puller for TestPuller {
        fn connector(&self) -> &'static str {
            NAME
        }
        fn next(&self, _entity: &str, _options: &Map<String, Value>, position: &BTreeMap<String, String>, _filed: Filed) -> Result<Batch, String> {
            ASKED.with(|a| a.borrow_mut().push(position.clone()));
            QUEUE.with(|q| q.borrow_mut().pop_front()).unwrap_or_else(|| Ok(Batch::default()))
        }
        fn fetch(&self, _entity: &str, _options: &Map<String, Value>, ids: &[String], _filed: Filed) -> Result<Vec<Change>, String> {
            FETCHED.with(|a| a.borrow_mut().push(ids.to_vec()));
            Ok(FETCHES.with(|q| q.borrow_mut().pop_front()).unwrap_or_default())
        }
    }

    pub static CONNECTOR: TestConnector = TestConnector;
    pub static PULLER: TestPuller = TestPuller;

    /// Adds the test connector and its puller to this build (tests call it before loading a contract).
    pub fn register() {
        super::register(&CONNECTOR);
        super::register_puller(&PULLER);
    }
}
