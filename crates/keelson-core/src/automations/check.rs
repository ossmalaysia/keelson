//! Contract checks for `automations:`, made when a contract is proposed, so a
//! mistake is refused then and not found when a run fails.
use super::clock;
use crate::access;
use crate::changes::{expr_errors, expr_errors_with};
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
            "title" | "run_as" | "when" | "if" | "do" | "every" | "for" | "shares" | "let" => {}
            _ => errs.push(format!("{}: `{}` is not part of an automation (use title, run_as, when or every and for, let, if, do, shares)", at, k)),
        }
    }
    check_run_as(c, &at, d.get("run_as"), &mut errs);
    let scheduled = d.contains_key("every") || d.contains_key("for");
    let found = if scheduled { check_schedule(c, &at, d, &mut errs) } else { check_when(c, &at, d.get("when"), &mut errs) };
    let Some((ename, edef)) = found else { return errs };
    // who is told by a notification is decided by what its conditions read on the record: no `find` there
    let notifies = d.get("do").and_then(|a| a.as_array()).is_some_and(|a| a.iter().any(sends));
    let lets = check_lets(c, &at, ename, edef, def, notifies, &mut errs);
    let also: Vec<&str> = META.iter().copied().chain(lets.iter().map(|(n, _)| n.as_str())).collect();
    match d.get("if") {
        None => {}
        Some(Value::String(src)) => {
            errs.extend(expr_errors_with(c, &format!("{}.if", at), ename, edef, src, &also, true));
            errs.extend(no_finds_with_notify(&format!("{}.if", at), src, notifies));
        }
        Some(_) => errs.push(format!("{}.if: must be an expression in quotes, e.g. \"amount > 50000\"", at)),
    }
    let actions = match d.get("do") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => {
            errs.push(format!("{}.do: list at least one action (update, move, create, notify or for_each)", at));
            return errs;
        }
    };
    let shares = check_shares(&at, ename, edef, def, &mut errs);
    // each step sees the records the steps before it made (`create: { as: <name> }`)
    let mut src = Source { c, ename, edef, finds: true, names: vec![], shares, lets, peer_where: false };
    for (i, a) in actions.iter().enumerate() {
        errs.extend(check_action(&src, &format!("{}.do[{}]", at, i), a));
        if let Some(cond) = a.get("if") {
            errs.extend(check_step_if(&src, &format!("{}.do[{}].if", at, i), cond, a, notifies));
        }
        if let Some(name) = a.pointer("/create/as") {
            let nat = format!("{}.do[{}].create.as", at, i);
            match name.as_str() {
                Some(n) if !n.is_empty() && n.chars().next().is_some_and(|ch| ch.is_ascii_lowercase() || ch == '_') && n.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_') => {
                    let clash = edef.pointer(&format!("/fields/{}", n)).is_some() || edef.pointer(&format!("/computed/{}", n)).is_some() || META.contains(&n) || matches!(n, "user" | "null" | "true" | "false") || src.lets.iter().any(|(l, _)| l == n);
                    if clash {
                        errs.push(format!("{}: `{}` is already a name on {} (a field or a word of the language); choose another", nat, n, ename));
                    } else if src.names.iter().any(|(x, _)| x == n) {
                        errs.push(format!("{}: `{}` names an earlier step's record already", nat, n));
                    } else {
                        src.names.push((n.to_string(), a.pointer("/create/entity").and_then(|e| e.as_str()).unwrap_or("").to_string()));
                    }
                }
                _ => errs.push(format!("{}: a name in lower-case letters, digits and '_', e.g. `as: lead`", nat)),
            }
        }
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

/// Does this action (or one inside its for_each) send a notification?
fn sends(a: &Value) -> bool {
    a.get("notify").is_some() || a.pointer("/for_each/do").and_then(|d| d.as_array()).is_some_and(|d| d.iter().any(sends))
}

fn no_finds_with_notify(at: &str, src: &str, notifies: bool) -> Vec<String> {
    let uses = keelson_expr::parse(src).map(|e| !keelson_expr::finds(&e).is_empty()).unwrap_or(false);
    if notifies && uses {
        return vec![format!("{}: find() and count() cannot decide an automation that sends notifications (who may be told is worked out from what its conditions read on the record); put the notification in an automation of its own", at)];
    }
    vec![]
}

