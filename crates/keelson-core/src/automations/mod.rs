//! Automations: "when this happens, do that", with no one clicking.
//!
//! ```yaml
//! roles:
//!   ops_bot: { title: Automations }
//! automations:
//!   won_followup:
//!     title: Follow up a won deal
//!     run_as: ops_bot
//!     when: { entity: Deal, moves: { to: Won } }
//!     if: "amount > 50000"
//!     do:
//!       - create: { entity: Task, data: { deal: "id", title: "'Kick-off for ' + name" } }
//! ```
//!
//! - **Triggers** (`when`): `created: true`, `changed: [fields]` (or `true`
//!   for any stored field), `moves: <move name>` or `moves: { to: <state> }`.
//!   Date and schedule triggers come in a later version.
//! - **Actions** (`do`, in order): `update: { set }` on the record,
//!   `update: { record: <part_of field>, set }` on its parent, `move: <name>`
//!   (with `record:` for the parent), `create: { entity, data }`, `notify`,
//!   and `for_each: { entity, via, where, do }`: the same `update`, `move`
//!   and `notify` on each record of `entity` whose ref `via` points at the
//!   record that fired (and `where` holds), each record's step on its own,
//!   refusals recorded per record (`_automation_children`). Every value is an
//!   expression worked out on the record that fired (in a `for_each`, on the
//!   linked record), as it is when the action runs.
//! - **The queue.** A write that fires an automation adds a row to
//!   `_automation_runs` as the last statement of its own transaction, keyed by
//!   (automation, entity, id, record version): a retried request queues
//!   nothing twice, while a deal won twice fires twice.
//! - **Running** (`run.rs`): each action is an ordinary request through
//!   `handle`, made by the actor `automation:<name>` holding only the
//!   `run_as` role, so every rule, access check and audit row applies.
use crate::auth::{Actor, Scope};
use crate::db::Db as Connection;
use crate::{params, ApiErr};
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};

mod check;
pub mod clock;
pub mod run;

pub use check::check;
pub(crate) use check::reads;
pub use run::{run_due, Slice};

/// The queue and the pause switches. The switches live outside the contract:
/// pausing is an operational decision, not a change to the app.
pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _automation_runs (id TEXT PRIMARY KEY, automation TEXT NOT NULL, entity TEXT NOT NULL, record_id TEXT NOT NULL, \"trigger\" TEXT NOT NULL, \"key\" TEXT NOT NULL UNIQUE, due_at BIGINT NOT NULL, step INTEGER NOT NULL DEFAULT 0, attempts INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, error TEXT, error_count INTEGER NOT NULL DEFAULT 0, contract_version INTEGER, fired_by TEXT, depth INTEGER NOT NULL DEFAULT 1, root TEXT NOT NULL, def_hash TEXT, named TEXT, created_at TEXT, updated_at TEXT);
CREATE INDEX IF NOT EXISTS kq_automation_runs_due ON _automation_runs (status, due_at);
CREATE INDEX IF NOT EXISTS kq_automation_runs_root ON _automation_runs (root);
CREATE INDEX IF NOT EXISTS kq_automation_runs_record ON _automation_runs (entity, record_id, automation);
CREATE INDEX IF NOT EXISTS kq_automation_runs_recent ON _automation_runs (automation, updated_at);
CREATE TABLE IF NOT EXISTS _automation_settings (name TEXT PRIMARY KEY, paused INTEGER NOT NULL DEFAULT 0, updated_at TEXT, updated_by TEXT, armed_hash TEXT, armed_from BIGINT, last_slot BIGINT, scan_slot BIGINT, scan_cursor TEXT);
CREATE TABLE IF NOT EXISTS _automation_children (run_id TEXT NOT NULL, step INTEGER NOT NULL, entity TEXT NOT NULL, record_id TEXT NOT NULL, root TEXT NOT NULL, status TEXT NOT NULL, error TEXT, writes INTEGER NOT NULL DEFAULT 0, updated_at TEXT, PRIMARY KEY (run_id, step, entity, record_id));
CREATE INDEX IF NOT EXISTS kq_automation_children_root ON _automation_children (root);";

/// Columns added since the first build of these tables, for databases that have it.
pub const MIGRATIONS: [&str; 8] = [
    "ALTER TABLE _automation_runs ADD COLUMN def_hash TEXT",
    // replaced by kq_automation_runs_recent: counting a minute's runs must not read an automation's whole history
    "DROP INDEX IF EXISTS kq_automation_runs_automation",
    "ALTER TABLE _automation_settings ADD COLUMN armed_hash TEXT",
    "ALTER TABLE _automation_settings ADD COLUMN armed_from BIGINT",
    "ALTER TABLE _automation_settings ADD COLUMN last_slot BIGINT",
    "ALTER TABLE _automation_settings ADD COLUMN scan_slot BIGINT",
    "ALTER TABLE _automation_settings ADD COLUMN scan_cursor TEXT",
    // the records a run's `create ... as: <name>` steps made, by name
    "ALTER TABLE _automation_runs ADD COLUMN named TEXT",
];

/// How long a chain of automations may grow: a person's change fires runs
/// at depth 1, a write made by one of those fires runs at depth 2, and so on.
pub const MAX_DEPTH: i64 = 5;

/// The most writes all the runs started by one person's change may make.
pub const MAX_WRITES: i64 = 100;

/// The most linked records one `for_each` action goes through in a run.
pub const MAX_CHILDREN: usize = 50;

/// Has this run begun: made an action, or a step of a `for_each` for some of
/// its records? From then on it continues only the definition it started with.
pub fn started(db: &Connection, run_id: &str, step: i64) -> bool {
    step > 0 || db.query_row("SELECT COUNT(*) FROM _automation_children WHERE run_id = ?1", params![run_id], |r| r.get::<_, i64>(0)).map(|n| n > 0).unwrap_or(false)
}

/// What the `for_each` actions of a run did, record by record: counts per
/// status and each record (the error to admins only), or null for a run with
/// none.
pub fn children(db: &Connection, run_id: &str, all_data: bool) -> Value {
    let Ok(mut st) = db.prepare("SELECT step, entity, record_id, status, error FROM _automation_children WHERE run_id = ?1 ORDER BY step, updated_at, record_id") else { return Value::Null };
    let rows: Vec<(i64, String, String, String, Option<String>)> = st
        .query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return Value::Null;
    }
    let count = |s: &str| rows.iter().filter(|r| r.3 == s).count();
    let items: Vec<Value> = rows
        .iter()
        .map(|(step, ent, id, status, error)| {
            json!({"step": step, "entity": ent, "record_id": id, "status": status,
                "error": error.as_ref().map(|e| if all_data { e.clone() } else { "(the message is shown to admins only)".to_string() })})
        })
        .collect();
    json!({"done": count("done"), "failed": count("failed"), "skipped": count("skipped"), "items": items})
}

