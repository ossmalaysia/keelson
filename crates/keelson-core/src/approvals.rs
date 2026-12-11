//! Approvals: who may make a lifecycle move, and what a move fills in.
//!
//! ```yaml
//! roles:
//!   staff:    { title: Staff }
//!   manager:  { title: Manager, inherits: [staff] }
//!   director: { title: Director, inherits: [manager] }
//! entities:
//!   PurchaseRequest:
//!     lifecycle:
//!       transitions:
//!         - name: approve
//!           from: [Submitted]
//!           to: Approved
//!           roles: [manager]
//!           guard: "requested_by != user.name && (amount <= 10000 || 'director' in user.roles)"
//!           message: "You cannot approve your own request, and above RM10,000 a director must approve"
//!           set: { approved_by: current_user, approved_on: today }
//! ```
//!
//! - `roles` limits who may make the move (inherited roles count). Admins may
//!   make any move, as they may do anything access rules allow. A move
//!   without `roles` is open to anyone who may update the record.
//! - A guard sees `user.name` and `user.roles`, exactly as an access `where`
//!   does. Guards are business rules: they apply to admins too.
//! - `set` fills fields when the move happens, whatever the client sent for
//!   them, and whether or not the caller may write those fields. Besides the
//!   keywords in `SET_VALUES`, it can copy a value through a link
//!   (`unit_price: product.price`): the value at the moment of the move is
//!   stored, so a later change to the product does not alter it. It can also
//!   copy one of the record's own fields or computed values (`issued_total:
//!   total`), as they are just before the move, in the same save.
use crate::access;
use crate::auth::Actor;
use crate::lookups::{self, Loader};
use crate::{label, users, ApiErr};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// What a move's `set` may put in a field, and the field type each needs.
/// A new value is one more entry here and one more arm in `set_value`.
pub const SET_VALUES: [(&str, &str); 5] = [
    ("current_user", "user"), ("current_owner", "user"), ("current_client", "text"), ("today", "date"), ("now", "datetime"),
];

/// The value `keyword` stands for when `actor` makes a move at `now` (an
/// ISO 8601 UTC timestamp, as `crate::now()` gives). `today` and `now` follow
/// the request's clock (and so the workspace time zone) when one is set, the
/// same values `today()` and `now()` give in rules.
pub fn set_value(keyword: &str, actor: &Actor, now: &str) -> Option<Value> {
    let from_clock = |f: &str| {
        let clock = keelson_engine::clock()?;
        let mut b = json!({});
        clock.bind(&mut b);
        keelson_expr::parse(f).and_then(|e| keelson_expr::eval(&e, &b)).ok()
    };
    match keyword {
        "current_user" => Some(json!(actor.name)),
        "current_owner" => actor.owner.as_deref().map(Value::from),
        "current_client" => Some(json!(actor.client)),
        "today" | "now" => clock_value(keyword, now),
        _ => None,
    }
}

/// `today` or `now` at `now` (an ISO 8601 UTC timestamp), in the workspace
/// time zone when the request's clock is set: what `set` and a field's
/// `default` put in a date or date-time field.
pub fn clock_value(keyword: &str, now: &str) -> Option<Value> {
    let from_clock = |f: &str| {
        let clock = keelson_engine::clock()?;
        let mut b = json!({});
        clock.bind(&mut b);
        keelson_expr::parse(f).and_then(|e| keelson_expr::eval(&e, &b)).ok()
    };
    match keyword {
        "today" => from_clock("today()").or_else(|| Some(json!(now.get(..10).unwrap_or(now)))),
        "now" => from_clock("now()").or_else(|| keelson_expr::normalize_datetime(now).map(Value::from)),
        _ => None,
    }
}

fn names(v: Option<&Value>) -> Vec<&str> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

fn transitions(edef: &Value) -> &[Value] {
    edef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

/// What the move is called in a message: its name, or "move <field> to <state>".
fn move_name(edef: &Value, t: &Value) -> String {
    match t.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()) {
        Some(n) => n.to_string(),
        None => format!(
            "move {} to {}",
            edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).unwrap_or("the stage"),
            t.get("to").and_then(|x| x.as_str()).unwrap_or("?")
        ),
    }
}

