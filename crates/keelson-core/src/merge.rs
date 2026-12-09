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
use crate::{access, audit, dberr, get_one, labels, now, params, ApiErr, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A confirm token is valid for ten minutes.
pub const TOKEN_TTL_MS: u64 = 10 * 60 * 1000;

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _merge_tokens (hash TEXT PRIMARY KEY, actor TEXT NOT NULL, via_key TEXT NOT NULL, entity TEXT NOT NULL, keep_id TEXT NOT NULL, drop_id TEXT NOT NULL, digest TEXT NOT NULL, expires_at BIGINT NOT NULL);\
CREATE TABLE IF NOT EXISTS _merges (id TEXT PRIMARY KEY, entity TEXT NOT NULL, keep_id TEXT NOT NULL, drop_id TEXT NOT NULL, at TEXT NOT NULL, actor TEXT, surface TEXT, plan TEXT NOT NULL);";

const STALE: &str = "something about these records changed since the preview; preview the merge again and check what it will do now";
const BAD_TOKEN: &str = "that confirmation is not valid: it has expired, was already used, or belongs to a different merge; preview the merge again";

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
fn label_of(edef: &Value, rec: &Value) -> Value {
    labels::template(edef).and_then(|t| labels::of(&t, rec)).map(Value::String).unwrap_or(Value::Null)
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

fn eval(src: &str, b: &Value) -> Result<Value, ApiErr> {
    let ast = keelson_expr::parse(src).map_err(|e| (422, "rule_error", format!("`{}`: {}", src, e.0), None))?;
    keelson_expr::eval(&ast, b).map_err(|e| (422, "rule_error", format!("`{}`: {}", src, e.0), None))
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
    let ents = entities(contract);
    let edef = ents.get(ent).ok_or((404, "unknown_entity", format!("unknown entity `{}`", ent), None))?;
    let m = edef.get("merge").filter(|m| m.is_object()).ok_or((400, "not_mergeable", format!("{} records cannot be merged (the contract has no `merge` for {})", ent, ent), None))?;
    if keep_id == drop_id {
        return Err((422, "same_record", "those are the same record".into(), None));
    }
    let keep = get_one(db, ent, keep_id)?;
    let drop = get_one(db, ent, drop_id)?;
    if crate::lock_of(edef, &drop).is_some() {
        return Err((409, "record_locked", format!("this {} is locked in its current stage and cannot be merged away; merge the other way round", ent), None));
    }
    let b = bindings(db, contract, ent, edef, &keep, &drop, user);
    if top {
        for r in m.get("refuse").and_then(|r| r.as_array()).into_iter().flatten() {
            let when = r.get("when").and_then(|w| w.as_str()).unwrap_or("false");
            if eval(when, &b)? == Value::Bool(true) {
                let msg = r.get("message").and_then(|m| m.as_str()).unwrap_or("the contract refuses this merge");
                return Err((422, "merge_refused", msg.to_string(), None));
            }
        }
    }
    // children that are the same thing, merged first
    let mut collapse = vec![];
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
            let sub = plan(db, contract, cent, into, &id, user, false)?;
            if sub.get("drop_action") == Some(&json!("delete")) {
                deleted.insert((cent.to_string(), id.clone()));
            }
            collapsed.entry(cent.to_string()).or_default().insert(id.clone(), into.clone());
            collapse.push(json!({"entity": cent, "key": key, "value": k, "from": id, "into": into, "plan": sub}));
        }
    }
    // every link to the dropped record moves to the kept one
    let mut moves = vec![];
    for (other, field) in links_to(contract, ent) {
        let odef = &ents[&other];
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
                        return Err((409, "merge_busy", format!("a {} of this {} is being sent; try the merge again when it is sent", other, ent), None));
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
        keep_set.insert(k.clone(), eval(src.as_str().unwrap_or("null"), &b)?);
    }
    if keep_locked && !keep_set.is_empty() {
        return Err((409, "record_locked", format!("the kept {} is locked in its current stage, so the merge cannot change it", ent), None));
    }
    let drop_action = match m.get("drop") {
        Some(Value::String(s)) if s == "delete" => json!("delete"),
        Some(d) => {
            let mut set = Map::new();
            for (k, src) in d.get("set").and_then(|s| s.as_object()).into_iter().flatten() {
                set.insert(k.clone(), eval(src.as_str().unwrap_or("null"), &b)?);
            }
            json!({"set": set})
        }
        None => json!("delete"),
    };
    Ok(json!({
        "entity": ent,
        "keep": {"id": keep_id, "label": label_of(edef, &keep)},
        "drop": {"id": drop_id, "label": label_of(edef, &drop)},
        "collapse": collapse,
        "moves": moves,
        "fill": fill,
        "keep_set": keep_set,
        "drop_action": drop_action,
    }))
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
fn shown(db: &Connection, contract: &Value, actor: &Actor, plan: &Value) -> Value {
    let ents = &contract["entities"];
    let readable = |ent: &str, id: &str| {
        ents.get(ent).is_some_and(|edef| get_one(db, ent, id).is_ok_and(|rec| access::can(db, contract, edef, actor, "read", &rec)))
    };
    let ref_readable = |edef: &Value, field: &str, value: &Value| {
        actor.all_data || crate::lookups::ref_target(edef, field).zip(value.as_str()).is_none_or(|(ent, id)| readable(ent, id))
    };
    let mut p = plan.clone();
    if let Some(moves) = p.get_mut("moves").and_then(|m| m.as_array_mut()) {
        let mut kept = vec![];
        for mv in moves.iter() {
            let ent = mv["entity"].as_str().unwrap_or("");
            let ids: Vec<Value> = mv["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| i.as_str())
                .filter(|id| readable(ent, id))
                .map(|id| json!(id))
                .collect();
            // records the caller cannot read move too: the person is told how many, never which
            let all = mv["ids"].as_array().map_or(0, |a| a.len());
            let mut shown_mv = json!({"entity": ent, "field": mv["field"], "count": all, "ids": ids});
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
        cs.retain_mut(|c| {
            let ent = c["entity"].as_str().unwrap_or("");
            if !["from", "into"].iter().all(|&side| c[side].as_str().is_some_and(|id| readable(ent, id))) {
                *hidden_collapses.entry(ent.to_string()).or_default() += 1;
                return false;
            }
            let edef = &ents[ent];
            let hide = access::hidden(contract, edef, actor);
            if c["key"].as_str().is_some_and(|k| hide.contains(k) || !ref_readable(edef, k, &c["value"])) {
                c.as_object_mut().unwrap().remove("value");
            }
            c["plan"] = shown(db, contract, actor, &c["plan"]);
            true
        });
    }
    if !hidden_collapses.is_empty() {
        p["hidden_collapses"] = json!(hidden_collapses);
    }
    if let Some(edef) = ents.get(plan["entity"].as_str().unwrap_or("")) {
        if labels::template_for(contract, edef, actor).is_none() {
            p["keep"]["label"] = Value::Null;
            p["drop"]["label"] = Value::Null;
        }
        let hide = access::hidden(contract, edef, actor);
        for path in ["/fill", "/keep_set", "/drop_action/set"] {
            if let Some(o) = p.pointer_mut(path).and_then(|o| o.as_object_mut()) {
                // A filled reference can point to a child kept by a collapse.
                o.retain(|f, v| !hide.contains(f) && ref_readable(edef, f, v));
            }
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
    let token = b.get("confirm_token").and_then(|t| t.as_str()).unwrap_or("");
    if token.is_empty() {
        let p = plan(db, contract, ent, keep_id, &drop_id, &user, true)?;
        let mut buf = [0u8; 32];
        getrandom::getrandom(&mut buf).map_err(|e| (500, "no_random", e.to_string(), None))?;
        let token = format!("mt_{}", hex(&buf));
        let expires = crate::unix_millis() + TOKEN_TTL_MS;
        let _ = db.execute("DELETE FROM _merge_tokens WHERE expires_at < ?1", params![crate::unix_millis() as i64]);
        db.execute(
            "INSERT INTO _merge_tokens (hash, actor, via_key, entity, keep_id, drop_id, digest, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![hex(&Sha256::digest(token.as_bytes())), actor.name, if actor.key { "key" } else { "person" }, ent, keep_id, drop_id, digest(&p), expires as i64],
        )
        .map_err(dberr)?;
        let mut out = shown(db, contract, actor, &p);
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
        let p = plan(db, contract, ent, keep_id, &drop_id, &user, true)?;
        if digest(&p) != want {
            return Err((409, "stale_preview", STALE.into(), None));
        }
        let out = shown(db, contract, actor, &p);
        let mut touched: BTreeSet<(String, String)> = BTreeSet::new();
        apply(db, contract, &p, &mut touched)?;
        check_end(db, contract, actor, &out, &touched)?;
        let (who, surface) = crate::ctx();
        db.execute(
            "INSERT INTO _merges (id, entity, keep_id, drop_id, at, actor, surface, plan) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![crate::new_id(), ent, keep_id, drop_id, now(), who, surface, p.to_string()],
        )
        .map_err(dberr)?;
        Ok(out)
    });
    let mut out = done.map_err(dberr)??;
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

fn apply(db: &Connection, contract: &Value, p: &Value, touched: &mut BTreeSet<(String, String)>) -> Result<(), ApiErr> {
    let ents = entities(contract);
    let ent = p["entity"].as_str().unwrap_or("");
    let edef = &ents[ent];
    let keep_id = p["keep"]["id"].as_str().unwrap_or("");
    let drop_id = p["drop"]["id"].as_str().unwrap_or("");
    for c in p["collapse"].as_array().into_iter().flatten() {
        apply(db, contract, &c["plan"], touched)?;
    }
    for mv in p["moves"].as_array().into_iter().flatten() {
        let other = mv["entity"].as_str().unwrap_or("");
        let field = mv["field"].as_str().unwrap_or("");
        let odef = &ents[other];
        for id in mv["ids"].as_array().into_iter().flatten().filter_map(|i| i.as_str()) {
            let Some(mut data) = raw(db, other, id) else { continue };
            if data.get(field) != Some(&json!(drop_id)) {
                continue;
            }
            // a link of the kept record to the dropped one would point at itself
            let to = if other == ent && id == keep_id { Value::Null } else { json!(keep_id) };
            data.insert(field.to_string(), to);
            put(db, other, odef, id, data, &format!("merge: {} {} → {}", field, drop_id, keep_id))?;
            touched.insert((other.to_string(), id.to_string()));
        }
    }
    // the kept record: empty fields filled, then what the contract sets
    let fill = p["fill"].as_object().cloned().unwrap_or_default();
    let keep_set = p["keep_set"].as_object().cloned().unwrap_or_default();
    if let Some(mut data) = raw(db, ent, keep_id) {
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
        touched.insert((ent.to_string(), keep_id.to_string()));
    }
    match &p["drop_action"] {
        Value::String(s) if s == "delete" => {
            // nothing may still point at it: every link was moved above
            for (other, field) in links_to(contract, ent) {
                let n = ids_where(db, &other, &field, drop_id).into_iter().filter(|i| !(other == ent && i == drop_id)).count();
                if n > 0 {
                    return Err((409, "in_use", format!("cannot delete this {}: {} {} record(s) still refer to it through `{}`", ent, n, other, field), None));
                }
            }
            db.execute(&format!("DELETE FROM \"{}\" WHERE id = ?1", ent), params![drop_id]).map_err(dberr)?;
            audit(db, ent, drop_id, &format!("merged into {} and deleted", keep_id));
            crate::automations::clock::on_delete(db, ent, drop_id);
            crate::files::detach_record(db, ent, drop_id);
            crate::push::on_delete(db, ent, drop_id)?;
        }
        d => {
            if let Some(mut data) = raw(db, ent, drop_id) {
                for (k, v) in d.get("set").and_then(|s| s.as_object()).into_iter().flatten() {
                    data.insert(k.clone(), v.clone());
                }
                put(db, ent, edef, drop_id, data, &format!("merged into {}", keep_id))?;
                touched.insert((ent.to_string(), drop_id.to_string()));
            }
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
fn check_end(db: &Connection, contract: &Value, actor: &Actor, view: &Value, touched: &BTreeSet<(String, String)>) -> Result<(), ApiErr> {
    let ents = entities(contract);
    let loader = crate::lookups::Loader::new(db, contract);
    for (ent, id) in touched {
        let Some(edef) = ents.get(ent) else { continue };
        let Ok(rec) = get_one(db, ent, id) else { continue };
        // A change that fails its checks cannot grant access to the error's details.
        let readable = || lists_record(view, ent, id) && access::can(db, contract, edef, actor, "read", &rec);
        let mut worked = rec.clone();
        crate::work_out(&loader, ent, edef, Some(id), &mut worked);
        if let Some((rule, v)) = keelson_engine::invariant_failures(edef, &worked).next() {
            let mut message = format!("the merge would break a rule of {}", ent);
            if readable() {
                let who = labels::template_for(contract, edef, actor).and_then(|t| labels::of(&t, &rec)).unwrap_or_else(|| id.clone());
                message.push_str(&format!(" {}", who));
                let hide = access::hidden_paths(contract, edef, actor);
                if rule["expr"].as_str().is_some_and(|expr| !access::expr_reveals(expr, &hide)) && v.field.as_ref().is_none_or(|f| !hide.contains(f)) {
                    return Err((422, "merge_refused", format!("{}: {}", message, v.message), v.field));
                }
            }
            return Err((422, "merge_refused", message, None));
        }
        if let Some(data) = raw(db, ent, id) {
            if let Err(e) = crate::check_unique(db, ent, edef, &data, Some(id)) {
                let hide = access::hidden(contract, edef, actor);
                let hidden_field = e.3.as_ref().is_some_and(|f| {
                    hide.contains(f)
                        || edef["fields"][f].pointer("/code/from").and_then(Value::as_str).is_some_and(|from| hide.contains(from))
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