/// Every automation in the contract, by name.
pub fn all(contract: &Value) -> Vec<(&String, &Value)> {
    contract.get("automations").and_then(|a| a.as_object()).map(|m| m.iter().collect()).unwrap_or_default()
}

/// One automation of the live contract.
pub fn get<'a>(contract: &'a Value, name: &str) -> Option<&'a Value> {
    contract.get("automations").and_then(|a| a.get(name))
}

/// The entity an automation watches (`when`) or goes through (`for`).
pub fn entity_of(def: &Value) -> &str {
    def.pointer("/when/entity").or_else(|| def.pointer("/for/entity")).and_then(|e| e.as_str()).unwrap_or("")
}

/// What fires an automation.
#[derive(Debug, PartialEq)]
pub enum Trigger<'a> {
    Created,
    /// `None`: any stored field.
    Changed(Option<Vec<&'a str>>),
    /// A move by name.
    Move(&'a str),
    /// Any move that reaches this state.
    Reach(&'a Value),
}

pub fn trigger(def: &Value) -> Option<Trigger<'_>> {
    let when = def.get("when")?;
    if when.get("created") == Some(&Value::Bool(true)) {
        return Some(Trigger::Created);
    }
    match when.get("changed") {
        Some(Value::Bool(true)) => return Some(Trigger::Changed(None)),
        Some(Value::Array(a)) => return Some(Trigger::Changed(Some(a.iter().filter_map(|f| f.as_str()).collect()))),
        _ => {}
    }
    match when.get("moves")? {
        Value::String(name) => Some(Trigger::Move(name)),
        m => m.get("to").map(Trigger::Reach),
    }
}

/// The trigger in words, as a run records it ("moves to Won").
pub fn trigger_label(def: &Value) -> String {
    if let Some(e) = def.get("every").and_then(|e| e.as_str()) {
        return format!("every {}", e);
    }
    if let Some(dt) = clock::date_trigger(def) {
        let w = &def["when"];
        return match (w.get("before"), w.get("after")) {
            (Some(b), _) => format!("{} before {}", b.as_str().unwrap_or("?"), dt.field),
            (_, Some(a)) => format!("{} after {}", a.as_str().unwrap_or("?"), dt.field),
            _ => format!("on {}", dt.field),
        };
    }
    match trigger(def) {
        Some(Trigger::Created) => "created".into(),
        Some(Trigger::Changed(None)) => "changed".into(),
        Some(Trigger::Changed(Some(f))) => format!("changed {}", f.join(", ")),
        Some(Trigger::Move(n)) => format!("moves {}", n),
        Some(Trigger::Reach(s)) => format!("moves to {}", s.as_str().unwrap_or("?")),
        None => "?".into(),
    }
}

/// The actor an automation acts as: its own name, only its `run_as` role, no
/// account (so nothing can be filled with "the person acting") and never an
/// admin.
pub fn actor(name: &str, def: &Value) -> Actor {
    let roles = def.get("run_as").and_then(|r| r.as_str()).map(|r| vec![r.to_string()]).unwrap_or_default();
    Actor { via: crate::auth::Via::System, client: Some(name.to_string()), owner: None, name: format!("automation:{}", name), scope: Scope::Use, roles, all_data: false, key: true }
}

// ---- what a write fires

/// One record written: as it was before (`None`: created), as it is now, the
/// moves made and its version after the write. In a batch, all the writes to
/// one record are folded into one event (first `old`, last `new`).
#[derive(Clone, Debug)]
pub struct Event {
    pub entity: String,
    pub id: String,
    pub old: Option<Value>,
    pub new: Value,
    pub moves: Vec<Value>,
    pub version: i64,
}

/// The run a write is made by, so the runs it fires continue its chain.
#[derive(Clone, Debug)]
pub struct Chain {
    pub root: String,
    pub depth: i64,
    /// The person whose change started the chain.
    pub fired_by: Option<String>,
}

/// A fingerprint of what an automation does (its title aside). A run records
/// the one it started with: once it has made an action, it continues only
/// that definition, since its step counts that list's actions.
pub fn def_hash(def: &Value) -> String {
    use sha2::{Digest, Sha256};
    let mut d = def.clone();
    if let Some(o) = d.as_object_mut() {
        o.remove("title");
    }
    Sha256::digest(canonical(&d).as_bytes()).iter().take(12).map(|b| format!("{:02x}", b)).collect()
}

/// JSON text with every map's keys in order, so the same definition written
/// in another order has the same fingerprint.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            format!("{{{}}}", keys.iter().map(|k| format!("{}:{}", Value::String(k.to_string()), canonical(&m[*k]))).collect::<Vec<_>>().join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

thread_local! {
    static CHAIN: RefCell<Option<Chain>> = const { RefCell::new(None) };
    /// Writes of a running batch, fired together when it commits.
    static PENDING: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    /// Something was queued since the host last asked.
    static QUEUED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn set_chain(c: Option<Chain>) {
    CHAIN.with(|x| *x.borrow_mut() = c);
}

/// Did a request queue a run since the last call? The host then wakes its runner.
pub fn take_queued() -> bool {
    QUEUED.with(|q| q.replace(false))
}

/// Marks that runs are waiting (the host's runner is woken after the request).
pub fn mark_queued() {
    QUEUED.with(|q| q.set(true));
}

/// Called by the write path as the last statement of a write's transaction.
/// Outside a batch the runs are queued now; in a batch, when it commits.
#[allow(clippy::too_many_arguments)]
pub fn on_write(db: &Connection, contract: &Value, ent: &str, id: &str, old: Option<&Value>, new: &Map<String, Value>, mv: Option<&Value>, version: i64) -> Result<(), ApiErr> {
    if !all(contract).iter().any(|(_, d)| entity_of(d) == ent) {
        return Ok(());
    }
    let ev = Event { entity: ent.into(), id: id.into(), old: old.cloned(), new: Value::Object(new.clone()), moves: mv.into_iter().cloned().collect(), version };
    if crate::parts::deferring() {
        PENDING.with(|p| p.borrow_mut().push(ev));
        return Ok(());
    }
    queue(db, contract, &ev)
}

/// At the end of a batch, inside its transaction: fire from each record's
/// final state, once per automation and record.
pub fn flush_batch(db: &Connection, contract: &Value) -> Result<(), ApiErr> {
    let events = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    let mut folded: Vec<Event> = vec![];
    for ev in events {
        match folded.iter_mut().find(|f| f.entity == ev.entity && f.id == ev.id) {
            Some(f) => {
                f.new = ev.new;
                f.version = ev.version;
                f.moves.extend(ev.moves);
            }
            None => folded.push(ev),
        }
    }
    for ev in &folded {
        queue(db, contract, ev)?;
    }
    Ok(())
}

/// Forgets the writes of a batch that did not commit.
pub fn discard_batch() {
    PENDING.with(|p| p.borrow_mut().clear());
}

/// Does this write fire this trigger?
pub fn fires(edef: &Value, t: &Trigger, ev: &Event) -> bool {
    match (t, &ev.old) {
        (Trigger::Created, old) => old.is_none(),
        (Trigger::Changed(fields), Some(old)) => {
            let stored: Vec<&String> = edef.get("fields").and_then(|f| f.as_object()).map(|f| f.keys().collect()).unwrap_or_default();
            let differs = |f: &str| old.get(f).unwrap_or(&Value::Null) != ev.new.get(f).unwrap_or(&Value::Null);
            match fields {
                Some(list) => list.iter().any(|f| differs(f)),
                None => stored.iter().any(|f| differs(f)),
            }
        }
        // in a batch a record may be created and moved: the move still counts
        (Trigger::Move(name), _) => ev.moves.iter().any(|m| m.get("name").and_then(|n| n.as_str()) == Some(name)),
        (Trigger::Reach(state), _) => ev.moves.iter().any(|m| m.get("to") == Some(*state)),
        _ => false,
    }
}

/// Queues a run of every automation `ev` fires.
fn queue(db: &Connection, contract: &Value, ev: &Event) -> Result<(), ApiErr> {
    let Some(edef) = contract.get("entities").and_then(|e| e.get(&ev.entity)) else { return Ok(()) };
    let chain = CHAIN.with(|c| c.borrow().clone());
    for (name, def) in all(contract) {
        if entity_of(def) == ev.entity && clock::date_trigger(def).is_some() {
            clock::on_write(db, contract, name, def, ev)?;
            continue;
        }
        if entity_of(def) != ev.entity || !trigger(def).map(|t| fires(edef, &t, ev)).unwrap_or(false) || paused(db, name) {
            continue;
        }
        queue_one(db, name, def, ev, chain.as_ref())?;
    }
    Ok(())
}

fn queue_one(db: &Connection, name: &str, def: &Value, ev: &Event, chain: Option<&Chain>) -> Result<(), ApiErr> {
    // a chained run names the person whose change started the chain
    let (root, depth, fired_by) = match chain {
        Some(c) => (c.root.clone(), c.depth + 1, c.fired_by.clone()),
        None => (format!("{}/{}/v{}", ev.entity, ev.id, ev.version), 1, Some(crate::ctx().0)),
    };
    // within one chain, an automation never fires again on the same record
    if chain.is_some() {
        let seen: i64 = db
            .query_row("SELECT COUNT(*) FROM _automation_runs WHERE root = ?1 AND automation = ?2 AND entity = ?3 AND record_id = ?4", params![root, name, ev.entity, ev.id], |r| r.get(0))
            .map_err(crate::dberr)?;
        if seen > 0 {
            return Ok(());
        }
    }
    let (status, error) = if depth > MAX_DEPTH {
        ("failed", Some(format!("not run: a chain of automations may be at most {} deep", MAX_DEPTH)))
    } else {
        ("queued", None)
    };
    let run = NewRun {
        name,
        def,
        entity: &ev.entity,
        id: &ev.id,
        key: format!("{}/{}/{}/v{}", name, ev.entity, ev.id, ev.version),
        due_at: crate::unix_millis() as i64,
        status,
        error,
        fired_by,
        depth,
        root,
        trigger: None,
    };
    insert_run(db, &run).map(|_| ())
}

/// A run to queue.
pub struct NewRun<'a> {
    pub name: &'a str,
    pub def: &'a Value,
    pub entity: &'a str,
    pub id: &'a str,
    pub key: String,
    pub due_at: i64,
    pub status: &'a str,
    pub error: Option<String>,
    pub fired_by: Option<String>,
    pub depth: i64,
    pub root: String,
    /// What fired it, in words, when not the automation's trigger (`run_existing`).
    pub trigger: Option<String>,
}

impl<'a> NewRun<'a> {
    /// A run the clock fires (a date or a schedule slot): the start of its own chain.
    pub fn timed(name: &'a str, def: &'a Value, entity: &'a str, id: &'a str, key: String, due_at: i64) -> NewRun<'a> {
        NewRun { name, def, entity, id, root: key.clone(), key, due_at, status: "queued", error: None, fired_by: Some("clock".into()), depth: 1, trigger: None }
    }
}