fn role_title(contract: &Value, role: &str) -> String {
    contract.pointer(&format!("/roles/{}/title", role)).and_then(|t| t.as_str()).filter(|t| !t.is_empty()).unwrap_or(role).to_string()
}

/// May this caller make move `t`, as far as its `roles` go?
pub fn may_move(contract: &Value, actor: &Actor, t: &Value) -> bool {
    if t.get("roles").is_none() || actor.all_data {
        return true;
    }
    let mine = access::effective(contract, &actor.roles);
    names(t.get("roles")).iter().any(|r| mine.contains(*r))
}

pub(crate) fn may_move_for(contract: &Value, edef: &Value, actor: &Actor, t: &Value) -> bool {
    let roles = names(t.get("roles"));
    let Some(connector) = crate::connectors::sending::connector_of(edef).filter(|_| roles.contains(&"connector")) else {
        return may_move(contract, actor, t);
    };
    if crate::connectors::is_connector(actor) {
        return actor.name == format!("connector:{}", connector);
    }
    let mine = access::effective(contract, &actor.roles);
    (actor.all_data && roles != ["connector"]) || roles.iter().any(|r| *r != "connector" && mine.contains(*r))
}

/// "Only Sales manager or Director may approve".
pub fn refusal(contract: &Value, edef: &Value, t: &Value) -> String {
    let who: Vec<String> = names(t.get("roles")).iter().map(|r| role_title(contract, r)).collect();
    format!("Only {} may {}", if who.is_empty() { "an admin".to_string() } else { who.join(" or ") }, move_name(edef, t))
}

/// A field that a move's `set` fills belongs to that move: any other write that
/// would change it is refused, so an approval record cannot be rewritten
/// afterwards. Sending the value it already has (a form sends every field) is
/// fine. `t` is the move this write makes, if any.
pub fn protect_set_fields(edef: &Value, t: Option<&Value>, old: Option<&Value>, rec: &Value, actor: &Actor) -> Result<(), ApiErr> {
    let filled_now: Vec<&String> = t.and_then(|t| t.get("set")).and_then(|s| s.as_object()).map(|s| s.keys().collect()).unwrap_or_default();
    for mv in transitions(edef) {
        for name in mv.get("set").and_then(|s| s.as_object()).into_iter().flat_map(|s| s.keys()) {
            if filled_now.contains(&name) {
                continue;
            }
            let before = old.and_then(|o| o.get(name)).cloned().unwrap_or(Value::Null);
            let after = rec.get(name).cloned().unwrap_or(Value::Null);
            // A draft can start with its creator as owner and stamp the
            // submitter again on a move. The create cannot choose another owner.
            if old.is_none() && !actor.key && after.as_str() == Some(&actor.name)
                && edef["fields"][name]["default"] == "current_user"
            {
                continue;
            }
            if !crate::same_value(&before, &after) {
                let fdef = edef.pointer(&format!("/fields/{}", name)).cloned().unwrap_or(Value::Null);
                return Err((
                    403,
                    "not_allowed",
                    format!("{} is filled in by {}; it cannot be changed directly", label(name, &fdef), move_name(edef, mv)),
                    Some(name.clone()),
                ));
            }
        }
    }
    Ok(())
}

/// The fields a write would have the engine fill: those in the `set` of the
/// move that `input` makes from `cur`. The caller may send them without
/// write permission; their value is replaced anyway.
pub fn set_fields(edef: &Value, cur: &Value, input: &Map<String, Value>) -> BTreeSet<String> {
    let mut merged = cur.clone();
    if let Some(o) = merged.as_object_mut() {
        for (k, v) in input {
            o.insert(k.clone(), v.clone());
        }
    }
    keelson_engine::find_move(edef, Some(cur), &merged)
        .and_then(|t| t.get("set"))
        .and_then(|s| s.as_object())
        .map(|s| s.keys().cloned().collect())
        .unwrap_or_default()
}