/// A step's own `if`: an expression on the record that fired, as the actions
/// before it left it; the step is made only when it is true.
fn check_step_if(src: &Source, at: &str, cond: &Value, a: &Value, notifies: bool) -> Vec<String> {
    let Some(cond) = cond.as_str() else { return vec![format!("{}: must be an expression in quotes, e.g. \"customer == null\"", at)] };
    let mut errs = expr_errors_with(src.c, at, src.ename, src.edef, cond, &src.also(), true);
    errs.extend(named_errors(src, at, cond));
    errs.extend(no_finds_with_notify(at, cond, notifies && sends(a)));
    if errs.is_empty() {
        errs.extend(if_leaks(src, at, "if", cond, std::slice::from_ref(a)));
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
    /// May its expressions use `find` and `count`? On the record that fired, not inside a for_each.
    finds: bool,
    /// The records earlier steps made and named (`create: { as }`), with their entities.
    names: Vec<(String, String)>,
    /// Fields of the record that fired the automation may copy, and branch on,
    /// although some readers of what it writes cannot read them (`shares`).
    shares: Vec<String>,
    /// The automation's named values (`let`), in order, with their expressions.
    lets: Vec<(String, String)>,
    /// In a peer filter, `trigger.field` reads a different record.
    peer_where: bool,
}

/// `let: { name: expression }`: names in lower case that hide nothing, each
/// expression checked with the names before it.
fn check_lets(c: &Value, at: &str, ename: &str, edef: &Value, def: &Value, notifies: bool, errs: &mut Vec<String>) -> Vec<(String, String)> {
    let Some(v) = def.get("let") else { return vec![] };
    let Some(map) = v.as_object() else {
        errs.push(format!("{}.let: a map of name: expression, e.g. {{ email: \"lower(trim(sender))\" }}", at));
        return vec![];
    };
    if notifies {
        errs.push(format!("{}.let: named values cannot be used in an automation that sends notifications (who may be told is worked out from the fields its conditions read); put the notification in an automation of its own", at));
    }
    let mut out: Vec<(String, String)> = vec![];
    for (n, e) in map {
        let nat = format!("{}.let.{}", at, n);
        let ok_name = n.chars().next().is_some_and(|ch| ch.is_ascii_lowercase() || ch == '_') && n.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_');
        let builtin = META.contains(&n.as_str()) || matches!(n.as_str(), "user" | "null" | "true" | "false" | "in") || keelson_expr::FUNCTIONS.contains(&n.as_str()) || keelson_expr::LOOKUPS.contains(&n.as_str());
        let as_name = def.get("do").and_then(|d| d.as_array()).into_iter().flatten().any(|a| a.pointer("/create/as").and_then(|x| x.as_str()) == Some(n.as_str()));
        if !ok_name {
            errs.push(format!("{}: a name in lower-case letters, digits and '_'", nat));
        } else if edef.pointer(&format!("/fields/{}", n)).is_some() || edef.pointer(&format!("/computed/{}", n)).is_some() {
            errs.push(format!("{}: `{}` is a field of {}; a named value may not hide it", nat, n, ename));
        } else if builtin {
            errs.push(format!("{}: `{}` is a word of the language; choose another name", nat, n));
        } else if as_name {
            errs.push(format!("{}: `{}` names a record a step makes (`as:`); choose another name", nat, n));
        }
        let Some(src) = e.as_str() else {
            errs.push(format!("{}: must be an expression in quotes", nat));
            continue;
        };
        let also: Vec<&str> = META.iter().copied().chain(out.iter().map(|(x, _)| x.as_str())).collect();
        errs.extend(expr_errors_with(c, &nat, ename, edef, src, &also, true));
        out.push((n.clone(), src.to_string()));
    }
    out
}

/// The fields of the record that fired that an automation's own expressions
/// read themselves (not through a link): its `if`, and each top-level step's
/// `if` and values.
pub(crate) fn reads(def: &Value) -> Vec<String> {
    let mut srcs: Vec<&str> = def.get("if").and_then(|i| i.as_str()).into_iter().collect();
    srcs.extend(def.get("let").and_then(|l| l.as_object()).into_iter().flatten().filter_map(|(_, v)| v.as_str()));
    for a in def.get("do").and_then(|d| d.as_array()).into_iter().flatten() {
        srcs.extend(a.get("if").and_then(|i| i.as_str()));
        for p in ["/update/set", "/create/data"] {
            srcs.extend(a.pointer(p).and_then(|m| m.as_object()).into_iter().flatten().filter_map(|(_, v)| v.as_str()));
        }
    }
    let mut out: Vec<String> = vec![];
    for src in srcs {
        let Ok(ast) = keelson_expr::parse(src) else { continue };
        for p in keelson_expr::paths(&ast).into_iter().filter(|p| p.len() == 1) {
            if !out.contains(&p[0]) {
                out.push(p[0].clone());
            }
        }
    }
    out
}

/// `shares: [body, sender_name]`: fields of the entity that fired, each one
/// the automation reads.
fn check_shares(at: &str, ename: &str, edef: &Value, def: &Value, errs: &mut Vec<String>) -> Vec<String> {
    let Some(v) = def.get("shares") else { return vec![] };
    let Some(list) = v.as_array().filter(|l| !l.is_empty() && l.iter().all(Value::is_string)) else {
        errs.push(format!("{}.shares: a list of fields of {} this automation may share, e.g. [body]", at, ename));
        return vec![];
    };
    let mut read = reads(def);
    for fe in def.get("do").and_then(Value::as_array).into_iter().flatten().filter_map(|a| a.get("for_each")) {
        let Some(same) = fe.get("same").and_then(Value::as_array) else { continue };
        read.extend(same.iter().filter_map(Value::as_str).map(String::from));
        if let Some(ast) = fe.get("where").and_then(Value::as_str).and_then(|w| keelson_expr::parse(w).ok()) {
            read.extend(keelson_expr::paths(&ast).into_iter().filter_map(|p| match p.as_slice() {
                [trigger, field] if trigger == "trigger" => Some(field.clone()),
                _ => None,
            }));
        }
    }
    let mut out = vec![];
    for f in list.iter().filter_map(|f| f.as_str()) {
        if edef.pointer(&format!("/fields/{}", f)).is_none() && edef.pointer(&format!("/computed/{}", f)).is_none() {
            errs.push(format!("{}.shares: `{}` is not a field of {}", at, f, ename));
        } else if !read.iter().any(|r| r == f) {
            errs.push(format!("{}.shares: the automation does not read `{}`, so there is nothing to share; leave it out", at, f));
        } else {
            out.push(f.to_string());
        }
    }
    out
}

impl Source<'_> {
    /// The names its expressions may use besides the record's fields.
    fn also(&self) -> Vec<&str> {
        META.iter().copied().chain(self.names.iter().map(|(n, _)| n.as_str())).chain(self.lets.iter().map(|(n, _)| n.as_str())).collect()
    }

    /// `expr`, and the `let` expressions it reads (and those they read): a
    /// named value counts as the fields it was worked out from.
    fn expanded(&self, expr: &str) -> Vec<String> {
        let mut out = vec![expr.to_string()];
        let mut i = 0;
        while i < out.len() {
            if let Ok(ast) = keelson_expr::parse(&out[i]) {
                for p in keelson_expr::paths(&ast) {
                    if let Some((_, src)) = self.lets.iter().find(|(n, _)| *n == p[0]) {
                        if !out.contains(src) {
                            out.push(src.clone());
                        }
                    }
                }
            }
            i += 1;
        }
        out
    }
}

