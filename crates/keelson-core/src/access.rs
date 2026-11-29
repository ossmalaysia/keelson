//! Contract-defined roles and access rules (spec §8.3, simplified).
//!
//! ```yaml
//! roles:
//!   sales:   { title: Sales }
//!   manager: { title: Sales manager, inherits: [sales] }
//! entities:
//!   Deal:
//!     fields:
//!       owner: { type: user, default: current_user }
//!       cost:  { type: money, read: [manager], write: [manager] }
//!     access:
//!       - { roles: [sales],   allow: [read, create, update], where: "owner == user.name" }
//!       - { roles: [manager], allow: [all] }
//! ```
//!
//! - An entity with an `access` list is closed by default: a person may do
//!   something only if one of their roles has a rule that allows the action and
//!   whose `where` is true for the record. An entity without `access` is open to
//!   everyone who can sign in.
//! - Admins (and trusted local tools) see and do everything.
//! - Every check fails closed: a rule that cannot be evaluated denies.
use crate::auth::Actor;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

pub const ACTIONS: [&str; 4] = ["read", "create", "update", "delete"];

fn role_defs(contract: &Value) -> Option<&Map<String, Value>> {
    contract.get("roles").and_then(|r| r.as_object())
}

/// The roles a person effectively has: their own plus everything those inherit.
pub fn effective(contract: &Value, roles: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(defs) = role_defs(contract) else { return out };
    let mut todo: Vec<String> = roles.iter().filter(|r| defs.contains_key(*r)).cloned().collect();
    while let Some(r) = todo.pop() {
        if !out.insert(r.clone()) {
            continue;
        }
        for i in defs.get(&r).and_then(|d| d.get("inherits")).and_then(|i| i.as_array()).into_iter().flatten() {
            if let Some(i) = i.as_str().filter(|i| defs.contains_key(*i)) {
                todo.push(i.to_string());
            }
        }
    }
    out
}

fn names(v: Option<&Value>) -> Vec<&str> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

fn holds(mine: &BTreeSet<String>, wanted: &[&str]) -> bool {
    wanted.iter().any(|w| mine.contains(*w))
}

/// May this person perform `action` on this record?
pub fn can(contract: &Value, edef: &Value, actor: &Actor, action: &str, record: &Value) -> bool {
    if actor.all_data {
        return true;
    }
    let Some(rules) = edef.get("access").and_then(|a| a.as_array()) else { return true };
    let mine = effective(contract, &actor.roles);
    let mut bindings = keelson_engine::bindings(edef, record);
    if let Some(o) = bindings.as_object_mut() {
        o.insert("user".into(), json!({"name": actor.name, "roles": mine.iter().collect::<Vec<_>>()}));
    }
    rules.iter().any(|rule| {
        let allow = names(rule.get("allow"));
        if !holds(&mine, &names(rule.get("roles"))) || !(allow.contains(&action) || allow.contains(&"all")) {
            return false;
        }
        match rule.get("where").and_then(|w| w.as_str()) {
            None => true,
            // only an explicit `true` grants access
            Some(w) => keelson_expr::parse(w).and_then(|e| keelson_expr::eval(&e, &bindings)).map(|v| v == Value::Bool(true)).unwrap_or(false),
        }
    })
}

/// Could this person ever perform `action` on this entity (ignoring `where`)?
pub fn may_ever(contract: &Value, edef: &Value, actor: &Actor, action: &str) -> bool {
    if actor.all_data {
        return true;
    }
    let Some(rules) = edef.get("access").and_then(|a| a.as_array()) else { return true };
    let mine = effective(contract, &actor.roles);
    rules.iter().any(|rule| {
        let allow = names(rule.get("allow"));
        holds(&mine, &names(rule.get("roles"))) && (allow.contains(&action) || allow.contains(&"all"))
    })
}

fn field_blocked(contract: &Value, fdef: &Value, actor: &Actor, key: &str) -> bool {
    match fdef.get(key) {
        None => false,
        Some(list) => !actor.all_data && !holds(&effective(contract, &actor.roles), &names(Some(list))),
    }
}

/// Fields (and computed fields) this person must never see. A computed field
/// worked out from a hidden value is hidden too, or it would give the value away.
pub fn hidden(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    hidden_at(contract, edef, actor, 0)
}

/// Can this person read every record of the entity, whatever it holds?
fn reads_all(contract: &Value, edef: &Value, actor: &Actor) -> bool {
    let Some(rules) = edef.get("access").and_then(|a| a.as_array()) else { return true };
    let mine = effective(contract, &actor.roles);
    rules.iter().any(|rule| {
        let allow = names(rule.get("allow"));
        holds(&mine, &names(rule.get("roles"))) && (allow.contains(&"read") || allow.contains(&"all")) && rule.get("where").is_none()
    })
}