/// `product.price` in a move's `set`: a value copied through a link.
fn copied_path(v: &str) -> Option<Vec<String>> {
    v.contains('.').then(|| v.split('.').map(String::from).collect())
}

/// `total` in a move's `set`: one of the record's own fields or computed
/// values (rollups included). A keyword in `SET_VALUES` wins over a field of
/// the same name.
fn own_value<'a>(edef: &'a Value, v: &str) -> Option<&'a Value> {
    if v.contains('.') || SET_VALUES.iter().any(|(k, _)| *k == v) {
        return None;
    }
    edef.get("fields").and_then(|f| f.get(v)).or_else(|| edef.get("computed").and_then(|c| c.get(v)))
}

/// Checks that `actor` may make move `t` from `old`, then fills its `set`
/// fields in `rec` (record `id` of `ent`, as this write leaves it).
#[allow(clippy::too_many_arguments)]
pub fn apply(loader: &Loader, ent: &str, edef: &Value, id: Option<&str>, old: Option<&Value>, t: &Value, actor: &Actor, rec: &mut Value) -> Result<(), ApiErr> {
    let (db, contract) = (loader.db, loader.contract);
    let field = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).map(String::from);
    if !may_move_for(contract, edef, actor, t) {
        return Err((403, "not_allowed", refusal(contract, edef, t), field));
    }
    let now = crate::now();
    let set: Vec<(&String, &str)> = t.get("set").and_then(|s| s.as_object()).into_iter().flatten().map(|(k, v)| (k, v.as_str().unwrap_or(""))).collect();
    // the record's own values as they are just before the move: this save's
    // other changes count, the stage is still the old one and nothing the move
    // fills is filled yet. Worked out once, and only when a value is copied.
    let before: Option<Value> = set.iter().any(|(_, v)| own_value(edef, v).is_some()).then(|| {
        let mut b = rec.clone();
        if let (Some(f), Some(o), Some(old)) = (field.as_deref(), b.as_object_mut(), old) {
            o.insert(f.to_string(), old.get(f).cloned().unwrap_or(Value::Null));
        }
        crate::work_out(loader, ent, edef, id, &mut b);
        b
    });
    for (name, keyword) in set {
        // `null` clears the field (an approval reset when a document is sent back)
        if t.pointer(&format!("/set/{}", name)).map(|v| v.is_null()).unwrap_or(false) {
            if let Some(o) = rec.as_object_mut() {
                o.insert(name.clone(), Value::Null);
            }
            continue;
        }
        // a value read through a link, as it is at the moment of the move;
        // `''` (an empty text) is stored as no value
        if let Some(path) = copied_path(keyword) {
            let value = match loader.value(edef, rec, &path) {
                Value::String(s) if s.is_empty() => Value::Null,
                v => v,
            };
            if let Some(o) = rec.as_object_mut() {
                o.insert(name.clone(), value);
            }
            continue;
        }
        if let (Some(_), Some(b)) = (own_value(edef, keyword), before.as_ref()) {
            let value = match b.get(keyword).cloned().unwrap_or(Value::Null) {
                Value::String(s) if s.is_empty() => Value::Null,
                v => v,
            };
            if let Some(o) = rec.as_object_mut() {
                o.insert(name.clone(), value);
            }
            continue;
        }
        // like `default: current_user`, this needs a person with an account
        if keyword == "current_user" && (actor.key || !users::exists(db, &actor.name)) {
            let fdef = edef.pointer(&format!("/fields/{}", name)).cloned().unwrap_or(Value::Null);
            return Err((
                422,
                "invalid_user",
                format!("{} fills {} with the person making the move, so someone signed in must make it, not an API key", move_name(edef, t), label(name, &fdef)),
                Some(name.clone()),
            ));
        }
        if keyword == "current_owner" && !actor.owner.as_deref().is_some_and(|owner| users::exists(db, owner)) {
            return Err((422, "invalid_user", "this call has no account to fill current_owner".into(), Some(name.clone())));
        }
        let value = set_value(keyword, actor, &now).ok_or((500, "rule_error", format!("{}: `{}` is not a value a move can set", move_name(edef, t), keyword), Some(name.clone())))?;
        if let Some(o) = rec.as_object_mut() {
            o.insert(name.clone(), value);
        }
    }
    Ok(())
}