/// Adds a run unless one with its key exists. Returns how many were added.
pub fn insert_run(db: &Connection, r: &NewRun) -> Result<usize, ApiErr> {
    let t = crate::now();
    let n = db
        .execute(
            "INSERT INTO _automation_runs (id, automation, entity, record_id, \"trigger\", \"key\", due_at, status, error, error_count, contract_version, fired_by, depth, root, def_hash, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16) ON CONFLICT (\"key\") DO NOTHING",
            params![
                format!("run_{}", crate::new_id()),
                r.name,
                r.entity,
                r.id,
                r.trigger.clone().unwrap_or_else(|| trigger_label(r.def)),
                r.key,
                r.due_at,
                r.status,
                r.error,
                if r.error.is_some() { 1 } else { 0 },
                crate::changes::current_version(db),
                r.fired_by,
                r.depth,
                r.root,
                def_hash(r.def),
                t
            ],
        )
        .map_err(crate::dberr)?;
    if n > 0 && r.status == "queued" {
        mark_queued();
    }
    Ok(n)
}

// ---- change review

/// For a change's report: automations added, changed and removed. A new
/// automation, or one that now acts as another role, is flagged as an access
/// change: it changes records with that role's rights, with no one clicking.
pub fn review(old: &Value, new: &Value) -> (Vec<Value>, Vec<String>) {
    let (mut lines, mut impact) = (vec![], vec![]);
    let line = |kind: &str, text: String| json!({"kind": kind, "text": text});
    let role = |d: &Value| d.get("run_as").and_then(|r| r.as_str()).unwrap_or("?").to_string();
    for (name, def) in all(new) {
        let before = get(old, name);
        match before {
            None if def.get("every").is_some() => lines.push(line("automation_added", format!("Add automation {} ({} for {})", name, trigger_label(def), entity_of(def)))),
            None => lines.push(line("automation_added", format!("Add automation {} (when {} {})", name, entity_of(def), trigger_label(def)))),
            Some(o) if o != def => lines.push(line("automation_changed", format!("Change automation {}", name))),
            _ => {}
        }
        // `shares`: fields some readers of what it writes cannot read, shown to them on purpose
        let shares = |d: &Value| -> Vec<String> { d.get("shares").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
        let (was, now) = (before.map(shares).unwrap_or_default(), shares(def));
        if was != now {
            let ent = entity_of(def);
            let text = if now.is_empty() {
                format!("{} no longer shares fields of {} beyond who may read them", name, ent)
            } else {
                let fields: Vec<String> = now.iter().map(|f| format!("{}.{}", ent, f)).collect();
                format!("{} now shares {} with everyone who can read the {} records it {}", name, and_list(&fields), and_list(&written_entities(def)), "creates or changes")
            };
            lines.push(line("access_changed", text.clone()));
            if !now.is_empty() {
                impact.push(text);
            }
        }
        // `let`: the named values it works out, by name (the definitions are in the contract)
        let lets = |d: &Value| -> Vec<String> { d.get("let").and_then(|l| l.as_object()).map(|m| m.keys().cloned().collect()).unwrap_or_default() };
        if before.map(|b| b.get("let")) != Some(def.get("let")) && def.get("let").is_some() {
            lines.push(line("automation_changed", format!("{} works out named values first: {}", name, and_list(&lets(def)))));
        }
        if before.map(role) != Some(role(def)) {
            lines.push(line("access_changed", format!("Automation {} acts as role {}", name, role(def))));
            impact.push(format!("automation {} will create and change records with the rights of role {}, with no one clicking", name, role(def)));
        }
    }
    for (name, _) in all(old).into_iter().filter(|(n, _)| get(new, n).is_none()) {
        lines.push(line("automation_removed", format!("Remove automation {} (its queued runs are cancelled)", name)));
    }
    (lines, impact)
}

/// "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => "no".into(),
        [a] => a.clone(),
        _ => format!("{} and {}", items[..items.len() - 1].join(", "), items[items.len() - 1]),
    }
}

