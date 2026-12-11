//! Merging two records of one entity into one (`merge:` on the entity).
//!
//! WHAT A MERGE IS. Every `ref` field in the contract that points at the
//! record being dropped is pointed at the record being kept; the kept record's
//! empty fields are filled from the dropped one; children that are the same
//! thing (`collapse`, e.g. two contacts with one email) are merged the same
//! way; then the dropped record is deleted or kept and marked, as the contract
//! says (`drop: delete` or `drop: { set: ... }`). Whether a merged-away record
//! is deleted is the app's business decision, not the core's.
//!
//! TWO STEPS. `POST /api/v1/records/{Entity}/{keep}/merge` with `{drop}`
//! answers the plan (what moves, what is filled, what happens to the dropped
//! record) and a confirm token: single use, ten minutes, bound to the person,
//! whether they act through a key, the entity, both ids and a digest of the
//! plan. The same call with `confirm_token` spends the token first (so it can
//! never be tried twice), plans again inside the transaction and refuses if
//! the plan changed. Only a person confirms: an API key may preview, never
//! merge.
//!
//! THE MERGE WRITER. Moved records are not saved through the normal write
//! path: their link is the only thing that changes, so no automation fires
//! (a moved mail is not filed again), no lock refuses (an issued invoice
//! follows its customer: the only change a merge may make to a locked record
//! is this one link, from the dropped id to the kept id, and no request body
//! can reach this path), and each record's indexed computed values are worked
//! out again. Every record touched is checked against its own rules and its
//! `unique` fields once, at the end, as a batch is; any failure undoes the
//! whole merge. A record of a sending entity that is being sent refuses the
//! merge until the send is finished. Refused (`501`) where a write cannot be
//! undone (Cloudflare Worker).
use crate::auth::Actor;
use crate::{access, audit, dberr, get_one, labels, now, params, stored_rollups, ApiErr, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A confirm token is valid for ten minutes.
pub const TOKEN_TTL_MS: u64 = 10 * 60 * 1000;

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _merge_tokens (hash TEXT PRIMARY KEY, actor TEXT NOT NULL, via_key TEXT NOT NULL, entity TEXT NOT NULL, keep_id TEXT NOT NULL, drop_id TEXT NOT NULL, digest TEXT NOT NULL, expires_at BIGINT NOT NULL);\
CREATE TABLE IF NOT EXISTS _merges (id TEXT PRIMARY KEY, entity TEXT NOT NULL, keep_id TEXT NOT NULL, drop_id TEXT NOT NULL, at TEXT NOT NULL, actor TEXT, surface TEXT, plan TEXT NOT NULL);";

const STALE: &str = "something about these records changed since the preview; preview the merge again and check what it will do now";
const BAD_TOKEN: &str = "that confirmation is not valid: it has expired, was already used, or belongs to a different merge; preview the merge again";
const BUSY: &str = "the merge is blocked by a record being sent; try again when it is sent";
const LOCKED: &str = "the merge is blocked by a locked record";
const RULE_ERROR: &str = "a merge rule could not be evaluated";

fn bad(m: String) -> ApiErr {
    (400, "bad_request", m, None)
}

fn entities(contract: &Value) -> Map<String, Value> {
    contract.get("entities").and_then(|e| e.as_object()).cloned().unwrap_or_default()
}

/// Every `ref` field in the contract that points at `ent`: (entity, field).
pub fn links_to(contract: &Value, ent: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    for (other, odef) in entities(contract) {
        for (fname, fdef) in odef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
            if fdef.get("type").and_then(|t| t.as_str()) == Some("ref") && fdef.get("entity").and_then(|e| e.as_str()) == Some(ent) {
                out.push((other.clone(), fname.clone()));
            }
        }
    }
    out
}

/// Ids of the records of `ent` whose `field` holds `value`, oldest first.
fn ids_where(db: &Connection, ent: &str, field: &str, value: &str) -> Vec<String> {
    let sql = format!("SELECT id FROM \"{}\" WHERE {} = ?1 ORDER BY created_at, id", ent, db.data_field(field));
    let Ok(mut st) = db.prepare(&sql) else { return vec![] };
    st.query_map(params![value], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()).unwrap_or_default()
}

/// A record's stored data (its fields, without id and version).
fn raw(db: &Connection, ent: &str, id: &str) -> Option<Map<String, Value>> {
    let data: String = db.query_row(&format!("SELECT data FROM \"{}\" WHERE id = ?1", ent), params![id], |r| r.get(0)).ok()?;
    match serde_json::from_str::<Value>(&data) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

fn is_empty(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        _ => false,
    }
}

/// The record's unfiltered label for the internal plan and its digest.
fn label_of(db: &Connection, edef: &Value, rec: &Value) -> Value {
    labels::template(edef).and_then(|t| labels::name(db, edef, &t, rec)).map(Value::String).unwrap_or(Value::Null)
}

/// The bindings a merge expression sees: `keep`, `drop` (each with its
/// totals and links worked out) and `user`.
fn bindings(db: &Connection, contract: &Value, ent: &str, edef: &Value, keep: &Value, drop: &Value, user: &Value) -> Value {
    let loader = crate::lookups::Loader::new(db, contract);
    let side = |rec: &Value| {
        let id = rec.get("id").and_then(|i| i.as_str()).map(String::from);
        let mut r = rec.clone();
        crate::work_out(&loader, ent, edef, id.as_deref(), &mut r);
        keelson_engine::bindings(edef, &r)
    };
    json!({"keep": side(keep), "drop": side(drop), "user": user})
}

struct View<'a> {
    db: &'a Connection,
    contract: &'a Value,
    actor: &'a Actor,
}