/// For `/meta`: mark each move `allowed` for this caller (from its roles; a
/// guard can only be known when the move is tried), and leave out of `set`
/// any field the caller may not see.
pub fn annotate(contract: &Value, actor: &Actor, meta: &mut Value) {
    let Some(ents) = meta.get_mut("entities").and_then(|e| e.as_object_mut()) else { return };
    for (ename, e) in ents.iter_mut() {
        let Some(edef) = contract.pointer(&format!("/entities/{}", ename)) else { continue };
        let hide = access::hidden(contract, edef, actor);
        let originals = transitions(edef);
        for (i, t) in e.pointer_mut("/lifecycle/transitions").and_then(|t| t.as_array_mut()).into_iter().flatten().enumerate() {
            let Some(orig) = originals.get(i) else { continue };
            if let Some(s) = t.get_mut("set").and_then(|s| s.as_object_mut()) {
                s.retain(|k, _| !hide.contains(k));
            }
            if t.is_object() {
                t["allowed"] = json!(may_move_for(contract, edef, actor, orig));
            }
        }
    }
}

/// For the who-can-do-what summary: every move limited by `roles`, with the
/// roles that may make it (counting roles that inherit a listed one).
pub fn restricted_moves(contract: &Value) -> Value {
    let mut all_roles: Vec<String> = contract.get("roles").and_then(|r| r.as_object()).map(|r| r.keys().cloned().collect()).unwrap_or_default();
    all_roles.sort();
    let mut out = Map::new();
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        let mut moves = Map::new();
        for t in transitions(edef).iter().filter(|t| t.get("roles").is_some()) {
            let listed = names(t.get("roles"));
            let sends = crate::connectors::sending::connector_of(edef).is_some();
            let may: Vec<&String> = all_roles.iter().filter(|r| access::effective(contract, std::slice::from_ref(*r)).iter().any(|e| !(sends && e == "connector") && listed.contains(&e.as_str()))).collect();
            let who: Vec<String> = listed.iter().map(|r| role_title(contract, r)).collect();
            let who = match listed.as_slice() {
                ["connector"] if sends => "connector only".into(),
                [] => "admins only".into(),
                _ => format!("{} (and admins)", who.join(" or ")),
            };
            moves.insert(move_name(edef, t), json!({"from": t.get("from"), "to": t.get("to"), "roles": may, "who": who}));
        }
        if !moves.is_empty() {
            out.insert(ename.clone(), Value::Object(moves));
        }
    }
    Value::Object(out)
}

/// Unknown `user.<x>` paths in a guard, including `user` alone.
fn bad_user_paths(e: &keelson_expr::Expr, out: &mut Vec<String>) {
    use keelson_expr::Kind;
    match &e.kind {
        Kind::Path(p) if p.first().map(|s| s == "user").unwrap_or(false) => {
            if !(p.len() == 2 && matches!(p[1].as_str(), "name" | "roles" | "via")) {
                out.push(p.join("."));
            }
        }
        Kind::List(items) | Kind::Call(_, items) => items.iter().for_each(|i| bad_user_paths(i, out)),
        Kind::Not(x) | Kind::Neg(x) => bad_user_paths(x, out),
        Kind::Bin(_, l, r) | Kind::In(l, r) => {
            bad_user_paths(l, out);
            bad_user_paths(r, out);
        }
        _ => {}
    }
}

/// Contract checks for `roles`, `set` and `user` in guards on transitions.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    let roles = contract.get("roles").and_then(|r| r.as_object());
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for (i, t) in transitions(edef).iter().enumerate() {
            let at = format!("{}.lifecycle.{}", ename, t.get("name").and_then(|n| n.as_str()).map(String::from).unwrap_or_else(|| format!("transitions[{}]", i)));
            check_roles(t, roles, crate::connectors::sending::connector_of(edef).is_some(), &at, &mut errs);
            check_set(contract, t, ename, edef, &at, &mut errs);
            check_guard_user(t, ename, edef, &at, &mut errs);
        }
    }
    errs
}