/// The entities an automation writes: the one that fired (update, move), those
/// it creates, its `part_of` parents and the records a for_each reaches.
fn written_entities(def: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut add = |e: &str| {
        if !e.is_empty() && !out.iter().any(|x| x == e) {
            out.push(e.to_string());
        }
    };
    for a in def.get("do").and_then(|d| d.as_array()).into_iter().flatten() {
        if let Some(e) = a.pointer("/create/entity").and_then(|e| e.as_str()) {
            add(e);
        } else if let Some(e) = a.pointer("/for_each/entity").and_then(|e| e.as_str()) {
            add(e);
            // and the lines its creates make
            for c in a.pointer("/for_each/do").and_then(|d| d.as_array()).into_iter().flatten() {
                if let Some(t) = c.pointer("/create/entity").and_then(|e| e.as_str()) {
                    add(t);
                }
            }
        } else if a.get("update").is_some() || a.get("move").is_some() {
            add(entity_of(def));
        }
    }
    out
}

// ---- pause

/// Is this automation paused (nothing is queued, queued runs wait)?
pub fn paused(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT paused FROM _automation_settings WHERE name = ?1", params![name], |r| r.get::<_, i64>(0)).map(|p| p != 0).unwrap_or(false)
}

/// `PUT /api/v1/automations/{name}/paused` with `{"paused": true|false}`.
pub fn set_paused(db: &Connection, contract: &Value, actor: &Actor, name: &str, body: &Map<String, Value>) -> Result<Value, ApiErr> {
    if get(contract, name).is_none() {
        return Err((404, "not_found", format!("no automation named `{}`", name), None));
    }
    let on = body.get("paused").and_then(|p| p.as_bool()).ok_or((422, "bad_request", "give `paused`: true or false".to_string(), Some("paused".to_string())))?;
    let t = crate::now();
    let changed = db.execute("UPDATE _automation_settings SET paused = ?2, updated_at = ?3, updated_by = ?4 WHERE name = ?1", params![name, on as i64, t, actor.name]).map_err(crate::dberr)?;
    if changed == 0 {
        db.execute("INSERT INTO _automation_settings (name, paused, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4)", params![name, on as i64, t, actor.name]).map_err(crate::dberr)?;
    }
    crate::audit(db, "_automation", name, if on { "pause" } else { "resume" });
    if !on {
        mark_queued(); // runs that waited may go now
    }
    Ok(json!({"name": name, "paused": on}))
}

