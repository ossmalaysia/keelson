//! Starting a record from another one: an entity's `create_from:` buttons. A
//! button opens a new record of another entity with values worked out from the
//! record on screen (an invoice's "Record payment" fills the payment's customer,
//! currency and amount), optionally with one line of it filled too (the
//! payment's allocation to that invoice). Nothing is written here: the answer is
//! the filled-in values and the batch that saves them, which the caller may
//! change and then sends to `POST /api/v1/batch` as themselves, through every
//! ordinary check. So a button can never let anyone write what they could not
//! write by hand; it only saves typing.
use crate::*;

const KEYS: [&str; 5] = ["title", "when", "create", "fill", "line"];
const LINE_KEYS: [&str; 3] = ["entity", "fill", "copy"];
/// Names a batch operation's result: `$new.id`, `$new.amount`.
const REF: &str = "new";

fn valid_name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_lowercase) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The buttons of an entity, in contract order.
pub fn buttons(edef: &Value) -> impl Iterator<Item = (&String, &Value)> {
    edef.get("create_from").and_then(Value::as_object).into_iter().flatten()
}

fn entity<'a>(c: &'a Value, name: &str) -> Option<&'a Value> {
    c["entities"].get(name)
}

/// A field a record of `edef` may be given when it is created: a stored field
/// that is not the lifecycle stage and not numbered (both are the server's).
fn settable(edef: &Value, f: &str) -> bool {
    let Some(d) = edef["fields"].get(f) else { return false };
    d.get("numbering").is_none() && edef.pointer("/lifecycle/field").and_then(Value::as_str) != Some(f)
}

/// The line's `part_of` link to the record the button creates: exactly one.
fn link_field<'a>(line: &'a Value, target: &str) -> Result<&'a str, String> {
    let links: Vec<&str> = line["fields"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, d)| d["type"] == "ref" && d["entity"] == target && d["part_of"] == true)
        .map(|(k, _)| k.as_str())
        .collect();
    match links[..] {
        [one] => Ok(one),
        [] => Err(format!("has no `part_of: true` link to {target}")),
        _ => Err(format!("has more than one `part_of` link to {target}")),
    }
}

fn exprs(map: &Value) -> impl Iterator<Item = (&String, &str)> {
    map.as_object().into_iter().flatten().map(|(k, v)| (k, v.as_str().unwrap_or("")))
}

/// Everything wrong with the `create_from:` buttons of every entity.
pub fn check(c: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in c["entities"].as_object().into_iter().flatten() {
        let Some(all) = edef.get("create_from") else { continue };
        let Some(all) = all.as_object() else {
            errs.push(format!("{ename}.create_from: must be a map of buttons"));
            continue;
        };
        for (name, b) in all {
            let at = format!("{ename}.create_from.{name}");
            if !valid_name(name) {
                errs.push(format!("{at}: a button name must match [a-z][a-z0-9_]*"));
            }
            let Some(o) = b.as_object() else {
                errs.push(format!("{at}: must be a map {{title, create, fill}}"));
                continue;
            };
            for k in o.keys().filter(|k| !KEYS.contains(&k.as_str())) {
                errs.push(format!("{at}: unknown key `{k}` (use {})", KEYS.join(", ")));
            }
            if b.get("title").is_some_and(|t| !t.is_string()) {
                errs.push(format!("{at}.title: must be text"));
            }
            match b.get("when") {
                None => {}
                Some(Value::String(s)) => {
                    if let Err(e) = keelson_expr::parse(s) {
                        errs.push(format!("{at}.when: {}", e.0));
                    }
                }
                Some(_) => errs.push(format!("{at}.when: must be an expression in quotes")),
            }
            let Some(tname) = b["create"].as_str() else {
                errs.push(format!("{at}.create: name the entity the button creates"));
                continue;
            };
            let Some(target) = entity(c, tname) else {
                errs.push(format!("{at}.create: `{tname}` is not an entity"));
                continue;
            };
            errs.extend(check_fill(&format!("{at}.fill"), b.get("fill"), tname, target));
            let Some(line) = b.get("line") else { continue };
            let Some(lo) = line.as_object() else {
                errs.push(format!("{at}.line: must be a map {{entity, fill, copy}}"));
                continue;
            };
            for k in lo.keys().filter(|k| !LINE_KEYS.contains(&k.as_str())) {
                errs.push(format!("{at}.line: unknown key `{k}` (use {})", LINE_KEYS.join(", ")));
            }
            let Some(lname) = line["entity"].as_str() else {
                errs.push(format!("{at}.line.entity: name the entity of the line"));
                continue;
            };
            let Some(ldef) = entity(c, lname) else {
                errs.push(format!("{at}.line.entity: `{lname}` is not an entity"));
                continue;
            };
            let link = match link_field(ldef, tname) {
                Ok(l) => l,
                Err(e) => {
                    errs.push(format!("{at}.line.entity: {lname} {e}"));
                    continue;
                }
            };
            errs.extend(check_fill(&format!("{at}.line.fill"), line.get("fill"), lname, ldef));
            match line.get("copy") {
                None => {}
                Some(Value::Object(m)) => {
                    for (k, v) in m {
                        if !settable(ldef, k) {
                            errs.push(format!("{at}.line.copy: `{k}` is not a field of {lname} that can be given on creating it"));
                        }
                        match v.as_str() {
                            Some(f) if target["fields"].get(f).is_some() => {}
                            _ => errs.push(format!("{at}.line.copy.{k}: must name a stored field of {tname} (the new record's value is copied)")),
                        }
                        if line["fill"].get(k).is_some() {
                            errs.push(format!("{at}.line: `{k}` is both filled and copied"));
                        }
                    }
                }
                Some(_) => errs.push(format!("{at}.line.copy: must be a map of {lname} field: {tname} field")),
            }
            for m in [line.get("fill"), line.get("copy")].into_iter().flatten() {
                if m.get(link).is_some() {
                    errs.push(format!("{at}.line: `{link}` links the line to the new {tname} by itself: leave it out"));
                }
            }
        }
    }
    errs
}

