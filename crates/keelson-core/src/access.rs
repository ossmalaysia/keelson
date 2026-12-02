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
use std::collections::{BTreeSet, HashMap};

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

/// The access rules of an entity that give someone holding `mine` the right to
/// `action` (each may still have a `where`). `None` means the entity has no
/// access rules, so it is open to everyone who can sign in.
fn granting<'a>(edef: &'a Value, mine: &BTreeSet<String>, action: &str) -> Option<Vec<&'a Value>> {
    let rules = edef.get("access")?.as_array()?;
    Some(
        rules
            .iter()
            .filter(|rule| {
                let allow = names(rule.get("allow"));
                holds(mine, &names(rule.get("roles"))) && (allow.contains(&action) || allow.contains(&"all"))
            })
            .collect(),
    )
}

/// Would showing this expression, or a value worked out from it, give away one
/// of the `hidden` fields? `hidden` holds field names and, for values read
/// through a link, whole paths (`customer.credit_limit`; see `hidden_paths`).
/// An expression that cannot be read is assumed to.
pub fn expr_reveals(src: &str, hidden: &BTreeSet<String>) -> bool {
    keelson_expr::parse(src)
        .map(|x| keelson_expr::paths(&x).iter().any(|p| (1..=p.len()).any(|k| hidden.contains(&p[..k].join(".")))))
        .unwrap_or(true)
}

/// What `user` means in an expression: the caller's name and effective roles.
/// An API key is `user` too, named after the key, with the key's roles.
pub fn user_binding(contract: &Value, actor: &Actor) -> Value {
    user_value(actor, &effective(contract, &actor.roles))
}

fn user_value(actor: &Actor, mine: &BTreeSet<String>) -> Value {
    json!({"name": actor.name, "roles": mine.iter().collect::<Vec<_>>()})
}

/// May this person perform `action` on this record?
pub fn can(contract: &Value, edef: &Value, actor: &Actor, action: &str, record: &Value) -> bool {
    if actor.all_data {
        return true;
    }
    let mine = effective(contract, &actor.roles);
    let Some(rules) = granting(edef, &mine, action) else { return true };
    let mut bindings = keelson_engine::bindings(edef, record);
    if let Some(o) = bindings.as_object_mut() {
        o.insert("user".into(), user_value(actor, &mine));
    }
    rules.iter().any(|rule| match rule.get("where") {
        None => true,
        // only an explicit `true` grants access; a `where` that is not text denies
        Some(w) => w.as_str().and_then(|w| keelson_expr::parse(w).and_then(|e| keelson_expr::eval(&e, &bindings)).ok()) == Some(Value::Bool(true)),
    })
}

/// Could this person ever perform `action` on this entity (ignoring `where`)?
pub fn may_ever(contract: &Value, edef: &Value, actor: &Actor, action: &str) -> bool {
    if actor.all_data {
        return true;
    }
    granting(edef, &effective(contract, &actor.roles), action).map(|r| !r.is_empty()).unwrap_or(true)
}

fn field_blocked(contract: &Value, fdef: &Value, actor: &Actor, key: &str) -> bool {
    match fdef.get(key) {
        None => false,
        Some(list) => !actor.all_data && !holds(&effective(contract, &actor.roles), &names(Some(list))),
    }
}

/// Fields (and computed fields) this person must never see. A computed field
/// worked out from a hidden value is hidden too, or it would give the value away,
/// and so is one that reads a value through a link they could not read there.
pub fn hidden(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    hidden_at(contract, edef, actor, 0, &mut Memo::new())
}

/// What `hidden_with_paths` found for an entity at a depth, for one person
/// within one top-level question. Lines that look up their header while the
/// header rolls the lines up make the walk revisit the same entity at the same
/// depth along many routes; without this the work grows exponentially with
/// the depth limit (minutes for a contract of a few dozen entities). The answer
/// depends only on the entity, the depth and the person, so keeping it changes
/// no result. Keyed by the entity definition's address: every definition is
/// borrowed for the whole question, so an address names one definition.
type Memo = HashMap<(usize, usize), (BTreeSet<String>, BTreeSet<String>)>;

/// `hidden`, plus every lookup path the entity's rules read (`customer.credit_limit`)
/// whose value this person may not see. For `expr_reveals`: an invariant,
/// guard or explanation that reads one is not shown to them.
pub fn hidden_paths(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    hidden_with_paths(contract, edef, actor, 0, &mut Memo::new()).1
}