// ---- admin reads

/// `GET /api/v1/automations`: each automation with its trigger, whether it is
/// paused and how many runs it has in each status.
pub fn list(db: &Connection, contract: &Value) -> Value {
    let mut counts: Map<String, Value> = Map::new();
    if let Ok(mut st) = db.prepare("SELECT automation, status, COUNT(*) FROM _automation_runs GROUP BY automation, status") {
        if let Ok(rows) = st.query_map(params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))) {
            for (a, s, n) in rows.flatten() {
                let entry = counts.entry(a).or_insert_with(|| json!({}));
                entry[s] = json!(n);
            }
        }
    }
    let items: Vec<Value> = all(contract)
        .into_iter()
        .map(|(name, def)| {
            json!({
                "name": name, "title": def.get("title").and_then(|t| t.as_str()).unwrap_or(name), "run_as": def.get("run_as"),
                "entity": entity_of(def), "trigger": trigger_label(def), "actions": def.get("do").and_then(|d| d.as_array()).map(|d| d.len()).unwrap_or(0),
                "paused": paused(db, name), "runs": counts.get(name.as_str()).cloned().unwrap_or_else(|| json!({})),
            })
        })
        .collect();
    json!({ "items": items })
}

const RUN_COLS: &str = "id, automation, entity, record_id, \"trigger\", status, step, attempts, due_at, error, error_count, contract_version, fired_by, depth, root, created_at, updated_at";