/// Can a lookup's value be stored in this field? The same type, a number into
/// money or back, or any text-like value into plain text.
fn copy_fits(from: &str, to: &str) -> bool {
    const NUMERIC: [&str; 2] = ["number", "money"];
    const TEXT: [&str; 5] = ["text", "email", "phone", "url", "enum"];
    from == to || (NUMERIC.contains(&from) && NUMERIC.contains(&to)) || (to == "text" && TEXT.contains(&from))
}

fn check_roles(t: &Value, roles: Option<&Map<String, Value>>, sends: bool, at: &str, errs: &mut Vec<String>) {
    match t.get("roles") {
        None => {}
        Some(Value::Array(a)) if a.is_empty() => errs.push(format!("{}.roles: list at least one role, or leave `roles` out to let anyone who may update the record make this move", at)),
        Some(Value::Array(a)) => {
            let defined = |r: &str| (sends && r == "connector") || roles.map(|d| d.contains_key(r)).unwrap_or(false);
            for r in a.iter().filter(|r| !r.as_str().map(defined).unwrap_or(false)) {
                errs.push(format!("{}.roles: `{}` is not a role defined under `roles`", at, r.as_str().unwrap_or("?")));
            }
        }
        Some(_) => errs.push(format!("{}.roles: must be a list of roles", at)),
    }
}

fn check_set(contract: &Value, t: &Value, ename: &str, edef: &Value, at: &str, errs: &mut Vec<String>) {
    let s = match t.get("set") {
        None => return,
        Some(Value::Object(s)) => s,
        Some(_) => return errs.push(format!("{}.set: must be a map of field: value, e.g. {{ approved_by: current_user, approved_on: today }}", at)),
    };
    let lc_field = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).unwrap_or("");
    let known: Vec<String> = SET_VALUES.iter().map(|(k, t)| format!("`{}` (a {} field)", k, t)).collect();
    for (fname, v) in s {
        let fdef = edef.pointer(&format!("/fields/{}", fname));
        let ftype = fdef.and_then(|f| f.get("type")).and_then(|t| t.as_str()).unwrap_or("");
        if fname == lc_field {
            errs.push(format!("{}.set: cannot set `{}`, the lifecycle field itself", at, fname));
        }
        if v.is_null() {
            match fdef {
                None => errs.push(format!("{}.set: `{}` is not a field of {}", at, fname, ename)),
                Some(f) if f.get("required").and_then(|r| r.as_bool()) == Some(true) => errs.push(format!("{}.set.{}: `null` would clear a required field", at, fname)),
                Some(f) if crate::numbering::is_numbered(f) => errs.push(format!("{}.set.{}: a numbered field is never cleared", at, fname)),
                _ => {}
            }
            continue;
        }
        if let (Some(_), Some(path)) = (fdef, v.as_str().and_then(copied_path)) {
            check_copy(contract, ename, edef, fname, ftype, &path, &format!("{}.set.{}", at, fname), errs);
            continue;
        }
        if let (Some(_), Some(src)) = (fdef, v.as_str().and_then(|v| own_value(edef, v).map(|d| (v, d)))) {
            check_own(contract, edef, fname, ftype, src, &format!("{}.set.{}", at, fname), errs);
            continue;
        }
        match (fdef, v.as_str().and_then(|v| SET_VALUES.iter().find(|(k, _)| *k == v))) {
            (None, _) => errs.push(format!("{}.set: `{}` is not a field of {}", at, fname, ename)),
            (_, None) => errs.push(format!(
                "{}.set.{}: `{}` is not a value a move can set; use {}, a field or computed value of {}, or a value through a link such as `customer.name`",
                at, fname, v.as_str().unwrap_or("?"), known.join(" or "), ename
            )),
            (Some(_), Some((k, need))) if *need != ftype => errs.push(format!("{}.set.{}: `{}` needs a `{}` field, but {} is `{}`", at, fname, k, need, fname, ftype)),
            _ => {}
        }
    }
}