fn check_fill(at: &str, fill: Option<&Value>, tname: &str, target: &Value) -> Vec<String> {
    let mut errs = vec![];
    match fill {
        None => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                if !settable(target, k) {
                    errs.push(format!("{at}: `{k}` is not a field of {tname} that can be given on creating it"));
                }
                match v.as_str() {
                    Some(s) => {
                        if let Err(e) = keelson_expr::parse(s) {
                            errs.push(format!("{at}.{k}: {}", e.0));
                        }
                    }
                    None => errs.push(format!("{at}.{k}: must be an expression in quotes")),
                }
            }
        }
        Some(_) => errs.push(format!("{at}: must be a map of field: expression")),
    }
    errs
}

/// May this person use the button? Only when they may ever create the record
/// (and its line), may give every field it fills, and may read every value its
/// expressions read on the record they start from (a value worked out from a
/// field hidden from them would give it away).
pub(crate) fn visible(c: &Value, actor: &Actor, edef: &Value, b: &Value) -> bool {
    let Some(target) = b["create"].as_str().and_then(|t| entity(c, t)) else { return false };
    if !access::may_ever(c, target, actor, "create") {
        return false;
    }
    let mut srcs: Vec<&str> = b["when"].as_str().into_iter().collect();
    srcs.extend(exprs(&b["fill"]).map(|(_, s)| s));
    let blocked = access::unwritable(c, target, actor);
    if exprs(&b["fill"]).any(|(k, _)| blocked.contains(k)) {
        return false;
    }
    if let Some(line) = b.get("line") {
        let Some(ldef) = line["entity"].as_str().and_then(|l| entity(c, l)) else { return false };
        if !access::may_ever(c, ldef, actor, "create") {
            return false;
        }
        let blocked = access::unwritable(c, ldef, actor);
        let link = b["create"].as_str().and_then(|t| link_field(ldef, t).ok()).unwrap_or("");
        let given = exprs(&line["fill"]).map(|(k, _)| k.as_str()).chain(line["copy"].as_object().into_iter().flatten().map(|(k, _)| k.as_str()));
        if given.chain([link]).any(|k| blocked.contains(k)) {
            return false;
        }
        srcs.extend(exprs(&line["fill"]).map(|(_, s)| s));
    }
    !srcs.into_iter().any(|s| reveals(c, edef, actor, s))
}