/// A rollup totals child records the server reads in full. It gives values
/// away unless this person may read every child and the field it totals.
fn rollup_reveals(contract: &Value, rollup: &Value, actor: &Actor, depth: usize) -> bool {
    let child = rollup.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let Some(cdef) = contract.get("entities").and_then(|e| e.get(child)) else { return false };
    // rollups of rollups: past a sane depth, assume the worst
    if depth > 8 || !reads_all(contract, cdef, actor) {
        return true;
    }
    match rollup.get("field").and_then(|f| f.as_str()).filter(|f| !f.is_empty()) {
        Some(f) => hidden_at(contract, cdef, actor, depth + 1).contains(f),
        None => false,
    }
}

fn hidden_at(contract: &Value, edef: &Value, actor: &Actor, depth: usize) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if actor.all_data {
        return out;
    }
    for part in ["fields", "computed"] {
        for (name, fdef) in edef.get(part).and_then(|f| f.as_object()).into_iter().flatten() {
            if field_blocked(contract, fdef, actor, "read") {
                out.insert(name.clone());
            }
        }
    }
    for (name, cdef) in edef.get("computed").and_then(|f| f.as_object()).into_iter().flatten() {
        if let Some(r) = cdef.get("rollup") {
            if rollup_reveals(contract, r, actor, depth) {
                out.insert(name.clone());
            }
        }
    }
    loop {
        let mut grew = false;
        for (name, cdef) in edef.get("computed").and_then(|f| f.as_object()).into_iter().flatten() {
            if out.contains(name) {
                continue;
            }
            let depends = match cdef.get("expr").and_then(|e| e.as_str()) {
                // an expression that cannot be read is treated as revealing
                Some(src) => keelson_expr::parse(src).map(|x| keelson_expr::references(&x).0.iter().any(|f| out.contains(f))).unwrap_or(true),
                None => false,
            };
            if depends {
                out.insert(name.clone());
                grew = true;
            }
        }
        if !grew {
            return out;
        }
    }
}

/// Fields this person may not set: the hidden ones, plus those with a `write`
/// list they are not on.
pub fn unwritable(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    let mut out = hidden(contract, edef, actor);
    for (name, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if field_blocked(contract, fdef, actor, "write") {
            out.insert(name.clone());
        }
    }
    out
}

pub fn strip(rec: &mut Value, hidden: &BTreeSet<String>) {
    if let Some(o) = rec.as_object_mut() {
        o.retain(|k, _| !hidden.contains(k));
    }
}

/// The contract as this person may know it: hidden fields removed, fields they
/// cannot set marked read-only, entities they can never read removed.
pub fn contract_for(contract: &Value, actor: &Actor) -> Value {
    if actor.all_data {
        return contract.clone();
    }
    let mut c = contract.clone();
    let Some(ents) = c.get_mut("entities").and_then(|e| e.as_object_mut()) else { return c };
    let names: Vec<String> = ents.keys().cloned().collect();
    for name in names {
        let edef = ents[&name].clone();
        if !may_ever(contract, &edef, actor, "read") {
            ents.remove(&name);
            continue;
        }
        let (hide, no_write) = (hidden(contract, &edef, actor), unwritable(contract, &edef, actor));
        let e = ents.get_mut(&name).unwrap();
        for part in ["fields", "computed"] {
            if let Some(f) = e.get_mut(part).and_then(|f| f.as_object_mut()) {
                f.retain(|k, _| !hide.contains(k));
                for (k, d) in f.iter_mut() {
                    if no_write.contains(k) {
                        d["readonly"] = json!(true);
                    }
                }
            }
        }
        // rules that mention a hidden field would reveal it
        let mentions_hidden = |src: Option<&str>| src.and_then(|s| keelson_expr::parse(s).ok()).map(|x| keelson_expr::references(&x).0.iter().any(|f| hide.contains(f))).unwrap_or(false);
        if let Some(c) = e.get_mut("computed").and_then(|f| f.as_object_mut()) {
            c.retain(|_, d| !mentions_hidden(d.get("expr").and_then(|x| x.as_str())));
        }
        if let Some(i) = e.get_mut("invariants").and_then(|f| f.as_array_mut()) {
            i.retain(|d| !mentions_hidden(d.get("expr").and_then(|x| x.as_str())));
        }
        e["can"] = json!({
            "create": may_ever(contract, &edef, actor, "create"),
            "update": may_ever(contract, &edef, actor, "update"),
            "delete": may_ever(contract, &edef, actor, "delete"),
        });
    }
    c
}

