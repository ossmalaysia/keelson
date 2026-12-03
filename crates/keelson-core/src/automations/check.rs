//! Contract checks for `automations:`, made when a contract is proposed, so a
//! mistake is refused then and not found when a run fails.
use super::clock;
use crate::access;
use crate::changes::expr_errors;
use serde_json::{Map, Value};

/// Names an automation's expressions may use besides the record's fields.
const META: [&str; 4] = ["id", "version", "created_at", "updated_at"];

fn entity<'a>(c: &'a Value, name: &str) -> Option<&'a Value> {
    c.get("entities").and_then(|e| e.get(name))
}

pub fn check(c: &Value) -> Vec<String> {
    let Some(autos) = c.get("automations").filter(|a| !a.is_null()) else { return vec![] };
    let Some(map) = autos.as_object() else { return vec!["automations: must be a map of name: automation".to_string()] };
    map.iter().flat_map(|(name, def)| check_one(c, name, def)).collect()
}

fn check_one(c: &Value, name: &str, def: &Value) -> Vec<String> {
    let at = format!("automations.{}", name);
    let mut errs = vec![];
    if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
        errs.push(format!("{}: an automation name must be letters, digits and '_'", at));
    }
    let Some(d) = def.as_object() else { return vec![format!("{}: must be a map with run_as, when and do", at)] };
    for k in d.keys() {
        match k.as_str() {
            "title" | "run_as" | "when" | "if" | "do" | "every" | "for" => {}
            _ => errs.push(format!("{}: `{}` is not part of an automation (use title, run_as, when or every and for, if, do)", at, k)),
        }
    }
    check_run_as(c, &at, d.get("run_as"), &mut errs);
    let scheduled = d.contains_key("every") || d.contains_key("for");
    let found = if scheduled { check_schedule(c, &at, d, &mut errs) } else { check_when(c, &at, d.get("when"), &mut errs) };
    let Some((ename, edef)) = found else { return errs };
    match d.get("if") {
        None => {}
        Some(Value::String(src)) => errs.extend(expr_errors(c, &format!("{}.if", at), ename, edef, src, &META)),
        Some(_) => errs.push(format!("{}.if: must be an expression in quotes, e.g. \"amount > 50000\"", at)),
    }
    let actions = match d.get("do") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => {
            errs.push(format!("{}.do: list at least one action (update, move, create, notify or for_each)", at));
            return errs;
        }
    };
    let src = Source { c, ename, edef };
    for (i, a) in actions.iter().enumerate() {
        errs.extend(check_action(&src, &format!("{}.do[{}]", at, i), a));
    }
    // an `if` or a schedule's `where` decides whether the actions happen
    if let (Some(cond), true) = (d.get("if").and_then(|i| i.as_str()), errs.is_empty()) {
        errs.extend(if_leaks(&src, &format!("{}.if", at), "if", cond, actions));
    }
    // so does a date trigger's date: when the actions happen tells its value
    if let (Some(field), true) = (def.pointer("/when/date").and_then(|i| i.as_str()), errs.is_empty()) {
        errs.extend(if_leaks(&src, &format!("{}.when.date", at), "date", field, actions));
    }
    if let (Some(cond), true) = (def.pointer("/for/where").and_then(|i| i.as_str()), errs.is_empty()) {
        errs.extend(if_leaks(&src, &format!("{}.for.where", at), "where", cond, actions));
    }
    errs
}

/// A schedule: `every` that parses, and `for: { entity, where }` (no `when`).
fn check_schedule<'a>(c: &'a Value, at: &str, d: &'a Map<String, Value>, errs: &mut Vec<String>) -> Option<(&'a str, &'a Value)> {
    if d.contains_key("when") {
        errs.push(format!("{}: a schedule (`every`) has no `when`; it goes through the records `for` names", at));
    }
    match d.get("every").and_then(|e| e.as_str()) {
        Some(e) if clock::parse_every(e).is_some() => {}
        other => errs.push(format!("{}.every: `{}` is not a schedule; write hourly, daily at HH:MM or weekly on <day> at HH:MM (app time)", at, other.unwrap_or("?"))),
    }
    let Some(f) = d.get("for").and_then(|f| f.as_object()) else {
        errs.push(format!("{}.for: give the records to go through, e.g. {{ entity: Job, where: \"status == 'Open'\" }}", at));
        return None;
    };
    if let Some(k) = f.keys().find(|k| *k != "entity" && *k != "where") {
        errs.push(format!("{}.for: `{}` is not part of `for` (use entity and where)", at, k));
    }
    let ename = f.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let Some(edef) = entity(c, ename) else {
        errs.push(format!("{}.for.entity: `{}` is not an entity", at, ename));
        return None;
    };
    match f.get("where") {
        None => {}
        Some(Value::String(src)) => errs.extend(expr_errors(c, &format!("{}.for.where", at), ename, edef, src, &META)),
        Some(_) => errs.push(format!("{}.for.where: must be an expression in quotes", at)),
    }
    Some((ename, edef))
}

