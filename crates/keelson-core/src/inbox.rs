//! The approval inbox: `GET /api/v1/inbox` (MCP `my_pending_approvals`)
//! lists every record, of every entity, on which the caller may make an
//! approval decision right now.
//!
//! ```yaml
//! lifecycle:
//!   transitions:
//!     - { name: submit, from: [Draft], to: Pending }
//!     - name: approve
//!       from: [Pending]
//!       to: Approved
//!       roles: [manager]
//!       approval: true                       # a decision someone is waiting for
//!     - name: send_back
//!       from: [Pending, Approved]
//!       to: Draft
//!       roles: [manager]
//!       inputs: [reject_reason]
//!       guard: "trim(reject_reason) != ''"
//!       approval: { title: Send back, from: [Pending] }
//! ```
//!
//! - `approval: true` marks a move as an approval decision. The map form
//!   takes `title` (what the decision button says; default: the move's
//!   title) and `from` (the states in which the move is a decision someone is
//!   waiting for; default: all of the move's `from`). A state is *waiting for
//!   approval* when an approval move leaves it (within its `from`): above,
//!   `Pending` is, `Approved` is not although `send_back` also leaves it.
//! - A record is listed when the caller may read it and make at least one of
//!   those moves on it right now, with every check the save itself makes:
//!   update access, the move's `roles`, its guard, the record's invariants,
//!   locks and fields the caller may not write. A guard that reads one of
//!   the move's `inputs` cannot be known before the person fills them: that
//!   move is listed with `needs_input: true` (its other checks still apply).
//! - Each item: `{ entity, id, version, label, state, waiting_since,
//!   summary, decisions: [{ move, title, to, inputs: [{ field, title, type,
//!   values }], needs_input }] }`. `summary` holds the entity's `list`
//!   columns the caller may read (not the stage, nor what the label shows); `waiting_since` is the record's last
//!   change (`updated_at`), which is when it arrived when the waiting state
//!   is one of `lock_states` (nothing but a move changes it there).
//!   `_labels` names the records and the records their links point at.
//! - Newest waiting first, at most `limit` (default 50, at most 200);
//!   `count` is how many were found and `truncated` is true when there may
//!   be more. `can_approve` is false when no entity has a decision the
//!   caller's roles allow (a front-end hides its inbox then).
//! - The cost is bounded: only entities with approval moves the caller's
//!   roles allow are read, each with one query on the (indexed) lifecycle
//!   field for at most `SCAN` records, and after `BUDGET_MS` no further
//!   entity is read.
//! - A decision is made with the ordinary record update (`PATCH
//!   /api/v1/records/{Entity}/{id}` with the lifecycle field set to `to` and
//!   the inputs; MCP `update_record`), so every rule applies there again.
use crate::auth::Actor;
use crate::{access, approvals, display, labels, parts, pct, record, ApiErr, Connection};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// Records in waiting states one entity's query reads at most.
pub const SCAN: usize = 200;
/// After this long no further entity is read.
pub const BUDGET_MS: u64 = 600;

fn strs(v: Option<&Value>) -> Vec<&str> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