/// `lead.field`, for a record an earlier step made: one field of its entity.
fn named_errors(src: &Source, at: &str, expr: &str) -> Vec<String> {
    let Ok(ast) = keelson_expr::parse(expr) else { return vec![] };
    let mut errs = vec![];
    for p in keelson_expr::paths(&ast) {
        let Some((_, ent)) = src.names.iter().find(|(n, _)| *n == p[0]) else { continue };
        let Some(tdef) = entity(src.c, ent) else { continue };
        let ok = p.len() == 2 && (META.contains(&p[1].as_str()) || tdef.pointer(&format!("/fields/{}", p[1])).is_some() || tdef.pointer(&format!("/computed/{}", p[1])).is_some());
        if !ok {
            errs.push(format!("{}: `{}` reads the {} an earlier step made; give one of its fields, e.g. `{}.id`", at, p.join("."), ent, p[0]));
        }
    }
    errs
}

fn check_action(src: &Source, at: &str, a: &Value) -> Vec<String> {
    let Some(o) = a.as_object() else { return vec![format!("{}: an action is a map: update, move, create, notify or for_each", at)] };
    let kinds: Vec<&str> = ["update", "move", "create", "notify", "for_each"].into_iter().filter(|k| o.contains_key(*k)).collect();
    // a step's own `if` is checked with the automation (`check_step_if`); not inside a for_each
    let allowed: &[&str] = if src.finds { &["update", "move", "create", "notify", "for_each", "record", "if"] } else { &["update", "move", "create", "notify", "for_each", "record"] };
    let extra: Vec<&String> = o.keys().filter(|k| !allowed.contains(&k.as_str())).collect();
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
    let child = Source { c: src.c, ename, edef, finds: false, names: vec![], shares: vec![], lets: vec![], peer_where: false };
    if let Some(same) = fe.get("same") {
        if fe.get("via").is_some() || fe.get("from").is_some() {
            return Err(format!("{}.same: use `same` or `via`/`from`, not both", at));
        }
        if ename != src.ename {
            return Err(format!("{}.entity: `same` must use {} (the entity the automation runs on)", at, src.ename));
        }
        if edef.pointer("/fields/trigger").is_some() || edef.pointer("/computed/trigger").is_some()
            || src.lets.iter().any(|(name, _)| name == "trigger")
            || src.names.iter().any(|(name, _)| name == "trigger")
        {
            return Err(format!("{}.same: `trigger` is already a field, lookup or named value; peer `where` reserves this name", at));
        }
        let Some(fields) = same.as_array().filter(|a| !a.is_empty()) else {
            return Err(format!("{}.same: give a non-empty list of stored fields", at));
        };
        let mut seen = std::collections::BTreeSet::new();
        for field in fields {
            let Some(name) = field.as_str() else { return Err(format!("{}.same: each entry must be a stored field name", at)) };
            let kind = edef.get("fields").and_then(|f| f.get(name)).and_then(|f| f.get("type")).and_then(Value::as_str);
            match kind {
                None => return Err(format!("{}.same: `{}` is not a stored field of {}", at, name, ename)),
                Some("file") => return Err(format!("{}.same: `{}` is a file field and cannot be compared", at, name)),
                _ => {}
            }
            if !seen.insert(name) {
                return Err(format!("{}.same: `{}` is listed more than once", at, name));
            }
        }
        return Ok(child);
    }
    // where the walk starts: the record that fired, or (`from`) the record one of its links points at
    let start = match fe.get("from") {
        None => src.ename,
        Some(f) => {
            let f = f.as_str().unwrap_or("");
            match crate::lookups::ref_target(src.edef, f) {
                Some(t) => t,
                None => return Err(format!("{}.from: `{}` must be a ref field of {} (the for_each starts at the record it points at)", at, f, src.ename)),
            }
        }
    };
    let via = fe.get("via").and_then(|v| v.as_str()).unwrap_or("");
    let path: Vec<&str> = via.split('.').collect();
    if path.len() > MAX_VIA_LINKS {
        return Err(format!("{}.via: `{}` goes through {} links; a for_each follows at most {}", at, via, path.len(), MAX_VIA_LINKS));
    }
    // each step a ref field, the last one pointing at where the walk starts
    let mut def = edef;
    let mut on = ename;
    for (i, step) in path.iter().enumerate() {
        let target = crate::lookups::ref_target(def, step);
        let last = i + 1 == path.len();
        match (target, last) {
            (Some(t), true) if t == start => {}
            (Some(t), false) => match entity(src.c, t) {
                Some(d) => {
                    def = d;
                    on = t;
                }
                None => return Err(format!("{}.via: `{}` points at `{}`, which is not an entity", at, step, t)),
            },
            _ => {
                let what = if fe.get("from").is_some() { format!("{} (the record `from` points at)", start) } else { format!("{} (the record the automation runs on)", start) };
                return Err(format!("{}.via: `{}` must be a ref field of {} that points at {}", at, step, on, what));
            }
        }
    }
    Ok(child)
}