fn check_run_as(c: &Value, at: &str, run_as: Option<&Value>, errs: &mut Vec<String>) {
    match run_as.and_then(|r| r.as_str()) {
        None => errs.push(format!("{}.run_as: name the role the automation acts as (one declared under `roles`); it is required", at)),
        Some(r) if c.pointer(&format!("/roles/{}", r)).is_none() => errs.push(format!("{}.run_as: `{}` is not a role declared under `roles`", at, r)),
        _ => {}
    }
}

/// The trigger: a known entity and exactly one of `created`, `changed`, `moves`.
fn check_when<'a>(c: &'a Value, at: &str, when: Option<&'a Value>, errs: &mut Vec<String>) -> Option<(&'a str, &'a Value)> {
    let Some(w) = when.and_then(|w| w.as_object()) else {
        errs.push(format!("{}.when: give the entity and what happens to it, e.g. {{ entity: Deal, moves: {{ to: Won }} }}", at));
        return None;
    };
    let at = format!("{}.when", at);
    for k in w.keys() {
        match k.as_str() {
            "entity" | "created" | "changed" | "moves" | "date" | "before" | "after" => {}
            _ => errs.push(format!("{}: `{}` is not a trigger (use created, changed, moves or date)", at, k)),
        }
    }
    let ename = w.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let Some(edef) = entity(c, ename) else {
        errs.push(format!("{}.entity: `{}` is not an entity", at, ename));
        return None;
    };
    let kinds = ["created", "changed", "moves", "date"].iter().filter(|k| w.contains_key(**k)).count();
    if kinds != 1 {
        errs.push(format!("{}: give exactly one of created, changed, moves or date", at));
    }
    check_trigger(edef, ename, &at, w, errs);
    check_date(edef, ename, &at, w, errs);
    Some((ename, edef))
}

/// `date: <date or datetime field>` with at most one of `before`/`after: Nd|Nh|Nm`.
fn check_date(edef: &Value, ename: &str, at: &str, w: &Map<String, Value>, errs: &mut Vec<String>) {
    for k in ["before", "after"].into_iter().filter(|k| w.contains_key(*k)) {
        if !w.contains_key("date") {
            errs.push(format!("{}.{}: goes with `date`", at, k));
        } else if w[k].as_str().and_then(clock::duration).is_none() {
            errs.push(format!("{}.{}: `{}` is not a time; write a whole number of days, hours or minutes, e.g. 1d, 12h, 30m", at, k, w[k]));
        }
    }
    if w.contains_key("before") && w.contains_key("after") {
        errs.push(format!("{}: give `before` or `after`, not both", at));
    }
    let Some(d) = w.get("date") else { return };
    let f = d.as_str().unwrap_or("?");
    match edef.pointer(&format!("/fields/{}/type", f)).and_then(|t| t.as_str()) {
        Some("date" | "datetime") => {}
        Some(t) => errs.push(format!("{}.date: `{}` is a `{}` field; a date trigger needs a `date` or `datetime` field", at, f, t)),
        None if edef.pointer(&format!("/computed/{}", f)).is_some() => errs.push(format!("{}.date: `{}` is computed; a date trigger needs a stored `date` or `datetime` field", at, f)),
        None => errs.push(format!("{}.date: `{}` is not a field of {}", at, f, ename)),
    }
}