fn run_json(r: &crate::db::Row, all_data: bool) -> Result<Value, crate::db::DbErr> {
    let error: Option<String> = r.get(9)?;
    Ok(json!({
        "id": r.get::<_, String>(0)?, "automation": r.get::<_, String>(1)?, "entity": r.get::<_, String>(2)?, "record_id": r.get::<_, String>(3)?,
        "trigger": r.get::<_, String>(4)?, "status": r.get::<_, String>(5)?, "step": r.get::<_, i64>(6)?, "attempts": r.get::<_, i64>(7)?,
        "due_at": crate::iso(r.get::<_, i64>(8)? as u64),
        // an error can quote a stored value: in full only to someone who may read all data
        "error": error.map(|e| if all_data { e } else { "(the message is shown to admins only)".to_string() }),
        "error_count": r.get::<_, i64>(10)?, "contract_version": r.get::<_, Option<i64>>(11)?, "fired_by": r.get::<_, Option<String>>(12)?,
        "depth": r.get::<_, i64>(13)?, "root": r.get::<_, String>(14)?, "created_at": r.get::<_, Option<String>>(15)?, "updated_at": r.get::<_, Option<String>>(16)?,
    }))
}

pub const STATUSES: [&str; 5] = ["queued", "done", "failed", "cancelled", "skipped"];