impl View<'_> {
    fn record(&self, ent: &str, id: &str) -> Option<Value> {
        let def = self.contract["entities"].get(ent)?;
        get_one(self.db, ent, id).ok().filter(|rec| access::can(self.db, self.contract, def, self.actor, "read", rec))
    }

    fn hidden(&self, def: &Value) -> BTreeSet<String> {
        access::hidden(self.contract, def, self.actor)
    }

    fn ref_readable(&self, def: &Value, field: &str, value: &Value) -> bool {
        self.actor.all_data || crate::lookups::ref_target(def, field).zip(value.as_str()).is_none_or(|(ent, id)| self.record(ent, id).is_some())
    }

    fn collapse_readable(&self, ent: &str, via: &str, from: &str, into: &str) -> bool {
        !self.hidden(&self.contract["entities"][ent]).contains(via)
            && [from, into].iter().all(|id| self.record(ent, id).is_some())
    }

    fn path_readable(&self, def: &Value, rec: &Value, path: &[String]) -> bool {
        let Some((field, rest)) = path.split_first() else { return false };
        if !crate::declared(def, field) || self.hidden(def).contains(field) {
            return false;
        }
        if rest.is_empty() {
            return self.ref_readable(def, field, &rec[field]);
        }
        let Some(target) = crate::lookups::ref_target(def, field) else { return true };
        let linked = rec[field].as_str().and_then(|id| self.record(target, id));
        linked.is_some_and(|rec| self.path_readable(&self.contract["entities"][target], &rec, rest))
    }

    fn expr_readable(&self, def: &Value, keep: &Value, drop: &Value, ast: &keelson_expr::Expr) -> bool {
        self.actor.all_data || keelson_expr::paths(ast).iter().all(|p| match p[0].as_str() {
            "keep" => self.path_readable(def, keep, &p[1..]),
            "drop" => self.path_readable(def, drop, &p[1..]),
            _ => true,
        })
    }

    fn api_error(&self, mut e: ApiErr) -> ApiErr {
        if e.1 == "db_error" && !self.actor.all_data {
            e.2 = "the database could not complete the merge request".into();
        }
        e
    }
}

// The rule that generated each collapse, in plan order, kept outside the plan and its digest.
struct CollapseVia<'a> {
    field: &'a str,
    children: Vec<CollapseVia<'a>>,
}

/// The fields of a kept record that a merge may fill from the dropped one:
/// stored fields that are not the lifecycle stage, not unique, not numbered,
/// not a person (`user`: who made a record is not merged), and not written
/// by a connector (`from`).
fn fillable(edef: &Value) -> Vec<(String, Value)> {
    let stage = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).unwrap_or("");
    edef.get("fields")
        .and_then(|f| f.as_object())
        .into_iter()
        .flatten()
        .filter(|(k, d)| {
            k.as_str() != stage
                && d.get("unique") != Some(&Value::Bool(true))
                && d.get("numbering").is_none()
                && d.get("from").is_none()
                && d.get("type").and_then(|t| t.as_str()) != Some("user")
        })
        .map(|(k, d)| (k.clone(), d.clone()))
        .collect()
}

/// The plan of merging `drop_id` into `keep_id` (both `ent`). Pure reading:
/// the preview and the merge work out the same plan from the same data, and
/// a digest of it binds the confirmation. `top` is false for a collapse inside
/// another merge, whose own `refuse` rules are not asked (they guard a merge
/// started on that entity; inside another merge the parent's rules decide).
pub fn plan(db: &Connection, contract: &Value, ent: &str, keep_id: &str, drop_id: &str, user: &Value, top: bool) -> Result<Value, ApiErr> {
    plan_with_vias(db, contract, ent, keep_id, drop_id, user, top, None).map(|(plan, _)| plan)
}