/// The most links a `for_each`'s `via` follows (`bin.zone`: a stock record's bin's zone).
const MAX_VIA_LINKS: usize = 2;

/// Does a `for_each` reach its records other than by a ref straight back to the
/// record that fired (`from`, or a `via` through another record)? Then nothing on
/// those records links back to it.
fn reaches_indirectly(fe: &Value) -> bool {
    fe.get("from").is_some() || fe.get("via").and_then(Value::as_str).is_some_and(|v| v.contains('.'))
}

/// `for_each: { entity, via, where, do }`: the linked records, and actions
/// (update, move, notify) that change or tell about each of them.
fn check_for_each(src: &Source, at: &str, fe: &Value) -> Vec<String> {
    let Some(o) = fe.as_object() else { return vec![format!("{}: give entity, via or same, and do", at)] };
    let mut errs: Vec<String> = o.keys().filter(|k| !["entity", "via", "from", "same", "where", "do"].contains(&k.as_str())).map(|k| format!("{}: `{}` is not part of a for_each (use entity, via, from, same, where and do)", at, k)).collect();
    let indirect = reaches_indirectly(fe);
    let mut child = match for_each_source(src, at, fe) {
        Ok(s) => s,
        Err(e) => {
            errs.push(e);
            return errs;
        }
    };
    match o.get("where") {
        None => {}
        Some(Value::String(w)) => {
            let wat = format!("{}.where", at);
            let peer = o.contains_key("same");
            let mut also = META.to_vec();
            if peer {
                also.push("trigger");
                if let Ok(ast) = keelson_expr::parse(w) {
                    for p in keelson_expr::paths(&ast).iter().filter(|p| p[0] == "trigger") {
                        if p.len() != 2 || child.edef.get("fields").and_then(|f| f.get(&p[1])).is_none() {
                            errs.push(format!("{}: `{}` must be trigger.<stored field> of {}", wat, p.join("."), child.ename));
                        }
                    }
                }
            }
            errs.extend(expr_errors(src.c, &wat, child.ename, child.edef, w, &also));
        }
        Some(_) => errs.push(format!("{}.where: must be an expression in quotes, on the {}, e.g. \"status == 'DRAFT'\"", at, child.ename)),
    }
    let actions = match o.get("do") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => {
            errs.push(format!("{}.do: list at least one action (update, move, create or notify) for each {}", at, child.ename));
            return errs;
        }
    };
    for (i, a) in actions.iter().enumerate() {
        let aat = format!("{}.do[{}]", at, i);
        if a.get("if").is_some() {
            errs.push(format!("{}.if: a step `if` is not available inside a for_each; the for_each's `where` picks the records", aat));
            continue;
        }
        let kinds: Vec<&str> = a.as_object().map(|m| m.keys().map(|k| k.as_str()).collect()).unwrap_or_default();
        match kinds.as_slice() {
            ["notify"] if indirect => errs.push(format!("{}: a for_each that starts `from` a link, or follows `via` through another record, cannot notify (who may be told is worked out through the link back to the record that fired)", aat)),
            ["update"] | ["move"] | ["notify"] => {
                if a.pointer("/update/record").is_some() {
                    errs.push(format!("{}.update.record: an action in a for_each changes the {} itself", aat, child.ename));
                    continue;
                }
                errs.extend(check_action(&child, &aat, a));
            }
            ["create"] => errs.extend(check_line_create(src, &child, &format!("{}.create", aat), &a["create"])),
            ["for_each"] => errs.push(format!("{}: a for_each cannot hold another for_each", aat)),
            _ => errs.push(format!("{}: each action of a for_each is exactly one of update, move, create or notify (on the {})", aat, child.ename)),
        }
    }
    // `where` decides which records the actions reach: what they write tells its readers what it read
    child.peer_where = o.contains_key("same");
    if child.peer_where {
        child.shares.clone_from(&src.shares);
    }
    if let (Some(cond), true) = (o.get("where").and_then(|w| w.as_str()), errs.is_empty()) {
        errs.extend(if_leaks(&child, &format!("{}.where", at), "where", cond, actions));
    }
    if let Some(same) = o.get("same").and_then(Value::as_array) {
        let sat = format!("{}.same", at);
        for f in same.iter().filter_map(Value::as_str) {
            errs.extend(if_leaks(&child, &sat, "same", &format!("trigger.{}", f), actions));
            errs.extend(if_leaks(&child, &sat, "same", f, actions));
        }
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
        Some(set) => {
            // a connector's fields are written by the connector alone
            let fed: Vec<String> = crate::connectors::from_fields(tdef).into_iter().filter(|(f, _, _)| set.contains_key(*f)).map(|(f, _, fact)| format!("{}.set.{}: {}.{} comes from the connector `{}`; an automation cannot set it", at, f, tname, f, crate::connectors::from_connector(tdef, fact).unwrap_or("?"))).collect();
            if !fed.is_empty() {
                return fed;
            }
            values(src, &format!("{}.set", at), tname, tdef, set, same)
        }
        None => vec![format!("{}.set: a map of field: value", at)],
    }
}