fn transitions(edef: &Value) -> &[Value] {
    edef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

/// Is move `t` an approval decision, and in which states?
pub fn approval_from(t: &Value) -> Option<Vec<String>> {
    let own = || strs(t.get("from")).into_iter().map(String::from).collect::<Vec<_>>();
    match t.get("approval") {
        Some(Value::Bool(true)) => Some(own()),
        Some(Value::Object(m)) => Some(match m.get("from") {
            Some(f) => strs(Some(f)).into_iter().map(String::from).collect(),
            None => own(),
        }),
        _ => None,
    }
}

/// The states of `edef` that are waiting for approval.
pub fn waiting_states(edef: &Value) -> BTreeSet<String> {
    transitions(edef).iter().filter_map(approval_from).flatten().collect()
}

fn move_title(t: &Value) -> String {
    let from = |v: Option<&Value>| v.and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(String::from);
    from(t.pointer("/approval/title"))
        .or_else(|| from(t.get("title")))
        .or_else(|| from(t.get("name")).map(|n| display::humanise(&n)))
        .unwrap_or_else(|| format!("Move to {}", t.get("to").and_then(|x| x.as_str()).unwrap_or("?")))
}

/// Contract checks for `approval` on a move.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for (i, t) in transitions(edef).iter().enumerate() {
            let Some(a) = t.get("approval") else { continue };
            let at = format!("{}.lifecycle.{}.approval", ename, t.get("name").and_then(|n| n.as_str()).map(String::from).unwrap_or_else(|| i.to_string()));
            match a {
                Value::Bool(_) => {}
                Value::Object(m) => {
                    for k in m.keys().filter(|k| !matches!(k.as_str(), "title" | "from")) {
                        errs.push(format!("{}: unknown option `{}` (use title, from)", at, k));
                    }
                    if m.get("title").map(|v| !v.is_string()).unwrap_or(false) {
                        errs.push(format!("{}.title: must be text", at));
                    }
                    if let Some(f) = m.get("from") {
                        let own = strs(t.get("from"));
                        match f.as_array() {
                            Some(list) if !list.is_empty() && list.iter().all(|s| s.is_string()) => {
                                for s in strs(Some(f)).into_iter().filter(|s| !own.contains(s)) {
                                    errs.push(format!("{}.from: `{}` is not one of the states this move leaves ({})", at, s, own.join(", ")));
                                }
                            }
                            _ => errs.push(format!("{}.from: must be a list of states the move leaves, e.g. [{}]", at, own.first().copied().unwrap_or("Pending"))),
                        }
                    }
                }
                _ => errs.push(format!("{}: must be true, or {{ title, from }}", at)),
            }
            if t.get("approval").is_some() && t.get("to").and_then(|x| x.as_str()).is_none() {
                errs.push(format!("{}: an approval move needs `to`", at));
            }
        }
        // a terminal state never waits: nothing can leave it
        let terminal = strs(edef.pointer("/lifecycle/terminal"));
        for s in waiting_states(edef).iter().filter(|s| terminal.contains(&s.as_str())) {
            errs.push(format!("{}.lifecycle: `{}` is terminal, so no approval can be waiting in it", ename, s));
        }
    }
    errs
}

/// Could this caller ever make one of `edef`'s approval decisions (roles and
/// access, before any record is read)?
fn may_decide(contract: &Value, edef: &Value, actor: &Actor) -> bool {
    access::may_ever(contract, edef, actor, "read")
        && access::may_ever(contract, edef, actor, "update")
        && transitions(edef).iter().any(|t| approval_from(t).is_some() && approvals::may_move_for(contract, edef, actor, t))
}