/// `set: { unit_price: product.price }`: the path must lead to a stored field
/// of a type the field can hold, and copying it must not show the value to
/// someone who could not read it where it came from.
#[allow(clippy::too_many_arguments)]
fn check_copy(contract: &Value, ename: &str, edef: &Value, fname: &str, ftype: &str, path: &[String], at: &str, errs: &mut Vec<String>) {
    let target = match lookups::resolve(contract, edef, path) {
        Ok(t) => t,
        Err(e) => return errs.push(format!("{}: {}", at, e)),
    };
    let from = target.def.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if ftype == "file" || from == "file" {
        return errs.push(format!("{}: a file cannot be copied by a move", at));
    }
    if (ftype == "ref" || from == "ref") && (from != ftype || target.def.get("entity") != edef.pointer(&format!("/fields/{}/entity", fname))) {
        return errs.push(format!("{}: `{}` is a `{}`, which `{}` (a `{}` field) cannot hold", at, path.join("."), from, fname, ftype));
    }
    if !copy_fits(from, ftype) {
        let what = if target.computed && from.is_empty() { "a computed field with no `type`".to_string() } else { format!("a `{}`", from) };
        return errs.push(format!("{}: `{}` is {}, which `{}` (a `{}` field) cannot hold", at, path.join("."), what, fname, ftype));
    }
    if let Some(role) = access::lookup_leak(contract, edef, fname, path) {
        errs.push(format!(
            "{}: `{}` is not visible to everyone who can read `{}` ({} cannot read it), so copying it would show it to them; give `{}` a `read` list that only allows people who can read {}.{}",
            at, path.join("."), fname, role, fname, target.entity, path[path.len() - 1]
        ));
    }
    let _ = ename;
}

/// `set: { issued_total: total }`: a value of the record itself, copied as it
/// is just before the move. It must be of a type the field can hold, not the
/// field itself, and copying it must not show it to someone who could not read
/// it on the record.
fn check_own(contract: &Value, edef: &Value, fname: &str, ftype: &str, (src, sdef): (&str, &Value), at: &str, errs: &mut Vec<String>) {
    if src == fname {
        return errs.push(format!("{}: a field cannot be set from itself", at));
    }
    let from = sdef.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if ftype == "file" || from == "file" {
        return errs.push(format!("{}: a file cannot be copied by a move", at));
    }
    if from.is_empty() {
        return errs.push(format!("{}: `{}` is a computed field with no `type`; give it one (e.g. `type: money`) so it can be copied", at, src));
    }
    if (ftype == "ref" || from == "ref") && (from != ftype || sdef.get("entity") != edef.pointer(&format!("/fields/{}/entity", fname))) {
        return errs.push(format!("{}: `{}` is a `{}`, which `{}` (a `{}` field) cannot hold", at, src, from, fname, ftype));
    }
    if !copy_fits(from, ftype) {
        return errs.push(format!("{}: `{}` is a `{}`, which `{}` (a `{}` field) cannot hold", at, src, from, fname, ftype));
    }
    if let Some(role) = access::lookup_leak(contract, edef, fname, &[src.to_string()]) {
        errs.push(format!(
            "{}: `{}` is not visible to everyone who can read `{}` ({} cannot read it), so copying it would show it to them; give `{}` a `read` list that only allows people who can read `{}`",
            at, src, fname, role, fname, src
        ));
    }
}