/// `GET /api/v1/automations/runs`: newest first; `?status=`, `?automation=`,
/// `?limit=` (default 100, at most 500) and `?offset=`.
pub fn runs(db: &Connection, actor: &Actor, query: &str) -> Result<Value, ApiErr> {
    let (mut status, mut automation, mut limit, mut offset) = (String::new(), String::new(), 100i64, 0i64);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (crate::pct(k), crate::pct(v));
        let num = |name: &str| v.parse::<i64>().ok().filter(|n| *n >= 0).ok_or((400, "bad_request", format!("{} must be a number", name), Some(name.to_string())));
        match k.as_str() {
            "status" if STATUSES.contains(&v.as_str()) => status = v,
            "status" => return Err((400, "bad_request", format!("status must be one of {}", STATUSES.join(", ")), Some("status".into()))),
            "automation" => automation = v,
            "limit" => limit = num("limit")?.clamp(1, 500),
            "offset" => offset = num("offset")?,
            other => return Err((400, "unknown_filter", format!("runs take status, automation, limit and offset, not `{}`", other), Some(other.to_string()))),
        }
    }
    let filter = "(?1 = '' OR status = ?1) AND (?2 = '' OR automation = ?2)";
    let total: i64 = db.query_row(&format!("SELECT COUNT(*) FROM _automation_runs WHERE {}", filter), params![status, automation], |r| r.get(0)).map_err(crate::dberr)?;
    let mut st = db.prepare(&format!("SELECT {} FROM _automation_runs WHERE {} ORDER BY created_at DESC, id DESC LIMIT ?3 OFFSET ?4", RUN_COLS, filter)).map_err(crate::dberr)?;
    let mut items: Vec<Value> = st.query_map(params![status, automation, limit, offset], |r| run_json(r, actor.all_data)).map_err(crate::dberr)?.filter_map(|x| x.ok()).collect();
    for it in items.iter_mut() {
        let id = it["id"].as_str().unwrap_or("").to_string();
        it["children"] = children(db, &id, actor.all_data);
    }
    let mut out = json!({"items": items, "total": total});
    if offset + (items_len(&out)) < total {
        out["next_offset"] = json!(offset + items_len(&out));
    }
    Ok(out)
}

fn items_len(v: &Value) -> i64 {
    v["items"].as_array().map(|a| a.len() as i64).unwrap_or(0)
}