/// Does `src`, worked out on a record of `edef`, read anything this person may not see?
fn reveals(c: &Value, edef: &Value, actor: &Actor, src: &str) -> bool {
    let Ok(x) = keelson_expr::parse(src) else { return true };
    keelson_expr::paths(&x).iter().any(|p| match p.as_slice() {
        [] => false,
        [one] if matches!(one.as_str(), "id" | "created_at" | "updated_at" | "user") => false,
        [first, ..] if first == "user" => false,
        _ => access::lookup_hidden(c, edef, actor, p),
    })
}

/// The served contract (`/api/v1/meta`): buttons this person may not use are left out.
pub fn filter_entity(c: &Value, actor: &Actor, ename: &str, served: &mut Value) {
    let Some(edef) = entity(c, ename) else { return };
    let Some(all) = served.get_mut("create_from").and_then(Value::as_object_mut) else { return };
    all.retain(|_, b| visible(c, actor, edef, b));
    if all.is_empty() {
        if let Some(o) = served.as_object_mut() {
            o.remove("create_from");
        }
    }
}

/// What a screen needs beside the definition: each button's title.
pub fn annotate(served: &mut Value) {
    for (_, e) in served.get_mut("entities").and_then(Value::as_object_mut).into_iter().flatten() {
        for (name, b) in e.get_mut("create_from").and_then(Value::as_object_mut).into_iter().flatten() {
            if b.get("title").is_none() {
                b["title"] = json!(name);
            }
        }
    }
}

fn not_found(ent: &str, id: &str) -> ApiErr {
    (404, "not_found", format!("{ent} `{id}` not found"), None)
}

/// The record a button starts from, with its computed values and the links its
/// rules read, only when this person may read it (else 404, as `GET /records/{E}/{id}`).
fn source<'a>(db: &Connection, c: &'a Value, actor: &Actor, ent: &str, id: &str) -> Result<(&'a Value, Value), ApiErr> {
    let edef = entity(c, ent).ok_or((404, "unknown_entity", format!("unknown entity `{ent}`"), None))?;
    let mut rec = get_one(db, ent, id).map_err(|_| not_found(ent, id))?;
    if !access::can(db, c, edef, actor, "read", &rec) {
        return Err(not_found(ent, id));
    }
    work_out(&lookups::Loader::new(db, c), ent, edef, Some(id), &mut rec);
    Ok((edef, rec))
}

fn eval(db: &Connection, c: &Value, actor: &Actor, ent: &str, edef: &Value, rec: &Value, src: &str) -> Result<Value, ApiErr> {
    let mut r = rec.clone();
    lookups::Loader::new(db, c).attach_for(ent, edef, &mut r, 0, Some(src));
    let mut b = keelson_engine::bindings(edef, &r);
    b["user"] = access::user_binding(c, actor);
    keelson_expr::parse(src)
        .and_then(|e| keelson_expr::eval(&e, &b))
        .map_err(|e| (422, "expression_failed", format!("`{src}` could not be worked out: {}", e.0), None))
}

fn values(db: &Connection, c: &Value, actor: &Actor, ent: &str, edef: &Value, rec: &Value, fill: &Value) -> Result<Map<String, Value>, ApiErr> {
    let mut out = Map::new();
    for (k, src) in exprs(fill) {
        out.insert(k.clone(), eval(db, c, actor, ent, edef, rec, src)?);
    }
    Ok(out)
}

/// Does the button apply to this record now (`when`, exactly true)?
fn applies(db: &Connection, c: &Value, actor: &Actor, ent: &str, edef: &Value, rec: &Value, b: &Value) -> Result<bool, ApiErr> {
    match b["when"].as_str() {
        None => Ok(true),
        Some(src) => Ok(eval(db, c, actor, ent, edef, rec, src)? == Value::Bool(true)),
    }
}