fn check_trigger(edef: &Value, ename: &str, at: &str, w: &Map<String, Value>, errs: &mut Vec<String>) {
    if let Some(v) = w.get("created").filter(|v| **v != Value::Bool(true)) {
        errs.push(format!("{}.created: must be true, not {}", at, v));
    }
    match w.get("changed") {
        None | Some(Value::Bool(true)) => {}
        Some(Value::Array(a)) if !a.is_empty() => {
            for f in a {
                let f = f.as_str().unwrap_or("?");
                if edef.pointer(&format!("/computed/{}", f)).is_some() {
                    errs.push(format!("{}.changed: `{}` is computed and cannot be watched; trigger on the records it is worked out from", at, f));
                } else if edef.pointer(&format!("/fields/{}", f)).is_none() {
                    errs.push(format!("{}.changed: `{}` is not a field of {}", at, f, ename));
                }
            }
        }
        Some(_) => errs.push(format!("{}.changed: a list of fields, e.g. [amount, owner], or true for any field", at)),
    }
    if let Some(m) = w.get("moves") {
        let wanted = match m {
            Value::String(_) => true,
            Value::Object(o) => o.len() == 1 && o.contains_key("to"),
            _ => false,
        };
        if !wanted {
            errs.push(format!("{}.moves: the name of a move, or {{ to: <state> }}", at));
        } else if let Some(e) = move_error(edef, ename, m) {
            errs.push(format!("{}.moves: {}", at, e));
        }
    }
}

/// `moves: name` must be a move of the entity, `moves: { to: S }` one of its states.
fn move_error(edef: &Value, ename: &str, m: &Value) -> Option<String> {
    let ts = edef.pointer("/lifecycle/transitions").and_then(|t| t.as_array());
    let Some(ts) = ts else { return Some(format!("{} has no lifecycle, so it makes no moves", ename)) };
    match m {
        Value::String(n) => (!ts.iter().any(|t| t.get("name").and_then(|x| x.as_str()) == Some(n.as_str()))).then(|| format!("`{}` is not a move of {}", n, ename)),
        _ => {
            let to = &m["to"];
            let states = edef.pointer("/lifecycle/states").and_then(|s| s.as_array());
            let known = states.map(|s| s.contains(to)).unwrap_or(false) || ts.iter().any(|t| t.get("to") == Some(to));
            (!known).then(|| format!("{} is not a state of {}", to, ename))
        }
    }
}

/// The record that fired: its entity, where every value is worked out.
struct Source<'a> {
    c: &'a Value,
    ename: &'a str,
    edef: &'a Value,
}

fn check_action(src: &Source, at: &str, a: &Value) -> Vec<String> {
    let Some(o) = a.as_object() else { return vec![format!("{}: an action is a map: update, move, create, notify or for_each", at)] };
    let kinds: Vec<&str> = ["update", "move", "create", "notify", "for_each"].into_iter().filter(|k| o.contains_key(*k)).collect();
    let extra: Vec<&String> = o.keys().filter(|k| !["update", "move", "create", "notify", "for_each", "record"].contains(&k.as_str())).collect();
    if kinds.len() != 1 || !extra.is_empty() || (o.contains_key("record") && kinds != ["move"]) {
        return vec![format!("{}: each action is exactly one of update, move, create, notify or for_each", at)];
    }
    match kinds[0] {
        "update" => check_update(src, &format!("{}.update", at), &o["update"]),
        "move" => check_move(src, &format!("{}.move", at), &o["move"], o.get("record")),
        "notify" => crate::push::check_action(src.c, src.ename, src.edef, &format!("{}.notify", at), &o["notify"]),
        "for_each" => check_for_each(src, &format!("{}.for_each", at), &o["for_each"]),
        _ => check_create(src, &format!("{}.create", at), &o["create"]),
    }
}

/// The records a `for_each` goes through, as a `Source` of their own (their
/// actions are worked out on them): `entity` with a ref `via` pointing at the
/// entity of the record that fired.
fn for_each_source<'a>(src: &Source<'a>, at: &str, fe: &'a Value) -> Result<Source<'a>, String> {
    let ename = fe.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let Some(edef) = entity(src.c, ename) else { return Err(format!("{}.entity: `{}` is not an entity", at, ename)) };
    let via = fe.get("via").and_then(|v| v.as_str()).unwrap_or("");
    let vdef = edef.pointer(&format!("/fields/{}", via));
    let links = vdef.map(|d| d.get("type").and_then(|t| t.as_str()) == Some("ref") && d.get("entity").and_then(|e| e.as_str()) == Some(src.ename)).unwrap_or(false);
    if !links {
        return Err(format!("{}.via: `{}` must be a ref field of {} that points at {} (the record the automation runs on)", at, via, ename, src.ename));
    }
    Ok(Source { c: src.c, ename, edef })
}