/// A `create` inside a `for_each`: one new record for each record reached, its
/// values worked out on that record (`child`), and `link` (optional) a ref field
/// of the new record set to the record that fired (`src`): a line of it.
fn check_line_create(src: &Source, child: &Source, at: &str, cr: &Value) -> Vec<String> {
    let Some(o) = cr.as_object() else { return vec![format!("{}: give entity, link and data", at)] };
    if o.contains_key("as") {
        return vec![format!("{}.as: a record made inside a for_each cannot be named; each record reached makes its own", at)];
    }
    let tname = o.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let mut errs = vec![];
    if let (Some(link), Some(tdef)) = (o.get("link"), entity(src.c, tname)) {
        let l = link.as_str().unwrap_or("");
        if crate::lookups::ref_target(tdef, l) != Some(src.ename) {
            errs.push(format!("{}.link: `{}` must be a ref field of {} that points at {} (it is set to the record the automation runs on)", at, l, tname, src.ename));
        } else if o.get("data").and_then(|d| d.get(l)).is_some() {
            errs.push(format!("{}.data.{}: `link` sets it; leave it out of data", at, l));
        }
    }
    let mut rest = o.clone();
    rest.remove("link");
    errs.extend(check_create(child, at, &Value::Object(rest)));
    errs
}