/// Contract checks for roles, access rules and field visibility.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    let empty = Map::new();
    let defs = role_defs(contract).unwrap_or(&empty);
    for (name, def) in defs {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') || name.is_empty() {
            errs.push(format!("roles.{}: a role name must be letters, digits, '-' or '_'", name));
        }
        for i in names(def.get("inherits")) {
            if !defs.contains_key(i) {
                errs.push(format!("roles.{}: inherits `{}`, which is not a role", name, i));
            }
        }
    }
    let known = |list: Option<&Value>, at: &str, errs: &mut Vec<String>| {
        match list {
            Some(Value::Array(a)) => {
                for r in a {
                    match r.as_str() {
                        Some(r) if defs.contains_key(r) => {}
                        _ => errs.push(format!("{}: `{}` is not a role defined under `roles`", at, r.as_str().unwrap_or("?"))),
                    }
                }
            }
            Some(_) => errs.push(format!("{}: must be a list of roles", at)),
            None => {}
        }
    };
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for part in ["fields", "computed"] {
            for (fname, fdef) in edef.get(part).and_then(|f| f.as_object()).into_iter().flatten() {
                known(fdef.get("read"), &format!("{}.{}.read", ename, fname), &mut errs);
                known(fdef.get("write"), &format!("{}.{}.write", ename, fname), &mut errs);
                if fdef.get("default").and_then(|d| d.as_str()) == Some("current_user") && fdef.get("type").and_then(|t| t.as_str()) != Some("user") && part == "fields" {
                    errs.push(format!("{}.{}: `default: current_user` needs `type: user`", ename, fname));
                }
            }
        }
        let Some(access) = edef.get("access") else { continue };
        let Some(rules) = access.as_array() else {
            errs.push(format!("{}.access: must be a list of rules", ename));
            continue;
        };
        if edef.get("fields").and_then(|f| f.get("user")).is_some() {
            errs.push(format!("{}: a field cannot be called `user` when the entity has access rules (`user` means the person signed in)", ename));
        }
        for (i, rule) in rules.iter().enumerate() {
            let at = format!("{}.access[{}]", ename, i);
            if names(rule.get("roles")).is_empty() {
                errs.push(format!("{}: needs `roles`", at));
            }
            known(rule.get("roles"), &format!("{}.roles", at), &mut errs);
            let allow = names(rule.get("allow"));
            if allow.is_empty() {
                errs.push(format!("{}: needs `allow` (read, create, update, delete, or all)", at));
            }
            for a in allow {
                if a != "all" && !ACTIONS.contains(&a) {
                    errs.push(format!("{}: `{}` is not an action (use read, create, update, delete, or all)", at, a));
                }
            }
            if let Some(w) = rule.get("where") {
                match w.as_str().map(keelson_expr::parse) {
                    Some(Ok(ast)) => {
                        let (fields, calls) = keelson_expr::references(&ast);
                        for f in fields {
                            let ok = f == "user" || f == "null" || f == "true" || f == "false" || edef.get("fields").and_then(|x| x.get(&f)).is_some() || edef.get("computed").and_then(|x| x.get(&f)).is_some();
                            if !ok {
                                errs.push(format!("{}.where: `{}` is not a field of {}", at, f, ename));
                            }
                        }
                        for c in calls.iter().filter(|c| !keelson_expr::FUNCTIONS.contains(&c.as_str())) {
                            errs.push(format!("{}.where: unknown function `{}`", at, c));
                        }
                    }
                    Some(Err(e)) => errs.push(format!("{}.where: does not parse: {}", at, e.0)),
                    None => errs.push(format!("{}.where: must be an expression in quotes", at)),
                }
            }
        }
    }
    errs
}

/// Who can do what, role by role, for a person to read before approving a
/// change ("can any sales user see cost?").
pub fn summary(contract: &Value) -> Value {
    let empty = Map::new();
    let defs = role_defs(contract).unwrap_or(&empty);
    let mut roles = Map::new();
    for (role, def) in defs {
        let actor = Actor { name: String::new(), scope: crate::auth::Scope::Use, roles: vec![role.clone()], all_data: false };
        let mine = effective(contract, &actor.roles);
        let mut ents = Map::new();
        for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
            let mut actions = Map::new();
            for action in ACTIONS {
                let grant = match edef.get("access").and_then(|a| a.as_array()) {
                    None => json!("yes (no access rules on this entity)"),
                    Some(rules) => {
                        let matching: Vec<&Value> = rules.iter().filter(|r| {
                            let allow = names(r.get("allow"));
                            holds(&mine, &names(r.get("roles"))) && (allow.contains(&action) || allow.contains(&"all"))
                        }).collect();
                        if matching.is_empty() {
                            json!("no")
                        } else if matching.iter().any(|r| r.get("where").is_none()) {
                            json!("yes")
                        } else {
                            json!(format!("only where {}", matching.iter().filter_map(|r| r.get("where").and_then(|w| w.as_str())).collect::<Vec<_>>().join("  OR  ")))
                        }
                    }
                };
                actions.insert(action.to_string(), grant);
            }
            let mut e = Value::Object(actions);
            e["hidden_fields"] = json!(hidden(contract, edef, &actor));
            e["read_only_fields"] = json!(unwritable(contract, edef, &actor).difference(&hidden(contract, edef, &actor)).collect::<Vec<_>>());
            ents.insert(ename.clone(), e);
        }
        roles.insert(role.clone(), json!({"title": def.get("title"), "includes": mine, "entities": ents}));
    }
    json!({"roles": roles, "note": "Admins can see and do everything. An entity with no access rules is open to everyone who can sign in."})
}