/// Would reading `path` from a record of `edef` show this person something they
/// may not see? It does unless they can read every link on the way, every
/// record of each entity it passes through (as with a rollup, a `where` that
/// limits which records they read is not enough), and the field it ends on.
pub fn lookup_hidden(contract: &Value, edef: &Value, actor: &Actor, path: &[String]) -> bool {
    lookup_hidden_at(contract, edef, actor, path, 0, &mut Memo::new())
}

fn lookup_hidden_at(contract: &Value, edef: &Value, actor: &Actor, path: &[String], depth: usize, memo: &mut Memo) -> bool {
    if actor.all_data {
        return false;
    }
    let mut def = edef;
    for (i, seg) in path.iter().enumerate() {
        if i == path.len() - 1 {
            if let Some(f) = def.get("fields").and_then(|f| f.get(seg)) {
                return field_blocked(contract, f, actor, "read");
            }
            if def.get("computed").and_then(|f| f.get(seg)).is_some() {
                // past a sane depth (links that loop), assume the worst
                return depth > 8 || hidden_at(contract, def, actor, depth + 1, memo).contains(seg);
            }
            return true;
        }
        let Some(link) = def.get("fields").and_then(|f| f.get(seg)) else { return true };
        if field_blocked(contract, link, actor, "read") {
            return true;
        }
        let Some(next) = crate::lookups::ref_target(def, seg).and_then(|t| contract.get("entities").and_then(|e| e.get(t))) else { return true };
        if !reads_all(contract, next, actor) {
            return true;
        }
        def = next;
    }
    true
}

/// Some combination of roles (none, one, or two; enough, since reading a field
/// needs at most two grants: the entity's and the field's) that can read
/// `field` of `edef` but not the value `path` reads through a link, described
/// for a message. `None` when everyone who can read the field can read it.
pub fn lookup_leak(contract: &Value, edef: &Value, field: &str, path: &[String]) -> Option<String> {
    leak_for(contract, edef, field, |actor| lookup_hidden(contract, edef, actor, path))
}

/// `lookup_leak` for a value copied from another record: `path` is read from
/// a record of `source` (its own field, or through its links) and stored in
/// `field` of `edef`. Someone who can read that field but not every record of
/// `source`, or not the value on the path, would learn it.
pub fn copy_leak(contract: &Value, edef: &Value, field: &str, source: &Value, path: &[String]) -> Option<String> {
    leak_for(contract, edef, field, |actor| !reads_all(contract, source, actor) || lookup_hidden(contract, source, actor, path))
}

/// Some combination of roles that can read `field` of `edef` and for which
/// `blocked` is true, described for a message.
fn leak_for(contract: &Value, edef: &Value, field: &str, blocked: impl Fn(&Actor) -> bool) -> Option<String> {
    let roles: Vec<String> = role_defs(contract).map(|r| r.keys().cloned().collect()).unwrap_or_default();
    let mut sets: Vec<Vec<String>> = vec![vec![]];
    for (i, a) in roles.iter().enumerate() {
        sets.push(vec![a.clone()]);
        for b in &roles[i + 1..] {
            sets.push(vec![a.clone(), b.clone()]);
        }
    }
    for set in sets {
        let actor = Actor { key: false, name: String::new(), scope: crate::auth::Scope::Use, roles: set.clone(), all_data: false };
        if !may_ever(contract, edef, &actor, "read") || hidden(contract, edef, &actor).contains(field) {
            continue;
        }
        if blocked(&actor) {
            return Some(match set.as_slice() {
                [] => "someone with no role".to_string(),
                [r] => format!("role `{}`", r),
                _ => format!("someone with roles `{}`", set.join("` and `")),
            });
        }
    }
    None
}

/// Can this person read every record of the entity, whatever it holds?
fn reads_all(contract: &Value, edef: &Value, actor: &Actor) -> bool {
    granting(edef, &effective(contract, &actor.roles), "read").map(|r| r.iter().any(|rule| rule.get("where").is_none())).unwrap_or(true)
}

