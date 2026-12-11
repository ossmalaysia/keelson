//! Header and lines kept together.
//!
//! ```yaml
//! QuotationLine:
//!   fields:
//!     quotation: { type: ref, entity: Quotation, required: true, part_of: true }
//! ```
//!
//! `part_of: true` on a `ref` field makes the record a part of the record it
//! points at (its parent). An entity may have several such fields; each parent
//! counts. Then:
//!
//! - **Locks.** While a parent is locked (`lock_terminal` and in a terminal
//!   state, or in one of its `lock_states`), its parts cannot be created,
//!   changed, moved in or out, or deleted: `409 record_locked`.
//! - **The parent's rules.** Creating, changing or deleting a part re-checks
//!   the invariants of its parent (both parents when it moves) with the totals
//!   and lookups as they would be after the write; a rule that would fail
//!   refuses the write with `422 invariant_failed`. Guards are not re-run:
//!   they are about moves, and a line change is not a move of the parent.
//! - Both follow the chain upwards: a part of a part is also checked against
//!   the grandparent, up to `MAX_CHAIN` levels.
//!
//! A ref without `part_of` is just a link: a rollup over it is current on
//! every read, but its parent's rules are not re-checked when it changes.
//!
//! The check runs before the write is stored, against a `Loader` that sees the
//! pending write, so it holds on every host, including the Cloudflare Worker
//! where a transaction cannot be rolled back. In a batch (`batch`), a record's
//! own invariants are checked at each operation that writes it, as the batch
//! has the records then; one that held at the record's last write is not
//! checked again, unless a part of it changed in the batch. Everything else
//! (a failure at the operation, the parents of every part written) is checked
//! once at the end, against the records as the batch leaves them.
use crate::auth::Actor;
use crate::db::Db as Connection;
use crate::{access, get_one, handle, lookups, work_out, ApiErr};
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};

/// How far up a chain of parts the locks and rules are followed.
pub const MAX_CHAIN: usize = 8;

/// The most operations one batch may hold.
pub const BATCH_MAX: usize = 200;

fn entity<'a>(contract: &'a Value, name: &str) -> Option<&'a Value> {
    contract.get("entities").and_then(|e| e.get(name))
}

/// Contract errors for `part_of`: only on `ref` fields, and only `true` or `false`.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (name, def) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for (fname, fdef) in def.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
            let Some(p) = fdef.get("part_of") else { continue };
            if fdef.get("type").and_then(|t| t.as_str()) != Some("ref") {
                errs.push(format!("{}.{}: `part_of` is only for `ref` fields (the link from a line to its header)", name, fname));
            } else if !p.is_boolean() {
                errs.push(format!("{}.{}: `part_of` must be true or false", name, fname));
            }
        }
    }
    errs
}

/// The `part_of` fields of an entity and the entity each points at.
pub fn part_refs(edef: &Value) -> Vec<(String, String)> {
    let mut out = vec![];
    for (fname, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if fdef.get("type").and_then(|t| t.as_str()) == Some("ref") && fdef.get("part_of").and_then(|p| p.as_bool()) == Some(true) {
            if let Some(target) = fdef.get("entity").and_then(|e| e.as_str()) {
                out.push((fname.clone(), target.to_string()));
            }
        }
    }
    out
}

/// One record a part belongs to, directly or further up the chain.
#[derive(Clone, Debug, PartialEq)]
pub struct Parent {
    pub entity: String,
    pub id: String,
    /// The part's own `part_of` field the chain starts from.
    pub via: String,
}

/// The records `rec` (a record of `edef`) is a part of: its parents, their
/// parents, and so on, each once.
pub fn parents(db: &Connection, contract: &Value, edef: &Value, rec: &Value) -> Vec<Parent> {
    let mut out: Vec<Parent> = vec![];
    let mut todo: Vec<(String, String, String, usize)> = vec![];
    for (field, target) in part_refs(edef) {
        if let Some(id) = rec.get(&field).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            todo.push((target, id.to_string(), field, 1));
        }
    }
    while let Some((ent, id, via, depth)) = todo.pop() {
        if out.iter().any(|p| p.entity == ent && p.id == id) {
            continue;
        }
        if depth < MAX_CHAIN {
            if let (Some(pdef), Ok(prec)) = (entity(contract, &ent), get_one(db, &ent, &id)) {
                for (field, target) in part_refs(pdef) {
                    if let Some(pid) = prec.get(&field).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        todo.push((target, pid.to_string(), via.clone(), depth + 1));
                    }
                }
            }
        }
        out.push(Parent { entity: ent, id, via });
    }
    out
}