/// One button worked out on the record: the values, the line and the batch that saves both.
fn filled(db: &Connection, c: &Value, actor: &Actor, ent: &str, id: &str, edef: &Value, rec: &Value, name: &str, b: &Value) -> Result<Value, ApiErr> {
    let tname = b["create"].as_str().unwrap_or("");
    let vals = values(db, c, actor, ent, edef, rec, &b["fill"])?;
    let mut ops = vec![json!({"method": "POST", "path": format!("/api/v1/records/{tname}"), "body": vals, "ref": REF})];
    let mut out = json!({"name": name, "title": b.get("title").cloned().unwrap_or(json!(name)), "from": {"entity": ent, "id": id}, "entity": tname, "values": vals});
    if let Some(line) = b.get("line") {
        let lname = line["entity"].as_str().unwrap_or("");
        let link = entity(c, lname).and_then(|l| link_field(l, tname).ok()).unwrap_or("");
        let lvals = values(db, c, actor, ent, edef, rec, &line["fill"])?;
        let copy = line.get("copy").cloned().unwrap_or(json!({}));
        let mut body = lvals.clone();
        body.insert(link.into(), json!(format!("${REF}.id")));
        for (k, f) in copy.as_object().into_iter().flatten() {
            body.insert(k.clone(), json!(format!("${REF}.{}", f.as_str().unwrap_or(""))));
        }
        ops.push(json!({"method": "POST", "path": format!("/api/v1/records/{lname}"), "body": body}));
        out["line"] = json!({"entity": lname, "link": link, "values": lvals, "copy": copy});
    }
    out["batch"] = json!({"operations": ops});
    Ok(out)
}

/// `GET /api/v1/records/{Entity}/{id}/create_from`: every button this person
/// may use that applies to the record now, each worked out.
pub fn run_all(db: &Connection, c: &Value, actor: &Actor, ent: &str, id: &str) -> Result<Value, ApiErr> {
    set_clock(c);
    let (edef, rec) = source(db, c, actor, ent, id)?;
    let mut out = vec![];
    for (name, b) in buttons(edef) {
        if visible(c, actor, edef, b) && applies(db, c, actor, ent, edef, &rec, b)? {
            out.push(filled(db, c, actor, ent, id, edef, &rec, name, b)?);
        }
    }
    Ok(json!({"entity": ent, "id": id, "buttons": out}))
}

/// `GET /api/v1/records/{Entity}/{id}/create_from/{name}`: one button worked
/// out; 404 when this person may not use it, 409 `not_available` when its
/// `when` does not hold for the record now.
pub fn run_one(db: &Connection, c: &Value, actor: &Actor, ent: &str, id: &str, name: &str) -> Result<Value, ApiErr> {
    set_clock(c);
    let (edef, rec) = source(db, c, actor, ent, id)?;
    let b = edef["create_from"].get(name).filter(|b| visible(c, actor, edef, b)).ok_or_else(|| (404, "not_found", format!("{ent} has no button `{name}` you may use"), None))?;
    if !applies(db, c, actor, ent, edef, &rec, b)? {
        let title = b["title"].as_str().unwrap_or(name);
        return Err((409, "not_available", format!("{title} does not apply to this {ent} now (`{}`)", b["when"].as_str().unwrap_or("")), None));
    }
    filled(db, c, actor, ent, id, edef, &rec, name, b)
}

/// Change review: buttons added, changed or removed, and which roles may use each.
pub fn review(old: &Value, new: &Value, roles: &[String]) -> Vec<Value> {
    let mut lines = vec![];
    let line = |kind: &str, text: String| json!({"kind": kind, "text": text});
    let empty = Map::new();
    for (ename, edef) in new["entities"].as_object().unwrap_or(&empty) {
        let before = old["entities"][ename]["create_from"].as_object();
        for (name, b) in buttons(edef) {
            let was = before.and_then(|o| o.get(name));
            if was == Some(b) {
                continue;
            }
            let (change, verb) = if was.is_some() { ("create_from_changed", "Change") } else { ("create_from_added", "Add") };
            let with = b["line"]["entity"].as_str().map(|l| format!(" with one {l}")).unwrap_or_default();
            lines.push(line(change, format!("{verb} button {name} on {ename} (starts a {}{with})", b["create"].as_str().unwrap_or("?"))));
            for role in roles {
                let actor = Actor { via: crate::auth::Via::Screen, client: None, owner: None, name: format!("{role}-user"), roles: vec![role.clone()], scope: Scope::Use, all_data: false, key: false };
                let gets = if visible(new, &actor, edef, b) { "the button" } else { "nothing (withheld)" };
                lines.push(line("access_changed", format!("Role {role} gets {gets} for button {name} on {ename}")));
            }
        }
        for name in before.into_iter().flatten().map(|(k, _)| k).filter(|k| edef["create_from"].get(*k).is_none()) {
            lines.push(line("create_from_removed", format!("Remove button {name} from {ename}")));
        }
    }
    lines
}