#[allow(clippy::too_many_arguments)]
fn plan_with_vias<'a>(db: &Connection, contract: &'a Value, ent: &str, keep_id: &str, drop_id: &str, user: &Value, top: bool, view: Option<&View<'_>>) -> Result<(Value, Vec<CollapseVia<'a>>), ApiErr> {
    let ents = &contract["entities"];
    let edef = ents.get(ent).ok_or((404, "unknown_entity", format!("unknown entity `{}`", ent), None))?;
    let m = edef.get("merge").filter(|m| m.is_object()).ok_or((400, "not_mergeable", format!("{} records cannot be merged (the contract has no `merge` for {})", ent, ent), None))?;
    if keep_id == drop_id {
        return Err((422, "same_record", "those are the same record".into(), None));
    }
    let keep = get_one(db, ent, keep_id)?;
    let drop = get_one(db, ent, drop_id)?;
    let locked = |message| {
        let stage = edef.pointer("/lifecycle/field").and_then(Value::as_str);
        let hidden_stage = view.zip(stage).is_some_and(|(v, f)| v.hidden(edef).contains(f));
        (409, "record_locked", if hidden_stage { LOCKED.into() } else { message }, None)
    };
    if crate::lock_of(edef, &drop).is_some() {
        return Err(locked(format!("this {} is locked in its current stage and cannot be merged away; merge the other way round", ent)));
    }
    let b = bindings(db, contract, ent, edef, &keep, &drop, user);
    let eval = |src: &str| {
        let error = |e: keelson_expr::ExprError, readable| {
            let message = if readable { format!("`{}`: {}", src, e.0) } else { RULE_ERROR.into() };
            (422, "rule_error", message, None)
        };
        let ast = keelson_expr::parse(src).map_err(|e| error(e, view.is_none_or(|v| v.actor.all_data)))?;
        keelson_expr::eval(&ast, &b).map_err(|e| error(e, view.is_none_or(|v| v.expr_readable(edef, &keep, &drop, &ast))))
    };
    if top {
        for r in m.get("refuse").and_then(|r| r.as_array()).into_iter().flatten() {
            let when = r.get("when").and_then(|w| w.as_str()).unwrap_or("false");
            if eval(when)? == Value::Bool(true) {
                let msg = r.get("message").and_then(|m| m.as_str()).unwrap_or("the contract refuses this merge");
                return Err((422, "merge_refused", msg.to_string(), None));
            }
        }
    }
    // children that are the same thing, merged first
    let mut collapse = vec![];
    let mut vias = vec![];
    let mut collapsed: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new(); // entity -> from -> into
    let mut deleted: BTreeSet<(String, String)> = BTreeSet::new();
    for c in m.get("collapse").and_then(|c| c.as_array()).into_iter().flatten() {
        let cent = c.get("entity").and_then(|v| v.as_str()).unwrap_or("");
        let via = c.get("via").and_then(|v| v.as_str()).unwrap_or("");
        let key = c.get("key").and_then(|v| v.as_str()).unwrap_or("");
        let mut twins: BTreeMap<String, String> = BTreeMap::new();
        for id in ids_where(db, cent, via, keep_id) {
            if let Some(Value::String(k)) = raw(db, cent, &id).and_then(|r| r.get(key).cloned()) {
                if !k.trim().is_empty() {
                    twins.entry(k).or_insert(id);
                }
            }
        }
        for id in ids_where(db, cent, via, drop_id) {
            let Some(Value::String(k)) = raw(db, cent, &id).and_then(|r| r.get(key).cloned()) else { continue };
            let Some(into) = twins.get(&k).filter(|_| !k.trim().is_empty()) else { continue };
            let (sub, children) = plan_with_vias(db, contract, cent, into, &id, user, false, view).map_err(|mut e| {
                if view.is_some_and(|v| !v.collapse_readable(cent, via, &id, into)) {
                    e.2 = match e.1 {
                        "record_locked" => LOCKED,
                        "merge_busy" => BUSY,
                        "rule_error" => RULE_ERROR,
                        "not_found" => "a record needed for the merge was not found",
                        _ => return e,
                    }.into();
                }
                e
            })?;
            if sub.get("drop_action") == Some(&json!("delete")) {
                deleted.insert((cent.to_string(), id.clone()));
            }
            collapsed.entry(cent.to_string()).or_default().insert(id.clone(), into.clone());
            collapse.push(json!({"entity": cent, "key": key, "value": k, "from": id, "into": into, "plan": sub}));
            vias.push(CollapseVia { field: via, children });
        }
    }
    // every link to the dropped record moves to the kept one
    let mut moves = vec![];
    for (other, field) in links_to(contract, ent) {
        let odef = &ents[other.as_str()];
        let ids: Vec<String> = ids_where(db, &other, &field, drop_id)
            .into_iter()
            .filter(|id| !(other == ent && id == drop_id) && !deleted.contains(&(other.clone(), id.clone())))
            .collect();
        if ids.is_empty() {
            continue;
        }
        // a record being sent is left alone until the send is finished
        if odef.get("send").is_some() {
            for id in &ids {
                if let Ok(rec) = get_one(db, &other, id) {
                    if crate::lock_of(odef, &rec) == Some(crate::Lock::Moves) {
                        let message = if view.is_none_or(|v| {
                            let hide = v.hidden(odef);
                            !hide.contains(&field)
                                && odef["lifecycle"]["field"].as_str().is_none_or(|f| !hide.contains(f))
                                && access::can(db, contract, odef, v.actor, "read", &rec)
                        }) {
                            format!("a {} of this {} is being sent; try the merge again when it is sent", other, ent)
                        } else { BUSY.into() };
                        return Err((409, "merge_busy", message, None));
                    }
                }
            }
        }
        moves.push(json!({"entity": other, "field": field, "ids": ids}));
    }
    // the kept record's empty fields, from the dropped one (links through the collapse)
    let keep_raw = raw(db, ent, keep_id).unwrap_or_default();
    let drop_raw = raw(db, ent, drop_id).unwrap_or_default();
    let keep_locked = crate::lock_of(edef, &keep).is_some();
    let mut fill = Map::new();
    if !keep_locked {
        for (k, fdef) in fillable(edef) {
            if !is_empty(keep_raw.get(&k)) || is_empty(drop_raw.get(&k)) {
                continue;
            }
            let mut v = drop_raw[&k].clone();
            if fdef.get("type").and_then(|t| t.as_str()) == Some("ref") {
                let target = fdef.get("entity").and_then(|e| e.as_str()).unwrap_or("");
                if let Value::String(id) = &v {
                    if target == ent && (id == drop_id || id == keep_id) {
                        continue;
                    }
                    if let Some(into) = collapsed.get(target).and_then(|m| m.get(id)) {
                        v = json!(into);
                    }
                }
            }
            fill.insert(k, v);
        }
    }
    let mut keep_set = Map::new();
    for (k, src) in m.pointer("/keep/set").and_then(|s| s.as_object()).into_iter().flatten() {
        keep_set.insert(k.clone(), eval(src.as_str().unwrap_or("null"))?);
    }
    if keep_locked && !keep_set.is_empty() {
        return Err(locked(format!("the kept {} is locked in its current stage, so the merge cannot change it", ent)));
    }
    let drop_action = match m.get("drop") {
        Some(Value::String(s)) if s == "delete" => json!("delete"),
        Some(d) => {
            let mut set = Map::new();
            for (k, src) in d.get("set").and_then(|s| s.as_object()).into_iter().flatten() {
                set.insert(k.clone(), eval(src.as_str().unwrap_or("null"))?);
            }
            json!({"set": set})
        }
        None => json!("delete"),
    };
    Ok((json!({
        "entity": ent,
        "keep": {"id": keep_id, "label": label_of(db, edef, &keep)},
        "drop": {"id": drop_id, "label": label_of(db, edef, &drop)},
        "collapse": collapse,
        "moves": moves,
        "fill": fill,
        "keep_set": keep_set,
        "drop_action": drop_action,
    }), vias))
}