/// Every parent in `a` and `b`, each once (a part that moves has two chains).
pub fn union(mut a: Vec<Parent>, b: Vec<Parent>) -> Vec<Parent> {
    for p in b {
        if !a.iter().any(|q| q.entity == p.entity && q.id == p.id) {
            a.push(p);
        }
    }
    a
}

thread_local! {
    /// The record whose move is making records right now (`creates:`): its own lock does not stop them.
    static EXEMPT: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// Runs `f` with record `id` of `ent` exempt from the lock check of its parts:
/// the records its own move makes.
pub fn exempting<T>(ent: &str, id: &str, f: impl FnOnce() -> T) -> T {
    let before = EXEMPT.with(|e| e.replace(Some((ent.to_string(), id.to_string()))));
    let out = f();
    EXEMPT.with(|e| *e.borrow_mut() = before);
    out
}

/// Refuses a change to a part of a locked record.
pub fn check_locks(db: &Connection, contract: &Value, actor: &Actor, ent: &str, parents: &[Parent]) -> Result<(), ApiErr> {
    for p in parents {
        if EXEMPT.with(|e| e.borrow().as_ref().is_some_and(|(xe, xi)| *xe == p.entity && *xi == p.id)) {
            continue;
        }
        let (Some(pdef), Ok(prec)) = (entity(contract, &p.entity), get_one(db, &p.entity, &p.id)) else { continue };
        if crate::check_locked(&p.entity, pdef, &prec).is_err() {
            let field = pdef["lifecycle"]["field"].as_str().unwrap_or("");
            let msg = if access::can(db, contract, pdef, actor, "read", &prec) && !access::hidden(contract, pdef, actor).contains(field) {
                format!("this {} is {} and its {} records can no longer be changed", p.entity, prec.get(field).and_then(|s| s.as_str()).unwrap_or("final"), ent)
            } else {
                format!("the {} this {} belongs to can no longer be changed", p.entity, ent)
            };
            return Err((409, "record_locked", msg, Some(p.via.clone())));
        }
    }
    Ok(())
}

/// Checks the invariants of each parent as `loader` sees the database. The
/// message is the parent rule's own, unless the person may not read the
/// parent or the rule reads a value hidden from them.
pub fn check_rules(loader: &lookups::Loader, actor: &Actor, ent: &str, parents: &[Parent]) -> Result<(), ApiErr> {
    let (db, contract) = (loader.db, loader.contract);
    for p in parents {
        let Some(pdef) = entity(contract, &p.entity) else { continue };
        // nothing to check, so nothing to work out (its totals read every part)
        if pdef.get("invariants").and_then(|i| i.as_array()).map(|i| i.is_empty()).unwrap_or(true) {
            continue;
        }
        let Ok(mut prec) = get_one(db, &p.entity, &p.id) else { continue };
        let readable = access::can(db, contract, pdef, actor, "read", &prec);
        work_out(loader, &p.entity, pdef, Some(&p.id), &mut prec);
        let hide = access::hidden_paths(contract, pdef, actor);
        for inv in pdef.get("invariants").and_then(|i| i.as_array()).into_iter().flatten() {
            let mut one = pdef.clone();
            one["invariants"] = json!([inv]);
            let Some(v) = keelson_engine::check_invariants(&one, &prec).into_iter().next() else { continue };
            let reveals = inv.get("expr").and_then(|e| e.as_str()).map(|e| access::expr_reveals(e, &hide)).unwrap_or(true);
            let code = if v.code == "invariant_failed" { "invariant_failed" } else { "rule_error" };
            let msg = if readable && !reveals {
                format!("this change to the {} would break a rule of its {}: {}", ent, p.entity, v.message)
            } else {
                format!("this change to the {} would break a rule of the {} it belongs to", ent, p.entity)
            };
            return Err((422, code, msg, Some(p.via.clone())));
        }
    }
    Ok(())
}

/// Before a single write of a part is stored: locks of the parents it leaves
/// and joins, then their rules as they would be after the write (`data` is the
/// part as it will be stored, `None` for a delete). In a batch the rules are
/// left for the end (`defer`).
#[allow(clippy::too_many_arguments)]
pub fn before_write(db: &Connection, contract: &Value, actor: &Actor, ent: &str, edef: &Value, id: &str, old: Option<&Value>, data: Option<&Value>) -> Result<(), ApiErr> {
    if part_refs(edef).is_empty() {
        defer(ent, id, None);
        return Ok(());
    }
    let before = old.map(|o| parents(db, contract, edef, o)).unwrap_or_default();
    let after = data.map(|d| parents(db, contract, edef, d)).unwrap_or_default();
    let all = union(before, after);
    check_locks(db, contract, actor, ent, &all)?;
    if deferring() {
        defer(ent, id, None);
        for p in &all {
            defer(&p.entity, &p.id, Some((ent, &p.via)));
        }
        return Ok(());
    }
    let loader = lookups::Loader::with_pending(db, contract, ent, id, data.cloned());
    check_rules(&loader, actor, ent, &all)
}

// ---- batches

/// A check left for the end of a batch: a record's own invariants (`part`
/// is `None`), or a parent's on behalf of a part of entity `part.0` linked
/// through `part.1`.
struct Deferred {
    entity: String,
    id: String,
    op: usize,
    part: Option<(String, String)>,
    /// For a record's own check: its invariants held at this operation.
    held: bool,
}

/// A move that keeps documents, made by operation `op`: they are rendered
/// at the end of the batch, from the record as the batch leaves it.
struct Freeze {
    entity: String,
    id: String,
    mv: Value,
    op: usize,
}

struct BatchState {
    op: usize,
    checks: Vec<Deferred>,
    freezes: Vec<Freeze>,
}

thread_local! {
    static BATCH: RefCell<Option<BatchState>> = const { RefCell::new(None) };
    /// Whether the record being written held its own invariants, from the
    /// rules (`note_own`) to the deferral of its check (`before_write`).
    static HELD: Cell<Option<bool>> = const { Cell::new(None) };
}

/// In a batch: the record now being written held (`true`) or broke its own
/// invariants, as the batch has the records at this operation.
pub fn note_own(held: bool) {
    HELD.with(|h| h.set(Some(held)));
}

/// Is a batch running, so invariants wait for its end?
pub fn deferring() -> bool {
    BATCH.with(|b| b.borrow().is_some())
}

fn defer(ent: &str, id: &str, part: Option<(&str, &str)>) {
    // a record's own check takes what its rules found (a delete has none)
    let held = part.is_none() && HELD.with(|h| h.take()) == Some(true);
    BATCH.with(|b| {
        if let Some(s) = b.borrow_mut().as_mut() {
            let op = s.op;
            s.checks.push(Deferred { entity: ent.to_string(), id: id.to_string(), op, part: part.map(|(e, f)| (e.to_string(), f.to_string())), held });
        }
    });
}

/// Leaves the documents kept on move `mv` of a record for the end of the batch.
pub fn defer_freeze(ent: &str, id: &str, mv: Option<&Value>) {
    let Some(mv) = mv else { return };
    BATCH.with(|b| {
        if let Some(s) = b.borrow_mut().as_mut() {
            let op = s.op;
            s.freezes.push(Freeze { entity: ent.to_string(), id: id.to_string(), mv: mv.clone(), op });
        }
    });
}

/// Ends batch mode however the batch ends, panics included.
struct BatchGuard;
impl Drop for BatchGuard {
    fn drop(&mut self) {
        BATCH.with(|b| *b.borrow_mut() = None);
        HELD.with(|h| h.set(None));
    }
}

fn op_err(i: usize, e: ApiErr) -> (usize, ApiErr) {
    (i, e)
}

fn bad(msg: String) -> ApiErr {
    (400, "bad_request", msg, None)
}

/// A string of the form `$name.field` (the whole string) names a value from
/// an earlier operation's result.
fn reference(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix('$')?;
    let (name, field) = rest.split_once('.')?;
    let ok = |x: &str| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (ok(name) && ok(field)).then_some((name, field))
}

fn resolve(s: &str, results: &Map<String, Value>) -> Result<Option<Value>, ApiErr> {
    let Some((name, field)) = reference(s) else { return Ok(None) };
    let rec = results.get(name).ok_or_else(|| bad(format!("`{}` refers to `{}`, which no earlier operation names with \"ref\"", s, name)))?;
    match rec.get(field) {
        Some(v) if !v.is_null() => Ok(Some(v.clone())),
        _ => Err(bad(format!("`{}`: the result of `{}` has no `{}`", s, name, field))),
    }
}

fn substitute(v: &mut Value, results: &Map<String, Value>) -> Result<(), ApiErr> {
    match v {
        Value::String(s) => {
            if let Some(x) = resolve(s, results)? {
                *v = x;
            }
        }
        Value::Array(a) => {
            for x in a {
                substitute(x, results)?;
            }
        }
        Value::Object(o) => {
            for x in o.values_mut() {
                substitute(x, results)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `POST /api/v1/batch`: several record writes in one all-or-nothing step.
///
/// ```json
/// { "operations": [
///   { "method": "POST", "path": "/api/v1/records/Quotation", "body": {"customer": "c1"}, "ref": "q" },
///   { "method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 2} }
/// ] }
/// ```
///
/// Each operation runs as the caller with every check a single request has,
/// in one transaction. A record's own invariants are checked at each
/// operation that writes it, as one request would; one that fails there is
/// not refused yet but checked again at the end, on the records as the batch
/// leaves them, so a header can be created with its lines even when the
/// header alone would break a rule such as `line_count > 0`. The rules of the
/// parents of every part written are checked at the end. So a line whose
/// rule reads its header (`quotation.status == 'Draft'`) is checked when it
/// is written, and the header can make its move later in the same batch, as
/// with separate requests. Documents kept on
/// a move (`freeze_on`) are rendered after those checks, from the records as
/// the batch leaves them, so a line added after the move is on the issued
/// copy; one that cannot be made fails the batch. Any failure undoes
/// everything, the files of documents kept included, and answers with that
/// operation's status, its error and its index. Refused (`501`) on a database
/// that cannot undo a transaction.
pub fn batch(db: &Connection, contract: &Value, actor: &Actor, body: &str) -> Result<(u16, Value), ApiErr> {
    let b = crate::parse_body(body)?;
    let ops = b.get("operations").and_then(|o| o.as_array()).ok_or_else(|| bad("give `operations`, a list of {method, path, body, ref}".to_string()))?;
    if ops.is_empty() {
        return Err(bad("`operations` is empty".to_string()));
    }
    if ops.len() > BATCH_MAX {
        return Err((413, "batch_too_large", format!("a batch holds at most {} operations; this one has {}", BATCH_MAX, ops.len()), Some("operations".to_string())));
    }
    if !db.transactional() {
        return Err((501, "batch_not_supported", "this server's database cannot undo a half-finished batch (Cloudflare Worker), so batches are not available here; send the writes one by one".to_string(), None));
    }
    if deferring() {
        return Err(bad("a batch cannot run inside another batch".to_string()));
    }
    // the shape of every operation first, so a typo fails before anything runs
    let mut names: Vec<&str> = vec![];
    for (i, op) in ops.iter().enumerate() {
        let fail = |m: String| -> Result<(u16, Value), ApiErr> { Ok(failure(i, bad(m))) };
        let Some(o) = op.as_object() else { return fail("each operation must be an object".to_string()) };
        let method = o.get("method").and_then(|m| m.as_str()).unwrap_or("");
        if !["POST", "PATCH", "DELETE"].contains(&method) {
            return fail(format!("`method` must be POST, PATCH or DELETE, not `{}`", method));
        }
        let path = o.get("path").and_then(|p| p.as_str()).unwrap_or("");
        let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
        let want = if method == "POST" { 4 } else { 5 };
        if path.contains('?') || segs.len() != want || segs[..3] != ["api", "v1", "records"] {
            return fail(format!(
                "`path` must be {} (only record writes can be batched), not `{}`",
                if method == "POST" { "/api/v1/records/{Entity}" } else { "/api/v1/records/{Entity}/{id}" },
                path
            ));
        }
        if let Some(body) = o.get("body") {
            if !body.is_object() && !(method == "DELETE" && body.is_null()) {
                return fail("`body` must be an object of field values".to_string());
            }
        }
        if let Some(r) = o.get("ref") {
            let name = r.as_str().filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            let Some(name) = name else { return fail("`ref` must be a name of letters, digits and '_'".to_string()) };
            if names.contains(&name) {
                return fail(format!("`ref` `{}` is used twice", name));
            }
            names.push(name);
        }
    }
    BATCH.with(|s| *s.borrow_mut() = Some(BatchState { op: 0, checks: vec![], freezes: vec![] }));
    crate::automations::discard_batch();
    let _guard = BatchGuard;
    // files of the documents kept, deleted again if the batch does not commit
    let mut kept: Vec<String> = vec![];
    let out = db.transaction(|| -> Result<Vec<Value>, (usize, ApiErr)> {
        crate::documents::lock_template_writes(db, contract).map_err(|e| (0, e))?;
        let _access = crate::documents::scope_template_write_access(&crate::lookups::Loader::new(db, contract), actor).map_err(|e| (0, e))?;
        let mut results = Map::new();
        let mut out = vec![];
        for (i, op) in ops.iter().enumerate() {
            BATCH.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.op = i;
                }
            });
            let method = op["method"].as_str().unwrap_or("");
            let mut segs: Vec<String> = vec![];
            for seg in op["path"].as_str().unwrap_or("").trim_matches('/').split('/') {
                match resolve(seg, &results).map_err(|e| op_err(i, e))? {
                    Some(Value::String(s)) if !s.contains('/') => segs.push(s),
                    Some(_) => return Err(op_err(i, bad(format!("`{}` in the path must be an id", seg)))),
                    None => segs.push(seg.to_string()),
                }
            }
            let mut body = op.get("body").cloned().filter(|b| !b.is_null()).unwrap_or_else(|| json!({}));
            substitute(&mut body, &results).map_err(|e| op_err(i, e))?;
            let path = format!("/{}", segs.join("/"));
            let body = if method == "DELETE" { String::new() } else { body.to_string() };
            let (status, v) = handle(db, contract, actor, method, &path, &body).map_err(|e| op_err(i, e))?;
            if let Some(name) = op.get("ref").and_then(|r| r.as_str()) {
                results.insert(name.to_string(), v.clone());
            }
            out.push(json!({"status": status, "body": v}));
        }
        let checks = BATCH.with(|s| s.borrow_mut().as_mut().map(|s| std::mem::take(&mut s.checks)).unwrap_or_default());
        deferred_checks(db, contract, actor, checks)?;
        let freezes = BATCH.with(|s| s.borrow_mut().as_mut().map(|s| std::mem::take(&mut s.freezes)).unwrap_or_default());
        deferred_freezes(db, contract, actor, freezes, &mut kept)?;
        // last: the automations the batch fires, from each record as it leaves it
        crate::automations::flush_batch(db, contract).map_err(|e| (ops.len() - 1, e))?;
        Ok(out)
    });
    crate::automations::discard_batch();
    if !matches!(out, Ok(Ok(_))) {
        crate::documents::forget(&kept);
    }
    match out {
        Ok(Ok(results)) => Ok((200, json!({"results": results}))),
        Ok(Err((i, e))) => Ok(failure(i, e)),
        Err(e) => Err(crate::dberr(e)),
    }
}

/// A failed batch: the failing operation's status and error, with its index.
fn failure(i: usize, (status, code, message, field): ApiErr) -> (u16, Value) {
    (status, json!({"error": {"code": code, "message": message, "field": field, "operation": i}}))
}

/// The documents left for the end of a batch: each move of a record once (its
/// latest operation), in operation order, rendered from the record as the
/// batch leaves it. A record the batch deleted keeps nothing. The files stored
/// are added to `kept` as they are made, so a later failure can delete them.
fn deferred_freezes(db: &Connection, contract: &Value, actor: &Actor, freezes: Vec<Freeze>, kept: &mut Vec<String>) -> Result<(), (usize, ApiErr)> {
    let mut todo: Vec<Freeze> = vec![];
    for f in freezes {
        match todo.iter_mut().find(|t| t.entity == f.entity && t.id == f.id && t.mv.get("name") == f.mv.get("name")) {
            Some(t) => t.op = t.op.max(f.op),
            None => todo.push(f),
        }
    }
    todo.sort_by_key(|f| f.op);
    for f in todo {
        let Some(edef) = entity(contract, &f.entity) else { continue };
        let Ok(rec) = get_one(db, &f.entity, &f.id) else { continue };
        // its fields, as a single write hands them over (no version or timestamps)
        let fields = edef.get("fields").and_then(|f| f.as_object());
        let data: Map<String, Value> = rec.as_object().into_iter().flatten().filter(|(k, _)| fields.map(|f| f.contains_key(*k)).unwrap_or(false)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let files = crate::documents::freeze(db, contract, &f.entity, edef, &f.id, Some(&f.mv), &data, actor, None).map_err(|e| (f.op, e))?;
        kept.extend(files);
    }
    Ok(())
}

/// The checks left for the end of a batch, each record once (its latest
/// operation; its own rules before a parent's on behalf of a part), in
/// operation order. A record the batch deleted has nothing left to check, nor
/// has one whose own rules held at its last write when no part of it changed.
fn deferred_checks(db: &Connection, contract: &Value, actor: &Actor, checks: Vec<Deferred>) -> Result<(), (usize, ApiErr)> {
    // each record, with whether a part of it changed in the batch
    let mut todo: Vec<(Deferred, bool)> = vec![];
    for d in checks {
        match todo.iter_mut().find(|(t, _)| t.entity == d.entity && t.id == d.id) {
            Some((t, parted)) => {
                t.op = t.op.max(d.op);
                if d.part.is_none() {
                    // its latest own write decides whether its rules held
                    t.part = None;
                    t.held = d.held;
                } else {
                    *parted = true;
                }
            }
            None => {
                let parted = d.part.is_some();
                todo.push((d, parted));
            }
        }
    }
    let mut todo: Vec<Deferred> = todo.into_iter().filter(|(d, parted)| !(d.part.is_none() && d.held && !parted)).map(|(d, _)| d).collect();
    todo.sort_by_key(|d| d.op);
    // every check runs, and a failure whose rule the caller may not see is
    // reported only if nothing else failed: otherwise the order of failures
    // would tell a hidden value apart, with nothing saved (a free probe)
    let mut shown: Option<(usize, ApiErr)> = None;
    let mut withheld: Option<(usize, ApiErr)> = None;
    // nothing is written while the checks run, so one loader serves them all:
    // a record many parts link to is read and worked out once
    let loader = lookups::Loader::new(db, contract);
    for d in todo {
        let Some(edef) = entity(contract, &d.entity) else { continue };
        match &d.part {
            None => {
                let Ok(mut rec) = get_one(db, &d.entity, &d.id) else { continue };
                work_out(&loader, &d.entity, edef, Some(&d.id), &mut rec);
                if let Some(v) = keelson_engine::check_invariants(edef, &rec).into_iter().next() {
                    let code = if v.code == "invariant_failed" { "invariant_failed" } else { "rule_error" };
                    shown.get_or_insert((d.op, (422, code, v.message, v.field)));
                }
            }
            Some((part, via)) => {
                let p = Parent { entity: d.entity.clone(), id: d.id.clone(), via: via.clone() };
                if let Err(e) = check_rules(&loader, actor, part, &[p]) {
                    if e.2.ends_with(" it belongs to") {
                        withheld.get_or_insert((d.op, e));
                    } else {
                        shown.get_or_insert((d.op, e));
                    }
                }
            }
        }
    }
    match shown.or(withheld) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_whole_strings() {
        assert_eq!(reference("$q.id"), Some(("q", "id")));
        assert_eq!(reference("$q_1.number"), Some(("q_1", "number")));
        assert_eq!(reference("price $q.id"), None);
        assert_eq!(reference("$q"), None);
        assert_eq!(reference("$q.id.x"), None);
        assert_eq!(reference("q.id"), None);
    }

    #[test]
    fn part_of_is_only_for_refs() {
        let c = json!({"entities": {
            "Q": {"fields": {"n": {"type": "text", "part_of": true}}},
            "L": {"fields": {"q": {"type": "ref", "entity": "Q", "part_of": "yes"}, "r": {"type": "ref", "entity": "Q", "part_of": true}}}
        }});
        let errs = check(&c);
        assert_eq!(errs.len(), 2, "{:?}", errs);
        assert!(errs[0].contains("Q.n: `part_of` is only for `ref` fields"));
        assert!(errs[1].contains("L.q: `part_of` must be true or false"));
        assert_eq!(part_refs(&c["entities"]["L"]), vec![("r".to_string(), "Q".to_string())]);
    }
}