/// The decisions `actor` may make on `cur` (a stored record of `ent`) right now.
fn decisions(db: &Connection, contract: &Value, ent: &str, edef: &Value, actor: &Actor, cur: &Value, no_write: &BTreeSet<String>) -> Vec<Value> {
    let Some(field) = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()) else { return vec![] };
    let state = cur.get(field).and_then(|s| s.as_str()).unwrap_or("");
    if no_write.contains(field) || !access::can(db, contract, edef, actor, "update", cur) {
        return vec![];
    }
    // a part of a locked header cannot move (as a save would be refused)
    if parts::check_locks(db, contract, actor, ent, &parts::parents(db, contract, edef, cur)).is_err() {
        return vec![];
    }
    let fields = edef.get("fields").and_then(|f| f.as_object());
    let base: Map<String, Value> = cur.as_object().into_iter().flatten().filter(|(k, _)| fields.map(|f| f.contains_key(*k)).unwrap_or(false)).map(|(k, v)| (k.clone(), v.clone())).collect();
    let old = Value::Object(base.clone());
    let hide = access::hidden(contract, edef, actor);
    let mut out = vec![];
    for t in transitions(edef) {
        let Some(from) = approval_from(t) else { continue };
        let Some(to) = t.get("to").and_then(|x| x.as_str()) else { continue };
        if !from.iter().any(|s| s == state) || !strs(t.get("from")).contains(&state) || !approvals::may_move_for(contract, edef, actor, t) {
            continue;
        }
        let inputs = strs(t.get("inputs"));
        // an input the caller may not write or see would refuse the save
        if inputs.iter().any(|k| no_write.contains(*k) || hide.contains(*k)) {
            continue;
        }
        // a guard that reads what the person types in is only known then
        let needs_input = t
            .get("guard")
            .and_then(|g| g.as_str())
            .and_then(|g| keelson_expr::parse(g).ok())
            .map(|e| keelson_expr::references(&e).0.iter().any(|f| inputs.contains(&f.as_str())))
            .unwrap_or(false);
        let mut input = Map::new();
        input.insert(field.to_string(), json!(to));
        let Ok(validated) = crate::validate(edef, &input, Some(base.clone())) else { continue };
        let ok = if needs_input {
            // the guard waits for the inputs; everything else is checked without it
            let mut e2 = edef.clone();
            if let Some(ts) = e2.pointer_mut("/lifecycle/transitions").and_then(|x| x.as_array_mut()) {
                for x in ts.iter_mut().filter(|x| x.get("to") == t.get("to") && x.get("from") == t.get("from")) {
                    if let Some(o) = x.as_object_mut() {
                        o.remove("guard");
                    }
                }
            }
            dry_run(db, contract, ent, &e2, cur, &old, validated, actor)
        } else {
            dry_run(db, contract, ent, edef, cur, &old, validated, actor)
        };
        if !ok {
            continue;
        }
        let ins: Vec<Value> = inputs
            .iter()
            .filter_map(|k| {
                let d = edef.pointer(&format!("/fields/{}", k))?;
                Some(json!({"field": k, "title": crate::label(k, d), "type": d.get("type"), "values": d.get("values")}))
            })
            .collect();
        out.push(json!({"move": t.get("name"), "title": move_title(t), "field": field, "to": to, "inputs": ins, "needs_input": needs_input}));
    }
    out
}

/// Would the save that makes this move pass the engine's rules? Nothing is written.
#[allow(clippy::too_many_arguments)]
fn dry_run(db: &Connection, contract: &Value, ent: &str, edef: &Value, cur: &Value, old: &Value, validated: Map<String, Value>, actor: &Actor) -> bool {
    let id = cur.get("id").and_then(|i| i.as_str());
    if crate::check_lock_moves(ent, edef, old, &validated).is_err() {
        return false;
    }
    match crate::rules(db, contract, ent, id, edef, Some(old), validated, actor) {
        Ok(data) => access::can(db, contract, edef, actor, "update", &Value::Object(data)),
        Err(_) => false,
    }
}