/// `POST /api/v1/automations/runs/{id}/retry`: "Run again". A failed or
/// cancelled run is queued again from the step it stopped at; its error and
/// error count stay until it runs.
pub fn retry(db: &Connection, contract: &Value, actor: &Actor, id: &str) -> Result<Value, ApiErr> {
    let (status, automation, step, hash): (String, String, i64, Option<String>) = db
        .query_row("SELECT status, automation, step, def_hash FROM _automation_runs WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|_| (404, "not_found", format!("no automation run `{}`", id), None))?;
    if !matches!(status.as_str(), "failed" | "cancelled") {
        return Err((409, "not_failed", format!("this run is {}; only a failed or cancelled run can be run again", status), None));
    }
    // part way through, it can continue only the definition it started with
    let live = get(contract, &automation).map(def_hash);
    if started(db, id, step) && live != hash {
        return Err((409, "automation_changed", format!("this run had made {} of its actions when the automation was changed or removed, so it cannot continue; the next change to the record fires the new version", step), None));
    }
    db.execute("UPDATE _automation_runs SET status = 'queued', attempts = 0, due_at = ?2, updated_at = ?3 WHERE id = ?1", params![id, crate::unix_millis() as i64, crate::now()])
        .map_err(crate::dberr)?;
    crate::audit(db, "_automation_run", id, "run again");
    mark_queued();
    let mut row = db.query_row(&format!("SELECT {} FROM _automation_runs WHERE id = ?1", RUN_COLS), params![id], |r| run_json(r, actor.all_data)).map_err(crate::dberr)?;
    row["children"] = children(db, id, actor.all_data);
    Ok(row)
}

// ---- run once over existing records

/// How many records one call of `run_existing` goes through, unless it asks for fewer (at most 500).
pub const EXISTING_PAGE: i64 = 200;

/// The trigger a run on an existing record shows.
pub const EXISTING: &str = "existing record";

/// `POST /api/v1/automations/{name}/existing` with `{"after": "<id>", "limit": n}`:
/// runs a `created` automation once on records made before it, a page at a
/// time (by id, after `after`). Each record gets an ordinary queued run, so it
/// runs as the automation's role, its `if` is checked when it starts (a record
/// it would not accept is `skipped`), every write is audited as the
/// automation, and "Run again" works on a failure. A run's key is the
/// automation, its definition and the record: a page queued again, or the
/// whole pass started over, queues nothing twice, so a pass can be stopped and
/// started again; once the automation is changed, a new pass covers every
/// record again. The reply counts this pass's runs by status.
pub fn run_existing(db: &Connection, contract: &Value, actor: &Actor, name: &str, body: &Map<String, Value>) -> Result<Value, ApiErr> {
    let Some(def) = get(contract, name) else { return Err((404, "not_found", format!("no automation named `{}`", name), None)) };
    if trigger(def) != Some(Trigger::Created) {
        return Err((
            422,
            "not_on_created",
            format!("only an automation that fires when a record is created (`when: {{ created: true }}`) can be run on existing records; `{}` fires on {}", name, trigger_label(def)),
            None,
        ));
    }
    if paused(db, name) {
        return Err((409, "paused", format!("`{}` is paused; resume it first", name), None));
    }
    let after = body.get("after").and_then(|a| a.as_str()).unwrap_or("").to_string();
    let limit = match body.get("limit") {
        None | Some(Value::Null) => EXISTING_PAGE,
        Some(v) => v.as_i64().filter(|n| *n >= 1).map(|n| n.min(500)).ok_or((422, "bad_request", "limit must be a whole number from 1 to 500".to_string(), Some("limit".to_string())))?,
    };
    let ent = entity_of(def);
    let ids: Vec<String> = {
        let mut st = db.prepare(&format!("SELECT id FROM \"{}\" WHERE id > ?1 ORDER BY id LIMIT ?2", ent)).map_err(crate::dberr)?;
        st.query_map(params![after, limit], |r| r.get::<_, String>(0)).map_err(crate::dberr)?.flatten().collect()
    };
    let hash = def_hash(def);
    let (mut queued, now) = (0usize, crate::unix_millis() as i64);
    for id in &ids {
        let key = format!("{}/existing/{}/{}/{}", name, hash, ent, id);
        let run = NewRun { name, def, entity: ent, id, root: key.clone(), key, due_at: now, status: "queued", error: None, fired_by: Some(actor.name.clone()), depth: 1, trigger: Some(EXISTING.into()) };
        queued += insert_run(db, &run)?;
    }
    if queued > 0 {
        crate::audit(db, "_automation", name, &format!("run on existing records: {} queued", queued));
    }
    let done = (ids.len() as i64) < limit;
    let mut out = json!({"automation": name, "seen": ids.len(), "queued": queued, "done": done, "next": if done { Value::Null } else { json!(ids.last()) }});
    out["runs"] = existing_runs(db, name, def);
    Ok(out)
}

/// The runs of the current definition of `name` on existing records, by status.
pub fn existing_runs(db: &Connection, name: &str, def: &Value) -> Value {
    let prefix = format!("{}/existing/{}/", name, def_hash(def));
    let mut out = Map::new();
    // the prefix is the name (checked: letters, digits, `_`), a fixed word and hex: only `_` is a pattern character, and the name is matched exactly
    if let Ok(mut st) = db.prepare("SELECT status, COUNT(*) FROM _automation_runs WHERE automation = ?1 AND \"key\" LIKE ?2 GROUP BY status") {
        if let Ok(rows) = st.query_map(params![name, format!("{}%", prefix)], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
            for (s, n) in rows.flatten() {
                out.insert(s, json!(n));
            }
        }
    }
    Value::Object(out)
}

/// When the earliest queued run of an automation that is not paused is due,
/// in milliseconds since 1970, for a host that sets a timer (an alarm).
pub fn next_due(db: &Connection, contract: &Value) -> Option<u64> {
    let row = db.query_row(
        "SELECT MIN(due_at) FROM _automation_runs WHERE status = 'queued' AND automation NOT IN (SELECT name FROM _automation_settings WHERE paused = 1)",
        params![],
        |r| r.get::<_, Option<i64>>(0),
    )
    .ok()
    .flatten();
    let at = match (row, clock::next_tick(db, contract)) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    at.map(|v| v.max(0) as u64)
}