/// `for_each: { entity, via, where, do }`: the linked records, and actions
/// (update, move, notify) that change or tell about each of them.
fn check_for_each(src: &Source, at: &str, fe: &Value) -> Vec<String> {
    let Some(o) = fe.as_object() else { return vec![format!("{}: give entity, via and do, e.g. {{ entity: Quotation, via: deal, where: \"status == 'DRAFT'\", do: [{{ move: withdraw }}] }}", at)] };
    let mut errs: Vec<String> = o.keys().filter(|k| !["entity", "via", "where", "do"].contains(&k.as_str())).map(|k| format!("{}: `{}` is not part of a for_each (use entity, via, where and do)", at, k)).collect();
    let child = match for_each_source(src, at, fe) {
        Ok(s) => s,
        Err(e) => {
            errs.push(e);
            return errs;
        }
    };
    match o.get("where") {
        None => {}
        Some(Value::String(w)) => errs.extend(expr_errors(src.c, &format!("{}.where", at), child.ename, child.edef, w, &META)),
        Some(_) => errs.push(format!("{}.where: must be an expression in quotes, on the {}, e.g. \"status == 'DRAFT'\"", at, child.ename)),
    }
    let actions = match o.get("do") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => {
            errs.push(format!("{}.do: list at least one action (update, move or notify) for each {}", at, child.ename));
            return errs;
        }
    };
    for (i, a) in actions.iter().enumerate() {
        let aat = format!("{}.do[{}]", at, i);
        let kinds: Vec<&str> = a.as_object().map(|m| m.keys().map(|k| k.as_str()).collect()).unwrap_or_default();
        match kinds.as_slice() {
            ["update"] | ["move"] | ["notify"] => {
                if a.pointer("/update/record").is_some() {
                    errs.push(format!("{}.update.record: an action in a for_each changes the {} itself", aat, child.ename));
                    continue;
                }
                errs.extend(check_action(&child, &aat, a));
            }
            ["for_each"] => errs.push(format!("{}: a for_each cannot hold another for_each", aat)),
            _ => errs.push(format!("{}: each action of a for_each is exactly one of update, move or notify (on the {})", aat, child.ename)),
        }
    }
    // `where` decides which records the actions reach: what they write tells its readers what it read
    if let (Some(cond), true) = (o.get("where").and_then(|w| w.as_str()), errs.is_empty()) {
        errs.extend(if_leaks(&child, &format!("{}.where", at), "where", cond, actions));
    }
    errs
}

/// `record:` names a `part_of` field of the record that fired; the action is
/// on the parent it points at. Without it, on the record itself.
fn target<'a>(src: &Source<'a>, at: &str, record: Option<&Value>) -> Result<(&'a str, &'a Value), String> {
    let Some(r) = record else { return Ok((src.ename, src.edef)) };
    let f = r.as_str().unwrap_or("");
    let fdef = src.edef.pointer(&format!("/fields/{}", f));
    let is_part = fdef.map(|d| d.get("type").and_then(|t| t.as_str()) == Some("ref") && d.get("part_of") == Some(&Value::Bool(true))).unwrap_or(false);
    let ent = fdef.and_then(|d| d.get("entity")).and_then(|e| e.as_str()).unwrap_or("");
    match (is_part, entity(src.c, ent)) {
        (true, Some(def)) => Ok((ent, def)),
        _ => Err(format!("{}.record: `{}` must be a `part_of` field of {} (an automation can change only the record itself or the record it is part of)", at, f, src.ename)),
    }
}

fn check_update(src: &Source, at: &str, u: &Value) -> Vec<String> {
    let Some(o) = u.as_object() else { return vec![format!("{}: give `set`, e.g. {{ set: {{ status: \"'Done'\" }} }}", at)] };
    if let Some(k) = o.keys().find(|k| *k != "set" && *k != "record") {
        return vec![format!("{}: `{}` is not part of an update (use set and record)", at, k)];
    }
    let (tname, tdef) = match target(src, at, o.get("record")) {
        Ok(t) => t,
        Err(e) => return vec![e],
    };
    let same = relation(o.get("record"));
    match o.get("set").and_then(|s| s.as_object()).filter(|s| !s.is_empty()) {
        Some(set) => values(src, &format!("{}.set", at), tname, tdef, set, same),
        None => vec![format!("{}.set: a map of field: value", at)],
    }
}