fn check_guard_user(t: &Value, ename: &str, edef: &Value, at: &str, errs: &mut Vec<String>) {
    let Some(Ok(ast)) = t.get("guard").and_then(|g| g.as_str()).map(keelson_expr::parse) else { return };
    let mut bad = vec![];
    bad_user_paths(&ast, &mut bad);
    for p in bad {
        errs.push(format!("{}.guard: `{}` is not known; a guard can use `user.name`, `user.roles` and `user.via`", at, p));
    }
    if keelson_expr::references(&ast).0.iter().any(|f| f == "user") && edef.pointer("/fields/user").is_some() {
        errs.push(format!("{}: a field cannot be called `user` when a guard uses `user` (the person making the move)", ename));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Scope;

    pub fn contract() -> Value {
        json!({
            "roles": {"staff": {"title": "Staff"}, "manager": {"title": "Sales manager", "inherits": ["staff"]}, "director": {"title": "Director", "inherits": ["manager"]}},
            "entities": {"PurchaseRequest": {
                "fields": {"amount": {"type": "money"}, "requested_by": {"type": "user"}, "approved_by": {"type": "user", "write": ["director"]}, "approved_on": {"type": "date"},
                    "status": {"type": "enum", "values": ["Draft", "Submitted", "Approved"]}, "secret": {"type": "text", "read": ["director"]}, "note": {"type": "text"}},
                "lifecycle": {"field": "status", "initial": "Draft", "transitions": [
                    {"name": "submit", "from": ["Draft"], "to": "Submitted"},
                    {"name": "approve", "from": ["Submitted"], "to": "Approved", "roles": ["manager"],
                     "guard": "requested_by != user.name && (amount <= 10000 || 'director' in user.roles)", "message": "not this one",
                     "set": {"approved_by": "current_user", "approved_on": "today", "secret": "today"}}
                ]}
            }}
        })
    }

    fn who(name: &str, roles: &[&str]) -> Actor {
        Actor { via: crate::auth::Via::Screen, client: None, owner: Some(name.into()), key: false, name: name.into(), scope: Scope::Use, roles: roles.iter().map(|r| r.to_string()).collect(), all_data: false }
    }

    fn approve(c: &Value) -> &Value {
        &c["entities"]["PurchaseRequest"]["lifecycle"]["transitions"][1]
    }

    #[test]
    fn roles_on_a_move_count_inherited_roles_and_admins_may_make_any_move() {
        let c = contract();
        assert!(may_move(&c, &who("mei", &["manager"]), approve(&c)));
        assert!(may_move(&c, &who("dan", &["director"]), approve(&c)), "director inherits manager");
        assert!(!may_move(&c, &who("sam", &["staff"]), approve(&c)));
        assert!(!may_move(&c, &who("fin", &[]), approve(&c)));
        assert!(may_move(&c, &Actor { all_data: true, ..who("root", &[]) }, approve(&c)));
        assert!(may_move(&c, &who("fin", &[]), &c["entities"]["PurchaseRequest"]["lifecycle"]["transitions"][0]), "no roles: open");
        assert_eq!(refusal(&c, &c["entities"]["PurchaseRequest"], approve(&c)), "Only Sales manager may approve");
        let mut two = approve(&c).clone();
        two["roles"] = json!(["manager", "director"]);
        two.as_object_mut().unwrap().remove("name");
        assert_eq!(refusal(&c, &c["entities"]["PurchaseRequest"], &two), "Only Sales manager or Director may move status to Approved");
    }

    #[test]
    fn set_values_and_the_fields_a_move_fills() {
        let me = who("mei", &[]);
        assert_eq!(set_value("current_user", &me, "2026-11-29T10:00:00.000Z"), Some(json!("mei")));
        assert_eq!(set_value("today", &me, "2026-11-29T10:00:00.000Z"), Some(json!("2026-11-29")));
        assert_eq!(set_value("now", &me, "2026-11-29T10:00:00.000Z"), Some(json!("2026-11-29T10:00:00Z")));
        // with a clock set, `today` is the workspace's date: 20:00 UTC is the next day at +08:00
        keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 }));
        assert_eq!(set_value("today", &me, "ignored"), Some(json!("2026-11-30")));
        assert_eq!(set_value("now", &me, "ignored"), Some(json!("2026-11-29T20:00:00Z")));
        keelson_engine::set_clock(None);
        assert_eq!(set_value("yesterday", &me, "2026-11-29T10:00:00.000Z"), None);
        let c = contract();
        let e = &c["entities"]["PurchaseRequest"];
        let cur = json!({"status": "Submitted", "amount": 5});
        let input: Map<String, Value> = serde_json::from_value(json!({"status": "Approved", "approved_by": "x"})).unwrap();
        assert_eq!(set_fields(e, &cur, &input).into_iter().collect::<Vec<_>>(), ["approved_by", "approved_on", "secret"]);
        let input: Map<String, Value> = serde_json::from_value(json!({"note": "x"})).unwrap();
        assert!(set_fields(e, &cur, &input).is_empty(), "no move, nothing set");
    }

    #[test]
    fn meta_marks_each_move_for_the_caller_and_hides_fields_they_cannot_see() {
        let c = contract();
        let sam = who("sam", &["staff"]);
        let mut m = access::contract_for(&c, &sam);
        annotate(&c, &sam, &mut m);
        let ts = &m["entities"]["PurchaseRequest"]["lifecycle"]["transitions"];
        assert_eq!(ts[0]["allowed"], true);
        assert_eq!(ts[1]["allowed"], false);
        assert_eq!(ts[1]["roles"], json!(["manager"]));
        assert_eq!(ts[1]["set"], json!({"approved_by": "current_user", "approved_on": "today"}), "a hidden field is not named");
        let dan = who("dan", &["director"]);
        let mut m = access::contract_for(&c, &dan);
        annotate(&c, &dan, &mut m);
        assert_eq!(m["entities"]["PurchaseRequest"]["lifecycle"]["transitions"][1]["allowed"], true);
    }

    #[test]
    fn the_summary_lists_who_may_make_each_restricted_move() {
        let r = restricted_moves(&contract());
        assert_eq!(r["PurchaseRequest"]["approve"]["roles"], json!(["director", "manager"]));
        assert_eq!(r["PurchaseRequest"]["approve"]["who"], "Sales manager (and admins)");
        assert!(r["PurchaseRequest"].get("submit").is_none());
    }

    #[test]
    fn contract_checks() {
        let mut c = contract();
        c["entities"]["PurchaseRequest"]["fields"]["secret"]["type"] = json!("date");
        assert!(check(&c).is_empty(), "{:?}", check(&c));
        let bad = |edit: &dyn Fn(&mut Value)| {
            let mut c = c.clone();
            edit(&mut c["entities"]["PurchaseRequest"]["lifecycle"]["transitions"][1]);
            check(&c).join("\n")
        };
        assert!(bad(&|t| t["roles"] = json!(["boss"])).contains("`boss` is not a role"));
        assert!(bad(&|t| t["roles"] = json!([])).contains("at least one role"));
        assert!(bad(&|t| t["roles"] = json!("manager")).contains("must be a list"));
        assert!(bad(&|t| t["set"] = json!({"approver": "current_user"})).contains("`approver` is not a field"));
        assert!(bad(&|t| t["set"] = json!({"approved_by": null})).is_empty(), "null clears an optional field");
        assert!(bad(&|t| t["set"] = json!({"nope": null})).contains("`nope` is not a field"));
        assert!(bad(&|t| t["set"] = json!({"approved_on": "current_user"})).contains("needs a `user` field"));
        assert!(bad(&|t| t["set"] = json!({"approved_by": "today"})).contains("needs a `date` field"));
        assert!(bad(&|t| t["set"] = json!({"approved_by": "me"})).contains("`me` is not a value a move can set"));
        assert!(bad(&|t| t["set"] = json!({"status": "today"})).contains("lifecycle field itself"));
        assert!(bad(&|t| t["set"] = json!(["approved_by"])).contains("must be a map"));
        assert!(bad(&|t| t["set"] = json!({"note": "amount.x"})).contains("`amount` is not a link"));
        assert!(bad(&|t| t["guard"] = json!("user.email != ''")).contains("`user.email` is not known"));
        assert!(bad(&|t| t["guard"] = json!("user != null")).contains("`user` is not known"));
        c["entities"]["PurchaseRequest"]["fields"]["user"] = json!({"type": "text"});
        assert!(check(&c).join("\n").contains("cannot be called `user`"));
    }
}