fn check_create(src: &Source, at: &str, cr: &Value) -> Vec<String> {
    let tname = cr.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let Some(tdef) = entity(src.c, tname) else { return vec![format!("{}.entity: `{}` is not an entity", at, tname)] };
    if let Some(c) = crate::connectors::source_of(tdef) {
        return vec![format!("{}.entity: {} records come from the connector `{}`; an automation cannot create them", at, tname, c)];
    }
    if let Some(k) = cr.as_object().and_then(|o| o.keys().find(|k| *k != "entity" && *k != "data" && *k != "as")) {
        return vec![format!("{}: `{}` is not part of a create (use entity, data and as)", at, k)];
    }
    let mut errs = vec![];
    // filled with the person creating it: an automation is not one, so the create must say what goes there (a value, or null)
    let given = |f: &str| cr.pointer(&format!("/data/{}", f)).is_some();
    for (f, d) in tdef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if d.get("default").and_then(|x| x.as_str()) == Some("current_user") && !given(f) {
            errs.push(format!("{}: {}.{} is filled with the person creating the record, and an automation is not a person; set it in `data` (for example `{}: \"null\"` to leave it empty)", at, tname, f, f));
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
            .filter(|(_, v)| matches!(v.as_str(), Some("current_user" | "current_owner")))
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
        // a create may say what goes in a field filled with the person creating it (see check_create)
        let creating_person = matches!(rel, Relation::Unrelated) && tdef.pointer(&format!("/fields/{}/default", f)).and_then(|d| d.as_str()) == Some("current_user");
        if let Some(e) = field_error(tname, tdef, f).filter(|_| !creating_person) {
            errs.push(format!("{}: {}", fat, e));
            continue;
        }
        let Some(expr) = v.as_str() else {
            errs.push(format!("{}: a value is an expression in quotes, e.g. \"'Open'\" or \"amount * 2\"", fat));
            continue;
        };
        let mut found = expr_errors_with(src.c, &fat, src.ename, src.edef, expr, &src.also(), src.finds);
        found.extend(named_errors(src, &fat, expr));
        if !found.is_empty() {
            errs.extend(found);
            continue;
        }
        errs.extend(leaks(src, &fat, tname, tdef, f, expr, rel.clone()));
        for (what, role) in found_leaks(src, tdef, f, expr) {
            errs.push(format!("{}: it stores {}, which {} cannot read, in {}.{}, which they can read; limit who can read `{}`", fat, what, role, tname, f, f));
        }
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
        .map(|(p, role)| access::copy_leak_message(at, &p, src.ename, tname, f, &role, "automation"))
        .collect()
}

/// Each value `expr` reads on the record that fired that some reader of `f`
/// of `tdef` (the same record, or another) could not read there, with a role
/// that shows it.
fn leaked(src: &Source, tdef: &Value, f: &str, expr: &str, rel: Relation) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for e in src.expanded(expr) {
        for x in leaked_one(src, tdef, f, &e, rel.clone()) {
            if !out.contains(&x) {
                out.push(x);
            }
        }
    }
    out
}