/// A rollup totals child records the server reads in full. It gives values
/// away unless this person may read every child and the field it totals.
fn rollup_reveals(contract: &Value, rollup: &Value, actor: &Actor, depth: usize, memo: &mut Memo) -> bool {
    let child = rollup.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let Some(cdef) = contract.get("entities").and_then(|e| e.get(child)) else { return false };
    // rollups of rollups: past a sane depth, assume the worst
    if depth > 8 || !reads_all(contract, cdef, actor) {
        return true;
    }
    let (hidden, blocked) = hidden_with_paths(contract, cdef, actor, depth + 1, memo);
    // a `where` on a hidden field (or a hidden value read through a link) tells,
    // through the total, what that field holds
    let filter_reveals = rollup
        .get("where")
        .and_then(|w| w.as_str())
        .map(|w| {
            expr_reveals(w, &blocked)
                || keelson_expr::parse(w).map(|e| keelson_expr::paths(&e).iter().any(|p| p.len() > 1 && lookup_hidden_at(contract, cdef, actor, p, depth + 1, memo))).unwrap_or(true)
        })
        .unwrap_or(false);
    // the field it totals or picks, and for `latest`/`earliest` the field that
    // orders the children (which one is picked tells how they compare)
    filter_reveals || ["field", "by"].iter().any(|k| rollup.get(*k).and_then(|f| f.as_str()).filter(|f| !f.is_empty()).is_some_and(|f| hidden.contains(f)))
}

fn hidden_at(contract: &Value, edef: &Value, actor: &Actor, depth: usize, memo: &mut Memo) -> BTreeSet<String> {
    hidden_with_paths(contract, edef, actor, depth, memo).0
}

/// The hidden fields, and those plus the hidden lookup paths.
fn hidden_with_paths(contract: &Value, edef: &Value, actor: &Actor, depth: usize, memo: &mut Memo) -> (BTreeSet<String>, BTreeSet<String>) {
    let key = (edef as *const Value as usize, depth);
    if let Some(found) = memo.get(&key) {
        return found.clone();
    }
    let found = hidden_with_paths_uncached(contract, edef, actor, depth, memo);
    memo.insert(key, found.clone());
    found
}