fn digest(plan: &Value) -> String {
    hex(&Sha256::digest(plan.to_string().as_bytes()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

/// May this person merge records of `edef`? A person (or key) holding one of
/// `merge.roles`, or an administrator signed in.
fn allowed(contract: &Value, edef: &Value, actor: &Actor) -> bool {
    if actor.all_data && !actor.key {
        return true;
    }
    let mine = access::effective(contract, &actor.roles);
    edef.pointer("/merge/roles").and_then(|r| r.as_array()).into_iter().flatten().filter_map(|r| r.as_str()).any(|r| mine.contains(r))
}

/// `can.merge` for `/meta`: may this caller ever confirm a merge of this entity.
pub fn may_merge(contract: &Value, edef: &Value, actor: &Actor) -> bool {
    edef.get("merge").is_some_and(|m| m.is_object()) && !actor.key && allowed(contract, edef, actor)
}

/// The caller's view of the plan, using access before any records change.
/// Unreadable moves are counted per link and unreadable collapses per entity.
fn shown(view: &View<'_>, plan: &Value, vias: &[CollapseVia<'_>]) -> Value {
    let ents = &view.contract["entities"];
    let mut p = plan.clone();
    if let Some(moves) = p.get_mut("moves").and_then(|m| m.as_array_mut()) {
        let mut kept = vec![];
        for mv in moves.iter() {
            let ent = mv["entity"].as_str().unwrap_or("");
            let field = mv["field"].as_str().unwrap_or("");
            let field_readable = !view.hidden(&ents[ent]).contains(field);
            let ids: Vec<Value> = mv["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| i.as_str())
                .filter(|id| field_readable && view.record(ent, id).is_some())
                .map(|id| json!(id))
                .collect();
            // records the caller cannot read move too: the person is told how many, never which
            let all = mv["ids"].as_array().map_or(0, |a| a.len());
            let mut shown_mv = json!({"entity": ent, "count": all, "ids": ids});
            if field_readable {
                shown_mv["field"] = json!(field);
            }
            if all > ids.len() {
                shown_mv["hidden"] = json!(all - ids.len());
            }
            if all > 0 {
                kept.push(shown_mv);
            }
        }
        *moves = kept;
    }
    let mut hidden_collapses = BTreeMap::<String, usize>::new();
    if let Some(cs) = p.get_mut("collapse").and_then(|c| c.as_array_mut()) {
        let mut vias = vias.iter();
        cs.retain_mut(|c| {
            let via = vias.next().expect("one via for each planned collapse");
            let ent = c["entity"].as_str().unwrap_or("");
            let from = c["from"].as_str().unwrap_or("");
            let into = c["into"].as_str().unwrap_or("");
            if !view.collapse_readable(ent, via.field, from, into) {
                *hidden_collapses.entry(ent.to_string()).or_default() += 1;
                return false;
            }
            let edef = &ents[ent];
            let hide = view.hidden(edef);
            if c["key"].as_str().is_some_and(|k| hide.contains(k) || !view.ref_readable(edef, k, &c["value"])) {
                c.as_object_mut().unwrap().remove("value");
            }
            c["plan"] = shown(view, &c["plan"], &via.children);
            true
        });
    }
    if !hidden_collapses.is_empty() {
        p["hidden_collapses"] = json!(hidden_collapses);
    }
    let ent = plan["entity"].as_str().unwrap_or("");
    if let Some(edef) = ents.get(ent) {
        if labels::template_for(view.contract, edef, view.actor).is_none() {
            p["keep"]["label"] = Value::Null;
            p["drop"]["label"] = Value::Null;
        }
        let hide = view.hidden(edef);
        let record = |side: &str| get_one(view.db, ent, plan[side]["id"].as_str().unwrap_or("")).unwrap_or_default();
        let keep = record("keep");
        let drop = record("drop");
        let readable = |f: &str, v: &Value| !hide.contains(f) && view.ref_readable(edef, f, v);
        let mut fill = p["fill"].take();
        if let Some(o) = fill.as_object_mut() {
            o.retain(|f, v| {
                readable(f, v) && crate::lookups::ref_target(edef, f).is_none_or(|target| {
                    // A rewritten reference can identify the two children of an omitted collapse.
                    view.actor.all_data || drop[f] == *v || p["collapse"].as_array().into_iter().flatten().any(|c| {
                        c["entity"] == target && c["from"] == drop[f] && c["into"] == *v
                    })
                })
            });
        }
        p["fill"] = fill;
        for (path, rules) in [("/keep_set", "/merge/keep/set"), ("/drop_action/set", "/merge/drop/set")] {
            let Some(o) = p.pointer_mut(path).and_then(|o| o.as_object_mut()) else { continue };
            let rules = edef.pointer(rules);
            o.retain(|f, v| {
                readable(f, v) && (view.actor.all_data || rules.and_then(|r| r[f].as_str())
                    .and_then(|src| keelson_expr::parse(src).ok())
                    .is_some_and(|ast| view.expr_readable(edef, &keep, &drop, &ast)))
            });
        }
    }
    p
}

/// What a merge says before it is confirmed: who keeps seeing what, and what
/// does not follow.
fn warnings(plan: &Value) -> Vec<String> {
    let mut w = vec![];
    let drop = plan["drop"]["label"].as_str().unwrap_or_else(|| plan["drop"]["id"].as_str().unwrap_or(""));
    let keep = plan["keep"]["label"].as_str().unwrap_or_else(|| plan["keep"]["id"].as_str().unwrap_or(""));
    let n: u64 = plan["moves"].as_array().into_iter().flatten().filter_map(|m| m["count"].as_u64()).sum();
    if n > 0 {
        w.push(format!("Who may see the {} moved record(s) follows {}: anyone who saw them only through {} no longer does.", n, keep, drop));
        w.push(format!("Numbers already given keep the text they were given (a number that carries {}'s code keeps it).", drop));
    }
    if plan["drop_action"] == json!("delete") {
        w.push(format!("{} is deleted. Its history stays in the audit log under its old id ({}).", drop, plan["drop"]["id"].as_str().unwrap_or("")));
    }
    w
}

fn spend(db: &Connection, token: &str) -> Option<(String, String, String, String, String, String, u64)> {
    if token.is_empty() {
        return None;
    }
    let h = hex(&Sha256::digest(token.as_bytes()));
    let row = db
        .query_row(
            "SELECT actor, via_key, entity, keep_id, drop_id, digest, expires_at FROM _merge_tokens WHERE hash = ?1",
            params![h],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, i64>(6)? as u64)),
        )
        .ok()?;
    // gone either way; only the call that removed it may use it
    let n = db.execute("DELETE FROM _merge_tokens WHERE hash = ?1", params![h]).unwrap_or(0);
    (n == 1).then_some(row)
}

/// `POST /api/v1/records/{Entity}/{keep}/merge`, body `{drop}` (the preview)
/// or `{drop, confirm_token}` (the merge).
pub fn run(db: &Connection, contract: &Value, actor: &Actor, ent: &str, keep_id: &str, body: &str) -> Result<(u16, Value), ApiErr> {
    let b = crate::parse_body(if body.trim().is_empty() { "{}" } else { body })?;
    let drop_id = b.get("drop").and_then(|d| d.as_str()).filter(|d| !d.is_empty()).ok_or_else(|| bad("give `drop`, the id of the record to merge into this one".into()))?.to_string();
    let edef = contract.pointer(&format!("/entities/{}", ent)).ok_or((404, "unknown_entity", format!("unknown entity `{}`", ent), None))?.clone();
    if edef.get("merge").filter(|m| m.is_object()).is_none() {
        return Err((400, "not_mergeable", format!("{} records cannot be merged (the contract has no `merge` for {})", ent, ent), None));
    }
    // out of reach reads as not found, as everywhere else
    for id in [keep_id, drop_id.as_str()] {
        let rec = get_one(db, ent, id)?;
        if !access::can(db, contract, &edef, actor, "read", &rec) {
            return Err((404, "not_found", format!("{} `{}` not found", ent, id), None));
        }
        if !access::can(db, contract, &edef, actor, "update", &rec) {
            return Err(crate::denied(&format!("merge this {}", ent)));
        }
    }
    if !allowed(contract, &edef, actor) {
        return Err(crate::denied(&format!("merge {} records", ent)));
    }
    if !db.transactional() {
        return Err((501, "merge_not_supported", "this server's database cannot undo a half-finished merge (Cloudflare Worker), so merging is not available here".into(), None));
    }
    let user = access::user_binding(contract, actor);
    let view = View { db, contract, actor };
    let plan = || plan_with_vias(db, contract, ent, keep_id, &drop_id, &user, true, Some(&view));
    let token = b.get("confirm_token").and_then(|t| t.as_str()).unwrap_or("");
    if token.is_empty() {
        let (p, vias) = plan()?;
        let defs = stored_rollups::defs(contract);
        if affects_rollups(&p, &defs) {
            // The same recount as confirmation, with every write undone.
            db.transaction(|| -> Result<(), ApiErr> {
                db.execute_batch("SAVEPOINT merge_preview").map_err(dberr)?;
                let mut touched = BTreeMap::new();
                let result = apply(&view, &p, &mut touched).and_then(|_| recount_rollups(&view, &defs, &touched));
                db.execute_batch("ROLLBACK TO SAVEPOINT merge_preview; RELEASE SAVEPOINT merge_preview").map_err(dberr)?;
                result
            }).map_err(dberr).and_then(|r| r).map_err(|e| view.api_error(e))?;
        }
        let mut buf = [0u8; 32];
        getrandom::getrandom(&mut buf).map_err(|e| (500, "no_random", e.to_string(), None))?;
        let token = format!("mt_{}", hex(&buf));
        let expires = crate::unix_millis() + TOKEN_TTL_MS;
        let _ = db.execute("DELETE FROM _merge_tokens WHERE expires_at < ?1", params![crate::unix_millis() as i64]);
        db.execute(
            "INSERT INTO _merge_tokens (hash, actor, via_key, entity, keep_id, drop_id, digest, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![hex(&Sha256::digest(token.as_bytes())), actor.name, if actor.key { "key" } else { "person" }, ent, keep_id, drop_id, digest(&p), expires as i64],
        )
        .map_err(|e| view.api_error(dberr(e)))?;
        let mut out = shown(&view, &p, &vias);
        out["warnings"] = json!(warnings(&out));
        out["confirm_token"] = json!(token);
        out["expires_at"] = json!(crate::iso(expires));
        out["can_confirm"] = json!(!actor.key);
        return Ok((200, out));
    }
    // the merge: a person, with a token minted for exactly this
    if actor.key {
        return Err((403, "person_required", "a merge is confirmed by a person signed in, not with an API key: show the preview to the person and let them confirm it".into(), None));
    }
    let Some((who, via, tent, tkeep, tdrop, want, expires)) = spend(db, token) else { return Err((409, "bad_token", BAD_TOKEN.into(), None)) };
    if who != actor.name || via != "person" || tent != ent || tkeep != keep_id || tdrop != drop_id || expires <= crate::unix_millis() {
        return Err((409, "bad_token", BAD_TOKEN.into(), None));
    }
    let done = db.transaction(|| -> Result<Value, ApiErr> {
        crate::documents::lock_template_writes(db, contract)?;
        let loader = crate::lookups::Loader::new(db, contract);
        let _access = crate::documents::scope_template_write_access(&loader, actor)?;
        let before = crate::documents::templates_before_write(&loader, Some(actor))?;
        let (p, vias) = plan()?;
        if digest(&p) != want {
            return Err((409, "stale_preview", STALE.into(), None));
        }
        let out = shown(&view, &p, &vias);
        let mut touched = BTreeMap::new();
        apply(&view, &p, &mut touched)?;
        recount_rollups(&view, &stored_rollups::defs(contract), &touched)?;
        check_end(&view, &out, &touched)?;
        let loader = crate::lookups::Loader::new(db, contract);
        crate::documents::check_template_write(&loader, &before, Some(actor), |ent, id| touched.contains_key(&(ent.into(), id.into())))?;
        let (who, surface) = crate::ctx();
        db.execute(
            "INSERT INTO _merges (id, entity, keep_id, drop_id, at, actor, surface, plan) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![crate::new_id(), ent, keep_id, drop_id, now(), who, surface, p.to_string()],
        )
        .map_err(dberr)?;
        Ok(out)
    });
    let mut out = done.map_err(dberr).and_then(|r| r).map_err(|e| view.api_error(e))?;
    out["merged"] = json!(true);
    Ok((200, out))
}

/// Writes a record's data as the merge leaves it: its indexed computed values
/// worked out again, a new version, one audit line. Nothing else runs.
fn put(db: &Connection, ent: &str, edef: &Value, id: &str, mut data: Map<String, Value>, note: &str) -> Result<(), ApiErr> {
    let only: BTreeSet<String> = crate::stored_computed(edef).into_iter().collect();
    if !only.is_empty() {
        let mut rec = Value::Object(data);
        keelson_engine::Computed::compile_only(edef, &only).apply(edef, &mut rec);
        data = match rec {
            Value::Object(m) => m,
            _ => Map::new(),
        };
    }
    db.execute(
        &format!("UPDATE \"{}\" SET data = ?1, version = version + 1, updated_at = ?2 WHERE id = ?3", ent),
        params![Value::Object(data).to_string(), now(), id],
    )
    .map_err(dberr)?;
    audit(db, ent, id, note);
    Ok(())
}

fn apply(view: &View<'_>, p: &Value, touched: &mut BTreeMap<(String, String), Map<String, Value>>) -> Result<(), ApiErr> {
    let View { db, contract, actor } = *view;
    let ents = entities(contract);
    let ent = p["entity"].as_str().unwrap_or("");
    let edef = &ents[ent];
    let keep_id = p["keep"]["id"].as_str().unwrap_or("");
    let drop_id = p["drop"]["id"].as_str().unwrap_or("");
    for c in p["collapse"].as_array().into_iter().flatten() {
        apply(view, &c["plan"], touched)?;
    }
    let mut remember = |entity: &str, id: &str, data: &Map<String, Value>| {
        touched.entry((entity.to_string(), id.to_string())).or_insert_with(|| data.clone());
    };
    for mv in p["moves"].as_array().into_iter().flatten() {
        let other = mv["entity"].as_str().unwrap_or("");
        let field = mv["field"].as_str().unwrap_or("");
        let odef = &ents[other];
        for id in mv["ids"].as_array().into_iter().flatten().filter_map(|i| i.as_str()) {
            let Some(mut data) = raw(db, other, id) else { continue };
            if data.get(field) != Some(&json!(drop_id)) {
                continue;
            }
            remember(other, id, &data);
            // a link of the kept record to the dropped one would point at itself
            let to = if other == ent && id == keep_id { Value::Null } else { json!(keep_id) };
            data.insert(field.to_string(), to);
            put(db, other, odef, id, data, &format!("merge: {} {} → {}", field, drop_id, keep_id))?;
        }
    }
    // the kept record: empty fields filled, then what the contract sets
    let fill = p["fill"].as_object().cloned().unwrap_or_default();
    let keep_set = p["keep_set"].as_object().cloned().unwrap_or_default();
    if let Some(mut data) = raw(db, ent, keep_id) {
        remember(ent, keep_id, &data);
        for (k, v) in fill.iter().chain(keep_set.iter()) {
            data.insert(k.clone(), v.clone());
        }
        // the files of a file field filled from the dropped record now belong to the kept one
        for (k, _) in fill.iter() {
            if edef.pointer(&format!("/fields/{}/type", k)).and_then(|t| t.as_str()) == Some("file") {
                let _ = db.execute(
                    "UPDATE _files SET record_id = ?1 WHERE entity = ?2 AND record_id = ?3 AND field = ?4 AND detached_at IS NULL",
                    params![keep_id, ent, drop_id, k],
                );
                // and a file it only links to (`reuse`) stays linked, now from the kept record
                let _ = db.execute(
                    "UPDATE _file_links SET record_id = ?1 WHERE entity = ?2 AND record_id = ?3 AND field = ?4 AND removed_at IS NULL",
                    params![keep_id, ent, drop_id, k],
                );
            }
        }
        put(db, ent, edef, keep_id, data, &format!("merged {} into this", drop_id))?;
    }
    match &p["drop_action"] {
        Value::String(s) if s == "delete" => {
            // nothing may still point at it: every link was moved above
            for (other, field) in links_to(contract, ent) {
                let n = ids_where(db, &other, &field, drop_id).into_iter().filter(|i| !(other == ent && i == drop_id)).count();
                if n > 0 {
                    let message = if actor.all_data {
                        format!("cannot delete this {}: {} {} record(s) still refer to it through `{}`", ent, n, other, field)
                    } else {
                        "cannot delete a record that another record still refers to".into()
                    };
                    return Err((409, "in_use", message, None));
                }
            }
            if let Some(data) = raw(db, ent, drop_id) {
                remember(ent, drop_id, &data);
            }
            db.execute(&format!("DELETE FROM \"{}\" WHERE id = ?1", ent), params![drop_id]).map_err(dberr)?;
            db.execute("DELETE FROM _rollup_values WHERE entity = ?1 AND id = ?2", params![ent, drop_id]).map_err(dberr)?;
            audit(db, ent, drop_id, &format!("merged into {} and deleted", keep_id));
            crate::automations::clock::on_delete(db, ent, drop_id);
            crate::files::detach_record(db, ent, drop_id);
            crate::push::on_delete(db, ent, drop_id)?;
        }
        d => {
            if let Some(mut data) = raw(db, ent, drop_id) {
                remember(ent, drop_id, &data);
                for (k, v) in d.get("set").and_then(|s| s.as_object()).into_iter().flatten() {
                    data.insert(k.clone(), v.clone());
                }
                put(db, ent, edef, drop_id, data, &format!("merged into {}", keep_id))?;
            }
        }
    }
    Ok(())
}

fn affects_rollups(p: &Value, defs: &[stored_rollups::Def<'_>]) -> bool {
    let relevant = |e: &Value| defs.iter().any(|d| e == d.parent || e == d.child);
    relevant(&p["entity"])
        || p["moves"].as_array().into_iter().flatten().any(|m| relevant(&m["entity"]))
        || p["collapse"].as_array().into_iter().flatten().any(|m| affects_rollups(&m["plan"], defs))
}

/// Use the before and final links to find just the parents affected by the
/// merge. Skip deleted parents and test surviving floors on the final totals.
fn recount_rollups(view: &View<'_>, defs: &[stored_rollups::Def<'_>], touched: &BTreeMap<(String, String), Map<String, Value>>) -> Result<(), ApiErr> {
    if defs.is_empty() {
        return Ok(());
    }
    let after: BTreeMap<_, _> = touched.keys().map(|(ent, id)| ((ent.as_str(), id.as_str()), raw(view.db, ent, id))).collect();
    for d in defs {
        let mut parents = BTreeSet::new();
        for ((ent, id), before) in touched {
            let new = after[&(ent.as_str(), id.as_str())].as_ref();
            if ent == d.parent && new.is_some() {
                parents.insert(id.as_str());
            }
            if ent == d.child {
                parents.extend([Some(before), new].into_iter().flatten().filter_map(|r| r.get(d.via).and_then(Value::as_str)));
            }
        }
        for id in parents {
            if after.get(&(d.parent, id)).is_some_and(Option::is_none) {
                continue;
            }
            stored_rollups::recount(view.db, d, id).map_err(|mut e| {
                // A floor's message is contract text and contains no record
                // values. Keep the field itself out of a restricted reply.
                if !view.actor.all_data && e.3.is_some() {
                    e.3 = None;
                }
                e
            })?;
        }
    }
    Ok(())
}

/// Did this record appear in the caller's view before the merge?
fn lists_record(view: &Value, ent: &str, id: &str) -> bool {
    (view["entity"] == ent && (view["keep"]["id"] == id || view["drop"]["id"] == id))
        || view["moves"].as_array().into_iter().flatten().any(|m| {
            m["entity"] == ent && m["ids"].as_array().into_iter().flatten().any(|i| i == id)
        })
        || view["collapse"].as_array().into_iter().flatten().any(|c| lists_record(&c["plan"], ent, id))
}

/// Every record the merge wrote must still keep its own rules and `unique`
/// fields, as it is left; the first that does not undoes the merge.
fn check_end(view: &View<'_>, shown: &Value, touched: &BTreeMap<(String, String), Map<String, Value>>) -> Result<(), ApiErr> {
    let View { db, contract, actor } = *view;
    let ents = entities(contract);
    let loader = crate::lookups::Loader::new(db, contract);
    for ((ent, id), before) in touched {
        let Some(edef) = ents.get(ent) else { continue };
        let Ok(rec) = get_one(db, ent, id) else { continue };
        // A change that fails its checks cannot grant access to the error's details.
        let readable = || lists_record(shown, ent, id) && access::can(db, contract, edef, actor, "read", &rec);
        let mut worked = rec.clone();
        crate::work_out(&loader, ent, edef, Some(id), &mut worked);
        if let Some((rule, v)) = keelson_engine::invariant_failures(edef, &worked).next() {
            let mut message = format!("the merge would break a rule of {}", ent);
            if readable() {
                let label_rec = if actor.all_data { rec.clone() } else { Value::Object(before.clone()) };
                let who = labels::template_for(contract, edef, actor)
                    .filter(|t| {
                        // A linked label can expose values written only inside the failed merge.
                        actor.all_data || !labels::fields_of(t).iter().filter_map(|f| f.split_once('.')).any(|(link, _)| {
                            crate::lookups::ref_target(edef, link).zip(before.get(link).and_then(Value::as_str))
                                .is_some_and(|(target, linked_id)| touched.contains_key(&(target.to_string(), linked_id.to_string())))
                        })
                    })
                    .and_then(|t| labels::name(db, edef, &t, &label_rec))
                    .unwrap_or_else(|| id.clone());
                message.push_str(&format!(" {}", who));
                let hide = access::hidden_paths(contract, edef, actor);
                // Diagnostics can describe values produced only inside this failed merge.
                if (actor.all_data || v.code == "invariant_failed")
                    && rule["expr"].as_str().is_some_and(|expr| !access::expr_reveals(expr, &hide))
                    && v.field.as_ref().is_none_or(|f| !hide.contains(f))
                {
                    return Err((422, "merge_refused", format!("{}: {}", message, v.message), v.field));
                }
            }
            return Err((422, "merge_refused", message, None));
        }
        if let Some(data) = raw(db, ent, id) {
            if let Err(e) = crate::check_unique(db, ent, edef, &data, Some(id)) {
                let hide = access::hidden(contract, edef, actor);
                // A value written during a failed merge could come from a hidden input.
                let private_value = |f: &str| hide.contains(f) || (!actor.all_data && data.get(f).is_some_and(|v| {
                    before.get(f) != Some(v) || crate::lookups::ref_target(edef, f).is_some()
                }));
                let hidden_field = e.3.as_ref().is_some_and(|f| {
                    private_value(f)
                        || edef["fields"][f].pointer("/code/from").and_then(Value::as_str).is_some_and(private_value)
                        || crate::unique_keys(edef).iter().any(|key| key.first() == Some(f) && key.iter().any(|k| hide.contains(k)))
                });
                if !readable() || hidden_field {
                    return Err((e.0, e.1, format!("the merge would break a uniqueness rule of {}", ent), None));
                }
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Contract checks for `merge:` on an entity.
pub fn check(contract: &Value) -> Vec<String> {
    let ents = entities(contract);
    let roles: BTreeSet<String> = contract.get("roles").and_then(|r| r.as_object()).map(|r| r.keys().cloned().collect()).unwrap_or_default();
    let mut errs = vec![];
    for (name, edef) in &ents {
        let Some(m) = edef.get("merge") else { continue };
        let at = format!("{}.merge", name);
        let Some(m) = m.as_object() else {
            errs.push(format!("{}: must be a map (roles, refuse, collapse, keep, drop)", at));
            continue;
        };
        for k in m.keys() {
            if !["roles", "refuse", "collapse", "keep", "drop"].contains(&k.as_str()) {
                errs.push(format!("{}.{}: unknown key (use roles, refuse, collapse, keep, drop)", at, k));
            }
        }
        match m.get("roles") {
            Some(Value::Array(rs)) => {
                for r in rs {
                    match r.as_str() {
                        Some(r) if roles.contains(r) => {}
                        _ => errs.push(format!("{}.roles: `{}` is not a role of the contract", at, r.as_str().map(String::from).unwrap_or_else(|| r.to_string()))),
                    }
                }
            }
            None => errs.push(format!("{}.roles: say who may merge (a list of roles; administrators always may)", at)),
            Some(_) => errs.push(format!("{}.roles: must be a list of roles", at)),
        }
        let expr_ok = |src: &str, where_: &str, errs: &mut Vec<String>| {
            match keelson_expr::parse(src) {
                Err(e) => errs.push(format!("{}: `{}`: {}", where_, src, e.0)),
                Ok(ast) => {
                    let (_, calls) = keelson_expr::references(&ast);
                    if calls.iter().any(|c| keelson_expr::LOOKUPS.contains(&c.as_str())) {
                        errs.push(format!("{}: find(), count() and unique_code() work in automations only; use a rollup on the entity (`drop.<rollup>`)", where_));
                    }
                    for p in keelson_expr::paths(&ast) {
                        if !matches!(p[0].as_str(), "keep" | "drop" | "user" | "null" | "true" | "false") {
                            errs.push(format!("{}: `{}`: a merge rule reads `keep.<field>`, `drop.<field>` or `user.<field>`", where_, p.join(".")));
                        }
                    }
                }
            }
        };
        for (i, r) in m.get("refuse").and_then(|r| r.as_array()).into_iter().flatten().enumerate() {
            let w = format!("{}.refuse[{}]", at, i);
            match r.get("when").and_then(|w| w.as_str()) {
                Some(src) => expr_ok(src, &w, &mut errs),
                None => errs.push(format!("{}: give `when` (an expression) and `message`", w)),
            }
            if r.get("message").and_then(|m| m.as_str()).is_none() {
                errs.push(format!("{}: give `message`, what the person is told", w));
            }
        }
        if m.get("refuse").is_some_and(|r| !r.is_array()) {
            errs.push(format!("{}.refuse: must be a list of {{when, message}}", at));
        }
        let set_ok = |set: Option<&Value>, where_: &str, errs: &mut Vec<String>| {
            for (k, src) in set.and_then(|s| s.as_object()).into_iter().flatten() {
                let f = edef.pointer(&format!("/fields/{}", k));
                if f.is_none() {
                    errs.push(format!("{}.{}: not a field of {}", where_, k, name));
                }
                if f.and_then(|f| f.get("type")).and_then(|t| t.as_str()) == Some("file") {
                    errs.push(format!("{}.{}: a file field cannot be set by a merge", where_, k));
                }
                match src.as_str() {
                    Some(s) => expr_ok(s, &format!("{}.{}", where_, k), errs),
                    None => errs.push(format!("{}.{}: must be an expression in quotes", where_, k)),
                }
            }
        };
        if let Some(k) = m.get("keep") {
            if k.get("set").is_none() || k.as_object().map(|o| o.len()) != Some(1) {
                errs.push(format!("{}.keep: must be {{ set: {{ field: expression }} }}", at));
            }
            set_ok(k.get("set"), &format!("{}.keep.set", at), &mut errs);
        }
        match m.get("drop") {
            None => errs.push(format!("{}.drop: say what happens to the merged-away record: `delete`, or {{ set: {{ field: expression }} }} to keep it marked", at)),
            Some(Value::String(s)) if s == "delete" => {
                if crate::connectors::service::entities(contract).iter().any(|(e, _)| e == name) {
                    errs.push(format!("{}.drop: {} records come from a connector and are never deleted; keep them marked with `set`", at, name));
                }
            }
            Some(d) if d.get("set").is_some() && d.as_object().map(|o| o.len()) == Some(1) => set_ok(d.get("set"), &format!("{}.drop.set", at), &mut errs),
            Some(_) => errs.push(format!("{}.drop: must be `delete` or {{ set: {{ field: expression }} }}", at)),
        }
        for (i, c) in m.get("collapse").and_then(|c| c.as_array()).into_iter().flatten().enumerate() {
            let w = format!("{}.collapse[{}]", at, i);
            let cent = c.get("entity").and_then(|v| v.as_str()).unwrap_or("");
            let via = c.get("via").and_then(|v| v.as_str()).unwrap_or("");
            let key = c.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let Some(cdef) = ents.get(cent) else {
                errs.push(format!("{}: give `entity` (an entity of the contract), `via` and `key`", w));
                continue;
            };
            if cdef.get("merge").is_none() {
                errs.push(format!("{}: {} has no `merge` of its own, so its records cannot be merged", w, cent));
            }
            let vdef = cdef.pointer(&format!("/fields/{}", via));
            if vdef.and_then(|v| v.get("type")).and_then(|t| t.as_str()) != Some("ref") || vdef.and_then(|v| v.get("entity")).and_then(|e| e.as_str()) != Some(name.as_str()) {
                errs.push(format!("{}.via: `{}` must be a ref field of {} to {}", w, via, cent, name));
            }
            let stored = cdef.pointer(&format!("/fields/{}", key)).is_some() || crate::stored_computed(cdef).contains(&key.to_string());
            if !stored {
                errs.push(format!("{}.key: `{}` must be a field of {} or a computed field kept with it (`index: true`)", w, key, cent));
            }
        }
        if m.get("collapse").is_some_and(|c| !c.is_array()) {
            errs.push(format!("{}.collapse: must be a list of {{entity, via, key}}", at));
        }
    }
    errs
}