fn leaked_one(src: &Source, tdef: &Value, f: &str, expr: &str, rel: Relation) -> Vec<(String, String)> {
    let Ok(ast) = keelson_expr::parse(expr) else { return vec![] };
    let mut out = vec![];
    // a record an earlier step made (`lead.id`): its values came from this automation's own expressions, checked where it was made
    // and a field the automation `shares`: the contract says it may show it
    // (the field itself only: not what is read through it, `customer.name`)
    let named = |p: &Vec<String>| src.names.iter().any(|(n, _)| *n == p[0]) || (!src.peer_where && p.len() == 1 && src.shares.contains(&p[0])) || src.lets.iter().any(|(n, _)| *n == p[0]);
    for p in keelson_expr::paths(&ast).iter().filter(|p| !META.contains(&p[0].as_str()) && !matches!(p[0].as_str(), "null" | "true" | "false") && !named(p)) {
        let who = if src.peer_where && p[0] == "trigger" {
            if p.len() == 2 && src.shares.contains(&p[1]) {
                continue;
            }
            access::copy_leak(src.c, tdef, f, src.edef, &p[1..])
        } else {
            match &rel {
                Relation::Same => access::lookup_leak(src.c, tdef, f, p),
                Relation::Source(link) => access::linked_copy_leak(src.c, tdef, f, src.edef, p, link, true),
                Relation::Destination(link) => access::linked_copy_leak(src.c, tdef, f, src.edef, p, link, false),
                Relation::Unrelated => access::copy_leak(src.c, tdef, f, src.edef, p),
            }
        };
        if let Some(role) = who {
            out.push((p.join("."), role));
        }
    }
    out
}

/// Each value a `find` or `count` in `expr` reads on the records it finds
/// that some reader of `f` of `tdef` could never read there, with a role that
/// shows it (`access::find_leak`).
fn found_leaks(src: &Source, tdef: &Value, f: &str, expr: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    let asts: Vec<_> = src.expanded(expr).iter().filter_map(|e| keelson_expr::parse(e).ok()).collect();
    let all: Vec<_> = asts.iter().flat_map(keelson_expr::finds).collect();
    // what `first` orders by and tests: which record it gives tells how they compare
    let firsts: Vec<_> = asts.iter().flat_map(keelson_expr::firsts).collect();
    for (func, ent, field, pick) in all {
        let Some(fdef) = entity(src.c, &ent) else { continue };
        // what it matched on, and what it gives: a field, or (the one record's id) only that it exists
        let mut read = vec![field.clone()];
        read.extend(pick.filter(|p| p != "id" && p != &field));
        for (_, by, cond) in firsts.iter().filter(|(e, _, _)| func == "first" && *e == ent) {
            read.push(by.clone());
            if let Ok(w) = keelson_expr::parse(cond) {
                read.extend(keelson_expr::references(&w).0);
            }
        }
        read.sort();
        read.dedup();
        read.retain(|f| f != "id");
        for p in read {
            if let Some(role) = crate::access::find_leak(src.c, tdef, f, fdef, std::slice::from_ref(&p)) {
                let what = format!("`{}.{}` (through {}())", ent, p, func);
                if !out.iter().any(|(w, _)| *w == what) {
                    out.push((what, role));
                }
            }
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
                Relation::Same if fe.get("same").is_none() && !reaches_indirectly(fe) => Relation::Destination(fe.get("via").and_then(Value::as_str).unwrap_or("").to_string()),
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
            for (p, role) in found_leaks(src, tdef, &f, cond) {
                let shown = if f == "id" { format!("a new {}", tname) } else { format!("{}.{}", tname, f) };
                let e = format!("{}: the `{}` reads {}, which {} cannot read, but they can read {} that this automation writes only when it holds, so it would tell them; leave it out of the `{}` or limit who can read {}", at, what, p, role, shown, what, shown);
                if !errs.contains(&e) {
                    errs.push(e);
                }
            }
        }
    }
    errs
}