fn hidden_with_paths_uncached(contract: &Value, edef: &Value, actor: &Actor, depth: usize, memo: &mut Memo) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut out = BTreeSet::new();
    if actor.all_data {
        return (out.clone(), out);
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
            if rollup_reveals(contract, r, actor, depth, memo) {
                out.insert(name.clone());
            }
        }
    }
    // values read through a link that this person could not read where they are
    let mut blocked = out.clone();
    for p in crate::lookups::paths(edef) {
        if lookup_hidden_at(contract, edef, actor, &p, depth, memo) {
            blocked.insert(p.join("."));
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
                Some(src) => expr_reveals(src, &blocked),
                None => false,
            };
            if depends {
                out.insert(name.clone());
                blocked.insert(name.clone());
                grew = true;
            }
        }
        if !grew {
            return (out, blocked);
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
        let blocked = hidden_paths(contract, &edef, actor);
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
        // fields unique together, without any set that names a hidden field
        if e.get("unique").is_some() {
            let keys: Vec<Vec<String>> = crate::unique_keys(&edef).into_iter().filter(|k| !k.iter().any(|f| hide.contains(f))).collect();
            if let Some(o) = e.as_object_mut() {
                if keys.is_empty() {
                    o.remove("unique");
                } else {
                    o.insert("unique".into(), json!(keys));
                }
            }
        }
        // rules that mention a hidden field would reveal it
        let reveals =|src: Option<&Value>| src.and_then(|s| s.as_str()).map(|s| expr_reveals(s, &blocked)).unwrap_or(false);
        if let Some(c) = e.get_mut("computed").and_then(|f| f.as_object_mut()) {
            c.retain(|_, d| !reveals(d.get("expr")));
        }
        if let Some(i) = e.get_mut("invariants").and_then(|f| f.as_array_mut()) {
            i.retain(|d| !reveals(d.get("expr")));
        }
        // a transition stays (it is still a move the person can make), but not
        // the wording of a guard or an access condition that names a hidden field
        for t in e.pointer_mut("/lifecycle/transitions").and_then(|t| t.as_array_mut()).into_iter().flatten() {
            if reveals(t.get("guard")) {
                if let Some(o) = t.as_object_mut() {
                    o.remove("guard");
                }
            }
        }
        for rule in e.get_mut("access").and_then(|a| a.as_array_mut()).into_iter().flatten() {
            if reveals(rule.get("where")) {
                rule["where"] = json!("(a condition on a field you cannot see)");
            }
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
                        // who may see a record cannot depend on another record they may not see
                        for p in keelson_expr::paths(&ast).iter().filter(|p| p.len() > 1 && p[0] != "user") {
                            errs.push(format!("{}.where: `{}` reads through a link; an access rule can use only the record's own fields and `user`", at, p.join(".")));
                        }
                        for f in keelson_expr::references(&ast).0.iter().filter(|f| computed_reads_link(edef, f, 0)) {
                            errs.push(format!("{}.where: `{}` is worked out through a link; an access rule can use only the record's own fields and `user`", at, f));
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

/// Does computed field `name` read a value through a link, directly or
/// through other computed fields it uses?
fn computed_reads_link(edef: &Value, name: &str, depth: usize) -> bool {
    let Some(src) = edef.pointer(&format!("/computed/{}/expr", name)).and_then(|e| e.as_str()) else { return false };
    let Ok(ast) = keelson_expr::parse(src) else { return true };
    if depth > 16 || keelson_expr::paths(&ast).iter().any(|p| p.len() > 1 && p[0] != "user") {
        return true;
    }
    keelson_expr::references(&ast).0.iter().any(|f| f != name && computed_reads_link(edef, f, depth + 1))
}

/// Who can do what, role by role, for a person to read before approving a
/// change ("can any sales user see cost?").
pub fn summary(contract: &Value) -> Value {
    let empty = Map::new();
    let defs = role_defs(contract).unwrap_or(&empty);
    let mut roles = Map::new();
    for (role, def) in defs {
        let actor = Actor { key: false, name: String::new(), scope: crate::auth::Scope::Use, roles: vec![role.clone()], all_data: false };
        let mine = effective(contract, &actor.roles);
        let mut ents = Map::new();
        for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
            let mut actions = Map::new();
            for action in ACTIONS {
                let grant = match granting(edef, &mine, action) {
                    None => json!("yes (no access rules on this entity)"),
                    Some(matching) => {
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
    json!({"roles": roles, "restricted_moves": crate::approvals::restricted_moves(contract),
        "note": "Admins can see and do everything. An entity with no access rules is open to everyone who can sign in. A lifecycle move not listed under restricted_moves is open to anyone who may update the record."})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Scope;

    fn contract() -> Value {
        json!({
            "roles": {"sales": {"title": "Sales"}, "manager": {"title": "Manager", "inherits": ["sales"]}},
            "entities": {
                "Company": {"fields": {"name": {"type": "text"}},
                    "computed": {
                        "deal_cost": {"type": "money", "rollup": {"entity": "Deal", "via": "company", "op": "sum", "field": "cost"}},
                        "deal_amount": {"type": "money", "rollup": {"entity": "Deal", "via": "company", "op": "sum", "field": "amount"}},
                        "note_count": {"type": "number", "rollup": {"entity": "Note", "via": "company", "op": "count"}}
                    }},
                "Note": {"fields": {"company": {"type": "ref", "entity": "Company"}}},
                "Deal": {
                    "fields": {
                        "company": {"type": "ref", "entity": "Company"},
                        "owner": {"type": "user"},
                        "amount": {"type": "money"},
                        "cost": {"type": "money", "read": ["manager"], "write": ["manager"]},
                        "stage": {"type": "enum", "values": ["Open", "Won"]}
                    },
                    "computed": {
                        "margin": {"type": "money", "expr": "amount - cost"},
                        "margin_pct": {"type": "number", "expr": "margin / amount"},
                        "double": {"type": "money", "expr": "amount * 2"}
                    },
                    "invariants": [{"id": "cost_ok", "expr": "cost >= 0"}, {"id": "amount_ok", "expr": "amount >= 0"}],
                    "lifecycle": {"field": "stage", "initial": "Open", "transitions": [
                        {"name": "win", "from": ["Open"], "to": "Won", "guard": "cost > 0"},
                        {"name": "reopen", "from": ["Won"], "to": "Open", "guard": "amount > 0"}
                    ]},
                    "access": [
                        {"roles": ["sales"], "allow": ["read", "create", "update"], "where": "owner == user.name"},
                        {"roles": ["manager"], "allow": ["all"]},
                        {"roles": ["sales"], "allow": ["read"], "where": "cost > 1000000"}
                    ]
                }
            }
        })
    }

    fn who(name: &str, roles: &[&str]) -> Actor {
        Actor { key: false, name: name.into(), scope: Scope::Use, roles: roles.iter().map(|r| r.to_string()).collect(), all_data: false }
    }

    fn deal(c: &Value) -> &Value {
        &c["entities"]["Deal"]
    }

    #[test]
    fn roles_include_what_they_inherit_and_ignore_unknown_ones() {
        let c = contract();
        assert_eq!(effective(&c, &["manager".into()]).into_iter().collect::<Vec<_>>(), ["manager", "sales"]);
        assert!(effective(&c, &["nonsense".into()]).is_empty());
    }

    #[test]
    fn a_where_rule_grants_only_when_it_is_true_for_the_record() {
        let c = contract();
        let (sam, mei, fin) = (who("sam", &["sales"]), who("mei", &["manager"]), who("fin", &[]));
        let own = json!({"owner": "sam", "amount": 5});
        let other = json!({"owner": "siti", "amount": 5});
        assert!(can(&c, deal(&c), &sam, "read", &own));
        assert!(!can(&c, deal(&c), &sam, "read", &other));
        assert!(!can(&c, deal(&c), &sam, "delete", &own), "sales has no delete rule");
        assert!(can(&c, deal(&c), &mei, "delete", &other), "`all` covers every action");
        assert!(!can(&c, deal(&c), &fin, "read", &own), "no role, no access");
        assert!(can(&c, &c["entities"]["Note"], &fin, "delete", &json!({})), "no access rules: open");
        let admin = Actor { all_data: true, ..who("root", &[]) };
        assert!(can(&c, deal(&c), &admin, "delete", &other));
    }

    #[test]
    fn a_where_that_cannot_be_evaluated_denies() {
        let mut c = contract();
        c["entities"]["Deal"]["access"] = json!([{"roles": ["sales"], "allow": ["read"], "where": "owner =="}]);
        assert!(!can(&c, deal(&c), &who("sam", &["sales"]), "read", &json!({"owner": "sam"})));
        c["entities"]["Deal"]["access"] = json!([{"roles": ["sales"], "allow": ["read"], "where": true}]);
        assert!(!can(&c, deal(&c), &who("sam", &["sales"]), "read", &json!({"owner": "sam"})), "a where that is not an expression denies");
        c["entities"]["Deal"]["access"] = json!([{"roles": ["sales"], "allow": ["read"], "where": "owner"}]);
        assert!(!can(&c, deal(&c), &who("sam", &["sales"]), "read", &json!({"owner": "sam"})), "only an explicit true grants");
    }

    #[test]
    fn may_ever_ignores_where() {
        let c = contract();
        let sam = who("sam", &["sales"]);
        assert!(may_ever(&c, deal(&c), &sam, "update"));
        assert!(!may_ever(&c, deal(&c), &sam, "delete"));
        assert!(!may_ever(&c, deal(&c), &who("fin", &[]), "read"));
        assert!(may_ever(&c, &c["entities"]["Note"], &who("fin", &[]), "delete"));
    }

    #[test]
    fn hidden_covers_fields_and_everything_worked_out_from_them() {
        let c = contract();
        let sam = who("sam", &["sales"]);
        let h = hidden(&c, deal(&c), &sam);
        assert_eq!(h.iter().map(String::as_str).collect::<Vec<_>>(), ["cost", "margin", "margin_pct"], "margin_pct depends on cost through margin");
        assert!(hidden(&c, deal(&c), &who("mei", &["manager"])).is_empty());
        assert!(unwritable(&c, deal(&c), &sam).contains("cost"));
    }

    #[test]
    fn a_rollup_is_hidden_unless_every_child_and_the_totalled_field_are_readable() {
        let c = contract();
        let company = &c["entities"]["Company"];
        let h = hidden(&c, company, &who("sam", &["sales"]));
        assert!(h.contains("deal_cost"), "totals a hidden field");
        assert!(h.contains("deal_amount"), "sales may read only some deals");
        assert!(!h.contains("note_count"), "Note is open to everyone");
        assert!(hidden(&c, company, &who("mei", &["manager"])).is_empty());
    }

    #[test]
    fn an_expression_reveals_a_hidden_field_it_names_or_one_it_cannot_be_read_for() {
        let h: BTreeSet<String> = ["cost".to_string()].into();
        assert!(expr_reveals("cost > 0", &h));
        assert!(!expr_reveals("amount > 0", &h));
        assert!(expr_reveals("amount >", &h), "unreadable: assume it does");
    }

    #[test]
    fn the_contract_a_person_sees_names_no_hidden_field_anywhere() {
        let c = contract();
        let seen = contract_for(&c, &who("sam", &["sales"]));
        let d = &seen["entities"]["Deal"];
        assert!(d["fields"].get("cost").is_none() && d["computed"].get("margin").is_none());
        assert!(d["computed"].get("double").is_some());
        assert_eq!(d["invariants"].as_array().unwrap().len(), 1);
        let ts = d["lifecycle"]["transitions"].as_array().unwrap();
        assert!(ts[0].get("guard").is_none() && ts[0]["name"] == "win", "the move stays, its guard text goes");
        assert_eq!(ts[1]["guard"], "amount > 0");
        assert!(!d["access"].to_string().contains("cost"), "{}", d["access"]);
        assert_eq!(d["access"][0]["where"], "owner == user.name");
        assert_eq!(d["can"], json!({"create": true, "update": true, "delete": false}));
        assert!(!seen.to_string().contains("deal_cost") && seen["entities"]["Company"]["computed"].get("note_count").is_some());
        assert!(contract_for(&c, &who("fin", &[]))["entities"].get("Deal").is_none(), "an entity you can never read is left out");
    }

    #[test]
    fn the_summary_answers_who_can_do_what() {
        let s = summary(&contract());
        let sales = &s["roles"]["sales"]["entities"]["Deal"];
        assert_eq!(sales["read"], "only where owner == user.name  OR  cost > 1000000");
        assert_eq!(sales["delete"], "no");
        assert_eq!(s["roles"]["manager"]["entities"]["Deal"]["delete"], "yes");
        assert_eq!(s["roles"]["sales"]["entities"]["Note"]["read"], "yes (no access rules on this entity)");
        assert_eq!(sales["hidden_fields"], json!(["cost", "margin", "margin_pct"]));
    }

    /// Three levels (quote, line, split), each looking up computed values of
    /// the levels above while those roll it up: the shape of a quotation whose
    /// lines read the header's tax rate while the header totals the lines.
    /// The access walk reaches the same entity at the same depth along many
    /// routes; before it kept what it found, checking this took minutes.
    const HEADER_AND_LINES: &str = r#"
keelson: 1
app: { name: walk, title: Walk, version: "1.0.0" }
roles:
  clerk: { title: Clerk }
  manager: { title: Manager }
  admin: { title: Admin, inherits: [manager] }
  system: { title: System }
entities:
  Company:
    fields:
      name: { type: text, required: true }
      country: { type: enum, values: [MY, SG], default: MY }
      rate: { type: number, default: 0 }
      secret_rate: { type: number, read: [admin] }
  Quote:
    fields:
      number: { type: text, numbering: { pattern: "{company.name}-Q{seq:4}", on: create } }
      company: { type: ref, entity: Company, required: true }
      currency: { type: enum, values: [MYR, SGD], default: MYR }
      status: { type: enum, values: [DRAFT, ISSUED], default: DRAFT }
      company_name: { type: text }
      discount: { type: money, read: [manager] }
    computed:
      company_rate: { type: number, expr: "if(company.country == 'MY' && currency == 'MYR', company.rate, 0)" }
      local: { type: bool, expr: "company.country == 'MY' && currency == 'MYR'" }
      hidden_rate: { type: number, expr: "company.secret_rate" }
      line_amount: { type: money, rollup: { entity: Line, via: quote, op: sum, field: amount } }
      line_tax: { type: money, rollup: { entity: Line, via: quote, op: sum, field: tax } }
      line_cost: { type: money, rollup: { entity: Line, via: quote, op: sum, field: cost } }
      costed: { type: money, rollup: { entity: Line, via: quote, op: sum, field: amount, where: "cost != null" } }
      split_total: { type: money, rollup: { entity: Line, via: quote, op: sum, field: split_amount } }
      total: { type: money, expr: "line_amount + line_tax - coalesce(discount, 0)" }
      margin: { type: number, expr: "if(costed > 0, (costed - line_cost) / costed * 100, null)" }
    lifecycle:
      field: status
      initial: DRAFT
      transitions:
        - { name: issue, from: [DRAFT], to: ISSUED, guard: "line_amount > 0", set: { company_name: company.name } }
    access:
      - { roles: [clerk, manager, system], allow: [read, create, update] }
      - { roles: [admin], allow: [all] }
  Line:
    fields:
      quote: { type: ref, entity: Quote, required: true, part_of: true }
      qty: { type: number, required: true }
      price: { type: money, required: true }
      unit_cost: { type: money, read: [manager] }
      own_rate: { type: number }
    computed:
      amount: { type: money, expr: "qty * price" }
      rate: { type: number, expr: "if(quote.local, coalesce(own_rate, quote.company_rate), 0)" }
      tax: { type: money, expr: "amount * rate / 100 + coalesce(quote.hidden_rate, 0) * 0" }
      cost: { type: money, expr: "qty * unit_cost" }
      share_of_header: { type: number, expr: "if(quote.total > 0, amount / quote.total, 0)" }
      header_margin: { type: number, expr: "quote.margin" }
      split_amount: { type: money, rollup: { entity: Split, via: line, op: sum, field: amount } }
      split_cost: { type: money, rollup: { entity: Split, via: line, op: sum, field: cost } }
    invariants:
      - { id: draft_only, expr: "quote.status == 'DRAFT'" }
    access:
      - { roles: [clerk, manager, system], allow: [read, create, update, delete] }
      - { roles: [admin], allow: [all] }
  Split:
    fields:
      line: { type: ref, entity: Line, required: true, part_of: true }
      share: { type: number, required: true }
    computed:
      amount: { type: money, expr: "share * line.amount" }
      tax: { type: money, expr: "amount * line.rate / 100" }
      cost: { type: money, expr: "share * line.cost" }
      header_rate: { type: number, expr: "line.quote.company_rate" }
      header_total: { type: money, expr: "line.quote.total" }
      header_margin: { type: number, expr: "line.quote.margin" }
      line_share: { type: number, expr: "line.share_of_header" }
    invariants:
      - { id: draft_only, expr: "line.quote.status == 'DRAFT'" }
"#;

    #[test]
    fn header_and_lines_that_read_each_other_check_quickly() {
        let started = std::time::Instant::now();
        let c = crate::changes::parse_and_check(HEADER_AND_LINES).unwrap();
        for roles in [vec![], vec!["clerk"], vec!["manager"], vec!["admin"], vec!["system"], vec!["clerk", "manager"]] {
            let _ = contract_for(&c, &who("x", &roles));
        }
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(1), "checking a contract whose lines and header read each other took {:?}", took);
    }

    #[test]
    fn header_and_lines_hide_what_each_role_may_not_see() {
        let c = crate::changes::parse_and_check(HEADER_AND_LINES).unwrap();
        let e = &c["entities"];
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<String>>();
        let (clerk, manager) = (who("c", &["clerk"]), who("m", &["manager"]));
        // the admin-only company rate reaches the line tax through a lookup, then
        // the header totals, then what the lines and splits read of those totals
        assert_eq!(hidden(&c, &e["Quote"], &clerk), set(&["costed", "discount", "hidden_rate", "line_cost", "line_tax", "margin", "total"]));
        assert_eq!(hidden(&c, &e["Line"], &clerk), set(&["cost", "header_margin", "share_of_header", "split_cost", "tax", "unit_cost"]));
        assert_eq!(hidden(&c, &e["Split"], &clerk), set(&["cost", "header_margin", "header_total", "line_share"]));
        assert_eq!(hidden(&c, &e["Quote"], &manager), set(&["hidden_rate", "line_tax", "total"]));
        assert_eq!(hidden(&c, &e["Line"], &manager), set(&["share_of_header", "tax"]));
        assert_eq!(hidden(&c, &e["Split"], &manager), set(&["header_total", "line_share"]));
        for ent in ["Quote", "Line", "Split"] {
            assert!(hidden(&c, &e[ent], &who("a", &["admin"])).is_empty());
        }
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(lookup_hidden(&c, &e["Split"], &clerk, &path(&["line", "quote", "total"])));
        assert!(!lookup_hidden(&c, &e["Split"], &clerk, &path(&["line", "quote", "company_rate"])));
    }
}