fn check_create(src: &Source, at: &str, cr: &Value) -> Vec<String> {
    let tname = cr.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let Some(tdef) = entity(src.c, tname) else { return vec![format!("{}.entity: `{}` is not an entity", at, tname)] };
    if let Some(k) = cr.as_object().and_then(|o| o.keys().find(|k| *k != "entity" && *k != "data")) {
        return vec![format!("{}: `{}` is not part of a create (use entity and data)", at, k)];
    }
    let mut errs = vec![];
    for (f, d) in tdef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if d.get("default").and_then(|x| x.as_str()) == Some("current_user") {
            errs.push(format!("{}: {}.{} is filled with the person creating the record, and an automation is not a person", at, tname, f));
        }
    }
    match cr.get("data").map(|d| d.as_object()) {
        None => {}
        Some(Some(data)) => errs.extend(values(src, &format!("{}.data", at), tname, tdef, data, Relation::Unrelated)),
        Some(None) => errs.push(format!("{}.data: a map of field: value", at)),
    }
    errs
}

fn check_move(src: &Source, at: &str, m: &Value, record: Option<&Value>) -> Vec<String> {
    let (tname, tdef) = match target(src, at, record) {
        Ok(t) => t,
        Err(e) => return vec![e],
    };
    let Some(name) = m.as_str() else { return vec![format!("{}: the name of a move of {}", at, tname)] };
    let t = tdef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).and_then(|ts| ts.iter().find(|t| t.get("name").and_then(|n| n.as_str()) == Some(name)));
    match t {
        None => vec![format!("{}: `{}` is not a move of {}", at, name, tname)],
        Some(t) => t
            .get("set")
            .and_then(|s| s.as_object())
            .into_iter()
            .flatten()
            .filter(|(_, v)| v.as_str() == Some("current_user"))
            .map(|(f, _)| format!("{}: `{}` fills {} with the person making the move, and an automation is not a person", at, name, f))
            .collect(),
    }
}

/// How the written record is linked to the record that fired.
#[derive(Clone)]
enum Relation { Same, Source(String), Destination(String), Unrelated }

fn relation(record: Option<&Value>) -> Relation {
    record.and_then(Value::as_str).map(|s| Relation::Source(s.to_string())).unwrap_or(Relation::Same)
}

/// The values an action stores in `tname`: real, writable fields, and
/// expressions on the record that fired that do not copy a value to someone
/// who could not read it where it came from.
fn values(src: &Source, at: &str, tname: &str, tdef: &Value, set: &Map<String, Value>, rel: Relation) -> Vec<String> {
    let mut errs = vec![];
    for (f, v) in set {
        let fat = format!("{}.{}", at, f);
        if let Some(e) = field_error(tname, tdef, f) {
            errs.push(format!("{}: {}", fat, e));
            continue;
        }
        let Some(expr) = v.as_str() else {
            errs.push(format!("{}: a value is an expression in quotes, e.g. \"'Open'\" or \"amount * 2\"", fat));
            continue;
        };
        let found = expr_errors(src.c, &fat, src.ename, src.edef, expr, &META);
        if !found.is_empty() {
            errs.extend(found);
            continue;
        }
        errs.extend(leaks(src, &fat, tname, tdef, f, expr, rel.clone()));
    }
    errs
}

/// What an automation cannot store in a field.
fn field_error(tname: &str, tdef: &Value, f: &str) -> Option<String> {
    if tdef.pointer(&format!("/computed/{}", f)).is_some() {
        return Some(format!("`{}` is computed, so it cannot be set", f));
    }
    let Some(fdef) = tdef.pointer(&format!("/fields/{}", f)) else { return Some(format!("`{}` is not a field of {}", f, tname)) };
    if tdef.pointer("/lifecycle/field").and_then(|x| x.as_str()) == Some(f) {
        return Some(format!("`{}` is the lifecycle field; use a `move:` action", f));
    }
    match fdef.get("type").and_then(|t| t.as_str()) {
        Some("user") => Some(format!("`{}` names a person (a `user` field), and an automation is not a person", f)),
        Some("file") => Some(format!("`{}` is a file field; an automation cannot attach files", f)),
        _ => None,
    }
}