/// `GET /api/v1/inbox?limit=&entity=` (entity repeatable: only those).
pub fn run(db: &Connection, contract: &Value, actor: &Actor, query: &str) -> Result<Value, ApiErr> {
    let mut limit = 50usize;
    let mut only: BTreeSet<String> = BTreeSet::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = pct(v);
        match pct(k).as_str() {
            "limit" => limit = v.parse::<usize>().map_err(|_| (400, "bad_request", "limit must be a number".to_string(), Some("limit".to_string())))?.clamp(1, 200),
            "entity" => {
                only.insert(v);
            }
            other => return Err((400, "unknown_filter", format!("the inbox takes limit and entity, not `{}`", other), Some(other.to_string()))),
        }
    }
    let empty = Map::new();
    let ents = contract.get("entities").and_then(|e| e.as_object()).unwrap_or(&empty);
    for e in &only {
        if !ents.contains_key(e) {
            return Err((404, "unknown_entity", format!("unknown entity `{}`", e), Some("entity".to_string())));
        }
    }
    let all: Vec<String> = ents.keys().cloned().collect();
    let mut found: Vec<(Value, Value)> = vec![];
    let mut names: Map<String, Value> = Map::new();
    let mut truncated = false;
    let mut can_approve = false;
    let started = crate::unix_millis();
    // menu order first, then any entity that is not in the menu
    let mut order = display::menu_sequence(contract, &all);
    for n in &all {
        if !order.contains(n) {
            order.push(n.clone());
        }
    }
    for ent in order {
        let edef = &ents[&ent];
        let waiting = waiting_states(edef);
        if waiting.is_empty() || (!only.is_empty() && !only.contains(&ent)) || !may_decide(contract, edef, actor) {
            continue;
        }
        can_approve = true;
        if crate::unix_millis().saturating_sub(started) > BUDGET_MS {
            truncated = true;
            continue;
        }
        let Some(field) = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()) else { continue };
        let marks: Vec<String> = (1..=waiting.len()).map(|i| format!("?{}", i)).collect();
        let sql = format!(
            "SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE {} IN ({}) ORDER BY updated_at DESC LIMIT {}",
            ent,
            db.data_field(field),
            marks.join(", "),
            SCAN
        );
        let Ok(mut st) = db.prepare(&sql) else { continue };
        let binds: Vec<crate::db::Param> = waiting.iter().map(crate::db::ToParam::to_param).collect();
        let rows: Vec<Value> = match st.query_map(binds, |r| Ok(record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))) {
            Ok(rows) => rows.flatten().collect(),
            Err(_) => continue,
        };
        if rows.len() >= SCAN {
            truncated = true;
        }
        let hide = access::hidden(contract, edef, actor);
        let no_write = access::unwritable(contract, edef, actor);
        let label = labels::template_for(contract, edef, actor);
        let cols: Vec<String> = match edef.get("list").and_then(|l| l.as_array()) {
            Some(l) => l.iter().filter_map(|c| c.as_str()).map(String::from).collect(),
            None => edef.get("fields").and_then(|f| f.as_object()).map(|f| f.keys().take(6).cloned().collect()).unwrap_or_default(),
        };
        // the label's own fields are not repeated in the summary
        let in_label: BTreeSet<String> = label.as_deref().map(labels::fields_of).unwrap_or_default();
        for cur in rows.into_iter().filter(|r| access::can(db, contract, edef, actor, "read", r)) {
            let ds = decisions(db, contract, &ent, edef, actor, &cur, &no_write);
            if ds.is_empty() {
                continue;
            }
            let mut r = crate::fresh(db, contract, &ent, edef, cur);
            access::strip(&mut r, &hide);
            let summary: Map<String, Value> = cols.iter().filter(|c| !hide.contains(*c) && c.as_str() != field && !in_label.contains(*c)).filter_map(|c| r.get(c).map(|v| (c.clone(), v.clone()))).collect();
            let mut item = json!({
                "entity": ent, "id": r["id"], "version": r["version"],
                "label": label.as_deref().and_then(|t| labels::name(db, edef, t, &r)),
                "state": r.get(field), "waiting_since": r["updated_at"],
                "summary": summary, "decisions": ds,
            });
            if crate::connectors::sending::connector_of(edef).is_some() {
                item["subject"] = json!(crate::connectors::sending::preview::subject(db, contract, actor, edef, &r));
            }
            found.push((r, item));
        }
    }
    // newest waiting first, across entities
    found.sort_by(|a, b| b.1["waiting_since"].as_str().unwrap_or("").cmp(a.1["waiting_since"].as_str().unwrap_or("")));
    let count = found.len();
    if count > limit {
        truncated = true;
        found.truncate(limit);
    }
    // the names of the records returned and of the records they link to
    for (rec, it) in &found {
        let ent = it["entity"].as_str().unwrap_or("");
        let Some(edef) = ents.get(ent) else { continue };
        if let Value::Object(m) = labels::for_items(db, contract, actor, ent, edef, std::slice::from_ref(rec), None) {
            for (e, ids) in m {
                let slot = names.entry(e).or_insert_with(|| json!({}));
                for (id, l) in ids.as_object().into_iter().flatten() {
                    slot[id] = l.clone();
                }
            }
        }
    }
    let items: Vec<Value> = found.into_iter().map(|(_, it)| it).collect();
    Ok(json!({"items": items, "count": count, "truncated": truncated, "can_approve": can_approve, "_labels": names}))
}