fn leaks(src: &Source, at: &str, tname: &str, tdef: &Value, f: &str, expr: &str, rel: Relation) -> Vec<String> {
    leaked(src, tdef, f, expr, rel)
        .into_iter()
        .map(|(p, role)| {
            format!(
                "{}: `{}` of {} is not visible to everyone who can read {}.{} ({} cannot read it), so the automation would show it to them; give `{}` a `read` list that only allows people who can read it",
                at, p, src.ename, tname, f, role, f
            )
        })
        .collect()
}

/// Each value `expr` reads on the record that fired that some reader of `f`
/// of `tdef` (the same record, or another) could not read there, with a role
/// that shows it.
fn leaked(src: &Source, tdef: &Value, f: &str, expr: &str, rel: Relation) -> Vec<(String, String)> {
    let Ok(ast) = keelson_expr::parse(expr) else { return vec![] };
    let mut out = vec![];
    for p in keelson_expr::paths(&ast).iter().filter(|p| !META.contains(&p[0].as_str()) && !matches!(p[0].as_str(), "null" | "true" | "false")) {
        let who = match &rel {
            Relation::Same => access::lookup_leak(src.c, tdef, f, p),
            Relation::Source(link) => access::linked_copy_leak(src.c, tdef, f, src.edef, p, link, true),
            Relation::Destination(link) => access::linked_copy_leak(src.c, tdef, f, src.edef, p, link, false),
            Relation::Unrelated => access::copy_leak(src.c, tdef, f, src.edef, p),
        };
        if let Some(role) = who {
            out.push((p.join("."), role));
        }
    }
    out
}

/// What an action lets people see: entity, definition, field and link to
/// the record that fired. A new record shows itself to everyone who may read
/// its entity (`id`); an update shows its fields; a move the lifecycle field.
fn written<'a>(src: &Source<'a>, a: &'a Value) -> Vec<(&'a str, &'a Value, String, Relation)> {
    // a for_each writes the linked records: never the record that fired
    if let Some(fe) = a.get("for_each") {
        let Ok(child) = for_each_source(src, "", fe) else { return vec![] };
        return fe.get("do").and_then(|d| d.as_array()).into_iter().flatten().flat_map(|x| written(&child, x)).map(|(t, d, f, rel)| {
            let rel = match rel {
                Relation::Same => Relation::Destination(fe.get("via").and_then(Value::as_str).unwrap_or("").to_string()),
                _ => Relation::Unrelated,
            };
            (t, d, f, rel)
        }).collect();
    }
    if let Some(c) = a.get("create") {
        let tname = c.get("entity").and_then(|e| e.as_str()).unwrap_or("");
        return entity(src.c, tname).map(|d| vec![(tname, d, "id".to_string(), Relation::Unrelated)]).unwrap_or_default();
    }
    let (record, fields): (Option<&Value>, Vec<String>) = match (a.get("update"), a.get("move")) {
        (Some(u), _) => (u.get("record"), u.get("set").and_then(|s| s.as_object()).map(|s| s.keys().cloned().collect()).unwrap_or_default()),
        (None, Some(_)) => (a.get("record"), vec![]),
        _ => return vec![],
    };
    let Ok((tname, tdef)) = target(src, "", record) else { return vec![] };
    let fields = if a.get("move").is_some() { tdef.pointer("/lifecycle/field").and_then(|f| f.as_str()).map(|f| vec![f.to_string()]).unwrap_or_default() } else { fields };
    fields.into_iter().map(|f| (tname, tdef, f, relation(record))).collect()
}

/// An `if` decides whether the actions happen at all, so what they write tells
/// its readers what the `if` read: the same check as a copied value.
fn if_leaks(src: &Source, at: &str, what: &str, cond: &str, actions: &[Value]) -> Vec<String> {
    let mut errs: Vec<String> = vec![];
    for a in actions {
        for (tname, tdef, f, same) in written(src, a) {
            for (p, role) in leaked(src, tdef, &f, cond, same) {
                let shown = if f == "id" { format!("a new {}", tname) } else { format!("{}.{}", tname, f) };
                let e = format!(
                    "{}: the `{}` reads `{}` of {}, which {} cannot read, but they can read {} that this automation writes only when it holds, so it would tell them; leave it out of the `{}` or limit who can read {}",
                    at, what, p, src.ename, role, shown, what, shown
                );
                if !errs.contains(&e) {
                    errs.push(e);
                }
            }
        }
    }
    errs
}
