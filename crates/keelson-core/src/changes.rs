//! Change management (spec §11, minimal): AI or a developer proposes a new
//! contract, the engine validates and reports impact, an owner approves, and
//! the contract is hot-swapped. Every applied contract is kept as a version.
//! Data is never dropped: removed entities/fields are hidden, not deleted.
use crate::{now, ApiErr};
use crate::auth::{Actor, Scope};
use crate::db::Db as Connection;
use crate::params;
use serde_json::{json, Value};

pub fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS _contract_versions (version INTEGER PRIMARY KEY AUTOINCREMENT, yaml TEXT NOT NULL, applied_at TEXT, applied_by TEXT, change_id TEXT, note TEXT);
         CREATE TABLE IF NOT EXISTS _changes (id TEXT PRIMARY KEY, status TEXT NOT NULL, summary TEXT, yaml TEXT NOT NULL, base_version INTEGER, report TEXT, created_by TEXT, surface TEXT, created_at TEXT, decided_by TEXT, decided_at TEXT, note TEXT);",
    )
    .map_err(|e| e.to_string())?;
    // the contract tests kept with each version and each proposed change (cases.rs): JSON lists
    for t in ["_contract_versions", "_changes"] {
        let _ = db.execute(&format!("ALTER TABLE {} ADD COLUMN cases TEXT", t), params![]);
    }
    Ok(())
}

/// The contract tests kept with the live version (none: empty).
pub fn current_cases(db: &Connection) -> Vec<Value> {
    db.query_row("SELECT cases FROM _contract_versions ORDER BY version DESC LIMIT 1", params![], |r| r.get::<_, Option<String>>(0))
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok())
        .unwrap_or_default()
}

/// Replaces the contract tests kept with the live version. A case is not
/// part of the contract's shape: saving one makes no new version.
pub fn set_cases(db: &Connection, cases: &[Value]) -> Result<(), ApiErr> {
    let v = current_version(db);
    if v == 0 {
        return Err((409, "no_contract", "there is no contract yet to keep tests with".into(), None));
    }
    db.execute("UPDATE _contract_versions SET cases = ?1 WHERE version = ?2", params![Value::Array(cases.to_vec()).to_string(), v]).map_err(crate::dberr)?;
    Ok(())
}

/// Cases from files beside the contract (`tests/*.yaml`): each replaces the
/// kept case of the same name; kept cases with other names stay.
pub fn merge_cases(db: &Connection, from_files: &[Value]) -> Result<(), ApiErr> {
    let mut kept = current_cases(db);
    for c in from_files {
        let name = c.get("name");
        match kept.iter_mut().find(|k| k.get("name") == name) {
            Some(k) => *k = c.clone(),
            None => kept.push(c.clone()),
        }
    }
    if kept != current_cases(db) {
        set_cases(db, &kept)?;
    }
    Ok(())
}

pub fn current_version(db: &Connection) -> i64 {
    db.query_row("SELECT COALESCE(MAX(version), 0) FROM _contract_versions", params![], |r| r.get(0)).unwrap_or(0)
}

pub fn current_yaml(db: &Connection) -> Option<String> {
    db.query_row("SELECT yaml FROM _contract_versions ORDER BY version DESC LIMIT 1", params![], |r| r.get(0)).ok()
}

pub fn record_version(db: &Connection, yaml: &str, by: &str, change_id: Option<&str>, note: &str) -> Result<i64, String> {
    let carried = current_cases(db);
    let v: i64 = db
        .query_row(
            "INSERT INTO _contract_versions (yaml, applied_at, applied_by, change_id, note) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING version",
            params![yaml, now(), by, change_id, note],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    // a new version keeps the tests of the one before (a change or rollback that brings its own replaces them after)
    if !carried.is_empty() {
        let _ = db.execute("UPDATE _contract_versions SET cases = ?1 WHERE version = ?2", params![Value::Array(carried).to_string(), v]);
    }
    Ok(v)
}

/// Startup: the contract file is the source of truth; record it if it differs
/// from the last version known to this database (e.g. edited in git).
pub fn sync_from_disk(db: &Connection, yaml: &str) -> Result<(), String> {
    if current_yaml(db).as_deref() != Some(yaml) {
        record_version(db, yaml, "disk", None, "loaded from contract file")?;
    }
    Ok(())
}

/// Parse YAML, check structure, and check that every expression parses.
///
/// The answer depends on the text alone, so the last few answers are kept:
/// the server opens the contract on every connector tick and settings read,
/// and a contract with many links takes seconds to check (2026-12-05: a
/// real app's server spent one CPU core re-checking an unchanged contract).
pub fn parse_and_check(yaml: &str) -> Result<Value, Vec<String>> {
    use std::sync::{Mutex, OnceLock};
    type Checked = Vec<(String, Result<Value, Vec<String>>)>;
    static KEPT: OnceLock<Mutex<Checked>> = OnceLock::new();
    const KEEP: usize = 4;
    let kept = KEPT.get_or_init(|| Mutex::new(vec![]));
    if let Some((_, answer)) = kept.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(t, _)| t == yaml) {
        return answer.clone();
    }
    let answer = parse_and_check_text(yaml);
    let mut list = kept.lock().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|(t, _)| t == yaml) {
        if list.len() >= KEEP { list.remove(0); }
        list.push((yaml.to_string(), answer.clone()));
    }
    answer
}

fn parse_and_check_text(yaml: &str) -> Result<Value, Vec<String>> {
    let mut c = serde_yaml::from_str::<Value>(yaml).map_err(|e| vec![format!("YAML parse error: {}", e)])?;
    // `compute:` beside a field is the short form for a sending field (`to:`) only; anywhere else it
    // would be ignored without a word, so it is refused
    let stray: Vec<String> = c.get("entities").and_then(Value::as_object).into_iter().flatten()
        .flat_map(|(e, d)| d.get("fields").and_then(Value::as_object).into_iter().flatten()
            .filter(|(_, f)| f.get("compute").is_some() && f.get("to").is_none())
            .map(move |(n, _)| format!("{}.{}: `compute:` is only for a field with `to:`; put it under `computed:` as `{{ type, expr }}`", e, n)))
        .collect();
    if !stray.is_empty() { return Err(stray); }
    for def in c.get_mut("entities").and_then(Value::as_object_mut).into_iter().flat_map(|e| e.values_mut()) {
        let Some(fields) = def.get_mut("fields").and_then(Value::as_object_mut) else { continue };
        let inline: Vec<_> = fields.iter().filter(|(_, d)| d.get("to").is_some() && d.get("compute").is_some()).map(|(n, _)| n.clone()).collect();
        for name in inline {
            let mut field = def["fields"].as_object_mut().and_then(|f| f.remove(&name)).unwrap();
            let expr = field.as_object_mut().and_then(|f| f.remove("compute")).unwrap();
            field["expr"] = expr;
            if def.get("computed").is_none() { def["computed"] = json!({}); }
            let Some(computed) = def["computed"].as_object_mut() else { return Err(vec!["computed must be a map".into()]) };
            if computed.insert(name.clone(), field).is_some() {
                return Err(vec![format!("{}: name clashes with a computed field", name)]);
            }
        }
    }
    let mut errs = crate::check_contract(&c);
    // a section named twice under `related:` would quietly keep only the last one
    if c["entities"].as_object().is_some_and(|e| e.values().any(|d| d.get("related").is_some())) {
        if let Err(e) = serde_yaml::from_str::<serde_yaml::Value>(yaml) {
            errs.extend(crate::related::named_twice(&c, &e.to_string()));
        }
    }
    errs.extend(crate::access::check(&c));
    errs.extend(crate::approvals::check(&c));
    errs.extend(crate::inbox::check(&c));
    errs.extend(crate::numbering::check(&c));
    errs.extend(crate::assets::check(&c));
    errs.extend(crate::documents::check(&c));
    errs.extend(crate::labels::check(&c));
    errs.extend(crate::display::check(&c));
    errs.extend(crate::connectors::check(&c));
    errs.extend(crate::pwa::check(&c));
    errs.extend(crate::automations::check(&c));
    if let Some(ents) = c.get("entities").and_then(|e| e.as_object()) {
        for (name, def) in ents {
            let mut exprs: Vec<(String, String)> = vec![];
            if let Some(m) = def.get("computed").and_then(|x| x.as_object()) {
                for (k, v) in m {
                    match (v.get("expr").and_then(|e| e.as_str()), v.get("rollup")) {
                        (Some(e), None) => exprs.push((format!("{}.computed.{}", name, k), e.to_string())),
                        (None, Some(r)) => {
                            // a rollup totals child records that point at this entity
                            let at = format!("{}.computed.{}.rollup", name, k);
                            let child = r.get("entity").and_then(|e| e.as_str()).unwrap_or("");
                            let via = r.get("via").and_then(|e| e.as_str()).unwrap_or("");
                            let op = r.get("op").and_then(|e| e.as_str()).unwrap_or("");
                            let field = r.get("field").and_then(|e| e.as_str()).unwrap_or("");
                            match ents.get(child) {
                                None => errs.push(format!("{}: `entity` must name an entity; `{}` is not one", at, child)),
                                Some(cd) => {
                                    let v = cd.get("fields").and_then(|f| f.get(via));
                                    if v.and_then(|v| v.get("type")).and_then(|t| t.as_str()) != Some("ref") || v.and_then(|v| v.get("entity")).and_then(|t| t.as_str()) != Some(name.as_str()) {
                                        errs.push(format!("{}: `via` must be a ref field on {} that points to {}", at, child, name));
                                    }
                                    let of_child = |f: &str| cd.get("fields").and_then(|x| x.get(f)).is_some() || cd.get("computed").and_then(|x| x.get(f)).is_some();
                                    if op != "count" && !of_child(field) {
                                        errs.push(format!("{}: `field` must be a field of {}; `{}` is not", at, child, field));
                                    }
                                    // `latest` / `earliest`: the child that comes last / first by `by`
                                    match (op, r.get("by")) {
                                        ("latest" | "earliest", None) => errs.push(format!("{}: `op: {}` needs `by`, the field of {} that orders the records (e.g. a date)", at, op, child)),
                                        ("latest" | "earliest", Some(b)) => match b.as_str() {
                                            Some(b) if of_child(b) => {}
                                            _ => errs.push(format!("{}: `by` must be a field of {}; `{}` is not", at, child, b.as_str().unwrap_or("?"))),
                                        },
                                        (_, Some(_)) => errs.push(format!("{}: `by` is only for `op: latest` or `op: earliest`", at)),
                                        _ => {}
                                    }
                                    errs.extend(rollup_where_errors(&c, &at, child, cd, r.get("where")));
                                }
                            }
                            if !["sum", "count", "min", "max", "avg", "latest", "earliest"].contains(&op) {
                                errs.push(format!("{}: `op` must be sum, count, min, max, avg, latest or earliest", at));
                            }
                        }
                        _ => errs.push(format!("{}.computed.{}: needs exactly one of `expr` or `rollup`", name, k)),
                    }
                    if def.get("fields").and_then(|f| f.get(k)).is_some() {
                        errs.push(format!("{}.computed.{}: name clashes with a field", name, k));
                    }
                    errs.extend(crate::stored_computed_errors(name, def, k, v));
                }
            }
            if let Some(a) = def.get("invariants").and_then(|x| x.as_array()) {
                for (i, v) in a.iter().enumerate() {
                    let id = v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string()).unwrap_or_else(|| i.to_string());
                    match v.get("expr").and_then(|e| e.as_str()) {
                        Some(e) => exprs.push((format!("{}.invariants.{}", name, id), e.to_string())),
                        None => errs.push(format!("{}.invariants.{}: missing `expr`", name, id)),
                    }
                }
            }
            if let Some(lc) = def.get("lifecycle").filter(|l| !l.is_null()) {
                let field = lc.get("field").and_then(|x| x.as_str()).unwrap_or("");
                if def.get("fields").and_then(|f| f.get(field)).is_none() {
                    errs.push(format!("{}.lifecycle: field `{}` is not a field of the entity", name, field));
                }
                if let Some(ts) = lc.get("transitions").and_then(|x| x.as_array()) {
                    for t in ts {
                        errs.extend(crate::move_creates::check(&c, &format!("{}.lifecycle.{}", name, t.get("name").and_then(|x| x.as_str()).unwrap_or("?")), name, def, t));
                        if let Some(g) = t.get("guard").and_then(|g| g.as_str()) {
                            let n = t.get("name").and_then(|x| x.as_str()).unwrap_or("?");
                            exprs.push((format!("{}.lifecycle.{}.guard", name, n), g.to_string()));
                        }
                    }
                }
            }
            // Everything an expression names must exist, so a typo is caught here
            // and not when someone tries to save a record.
            let known = |f: &str| def.get("fields").and_then(|x| x.get(f)).is_some() || def.get("computed").and_then(|x| x.get(f)).is_some() || f == "null" || f == "true" || f == "false";
            for (path, e) in exprs {
                match keelson_expr::parse(&e) {
                    Err(err) => errs.push(format!("{}: expression `{}` does not parse: {}", path, e, err.0)),
                    Ok(ast) => {
                        let (fields, calls) = keelson_expr::references(&ast);
                        // A guard also sees the caller through `user` (see approvals.rs).
                        let guard = path.contains(".lifecycle.") && path.ends_with(".guard");
                        for f in fields.iter().filter(|f| !known(f) && !(guard && f.as_str() == "user")) {
                            errs.push(format!("{}: `{}` is not a field of {}", path, f, name));
                        }
                        // `customer.credit_limit`: each step must be a link, and the last a field of where it leads
                        for p in keelson_expr::paths(&ast).iter().filter(|p| !(guard && p[0] == "user")) {
                            if let Some(e) = crate::lookups::check_path(&c, def, p) {
                                errs.push(format!("{}: {}", path, e));
                            }
                        }
                        for c in calls.iter().filter(|c| !keelson_expr::FUNCTIONS.contains(&c.as_str())) {
                            errs.push(format!("{}: unknown function `{}` (available: {})", path, c, keelson_expr::FUNCTIONS.join(", ")));
                        }
                    }
                }
            }
        }
    }
    if errs.is_empty() {
        Ok(c)
    } else {
        Err(errs)
    }
}

/// A rollup's `where` picks which child records count. It sees the child's
/// fields and computed values (and the date functions), never `user`.
fn rollup_where_errors(c: &Value, at: &str, child: &str, cd: &Value, w: Option<&Value>) -> Vec<String> {
    let Some(w) = w else { return vec![] };
    let Some(src) = w.as_str() else { return vec![format!("{}.where: must be an expression, e.g. \"status == 'Approved'\"", at)] };
    expr_errors(c, &format!("{}.where", at), child, cd, src, &[])
}

/// Everything wrong with expression `src`, which runs on a record of `ename`
/// (`edef`): it must parse, name only its fields, computed values, `also`
/// and `null`/`true`/`false`, call only known functions, and follow only
/// real links. Each message starts with `at`.
pub(crate) fn expr_errors(c: &Value, at: &str, ename: &str, edef: &Value, src: &str, also: &[&str]) -> Vec<String> {
    expr_errors_with(c, at, ename, edef, src, also, false)
}

/// `expr_errors`, where `finds` says whether `find` and `count` may be used
/// (in an automation); each one used must find by an indexed field.
pub(crate) fn expr_errors_with(c: &Value, at: &str, ename: &str, edef: &Value, src: &str, also: &[&str], finds: bool) -> Vec<String> {
    let ast = match keelson_expr::parse(src) {
        Ok(a) => a,
        Err(e) => return vec![format!("{}: expression `{}` does not parse: {}", at, src, e.0)],
    };
    let known = |f: &str| edef.get("fields").and_then(|x| x.get(f)).is_some() || edef.get("computed").and_then(|x| x.get(f)).is_some() || matches!(f, "null" | "true" | "false") || also.contains(&f);
    let (fields, calls) = keelson_expr::references(&ast);
    let mut errs: Vec<String> = fields.iter().filter(|f| !known(f)).map(|f| format!("{}: `{}` is not a field of {}", at, f, ename)).collect();
    for call in calls.iter().filter(|c| !keelson_expr::FUNCTIONS.contains(&c.as_str())) {
        match keelson_expr::LOOKUPS.contains(&call.as_str()) {
            true if finds => {}
            true => errs.push(format!("{}: {}() reads other records, so it can be used only in an automation's `if`, a step's `if` and the values of its update and create actions", at, call)),
            false => errs.push(format!("{}: unknown function `{}`", at, call)),
        }
    }
    for (call, ent, field, pick) in keelson_expr::finds(&ast).into_iter().filter(|_| finds) {
        if let Err(e) = crate::lookups::findable(c, &ent, &field) {
            errs.push(format!("{}: {}", at, e));
            continue;
        }
        let Some(fdef) = c.pointer(&format!("/entities/{}", ent)) else { continue };
        if call == "unique_code" && fdef.pointer(&format!("/fields/{}/unique", field)) != Some(&Value::Bool(true)) {
            errs.push(format!("{}: unique_code(): mark {}.{} `unique: true`, so two runs that make the same code at once cannot both keep it", at, ent, field));
        }
        if let Some(p) = pick {
            let stored = p == "id" || fdef.pointer(&format!("/fields/{}", p)).is_some() || crate::stored_computed(fdef).contains(&p);
            if !stored {
                errs.push(format!("{}: find(...).{}: `{}` is not a stored field of {}{}", at, p, p, ent, if fdef.pointer(&format!("/computed/{}", p)).is_some() { " (a computed field can be read this way only when it is `index: true`, so it is kept with the record)" } else { "" }));
            }
        }
    }
    errs.extend(keelson_expr::paths(&ast).iter().filter_map(|p| crate::lookups::check_path(c, edef, p)).map(|e| format!("{}: {}", at, e)));
    errs
}

fn count_rows(db: &Connection, ent: &str) -> i64 {
    db.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", ent), params![], |r| r.get(0)).unwrap_or(0)
}

fn ftype(f: &Value) -> String {
    let t = f.get("type").and_then(|t| t.as_str()).unwrap_or("?");
    match t {
        "ref" => format!("ref to {}", f.get("entity").and_then(|e| e.as_str()).unwrap_or("?")),
        _ => t.to_string(),
    }
}

/// Structural diff + data impact, in plain language. Reads data, changes nothing.
pub fn report(db: &Connection, old: &Value, new: &Value) -> Value {
    let empty = serde_json::Map::new();
    let oe = old.get("entities").and_then(|e| e.as_object()).unwrap_or(&empty);
    let ne = new.get("entities").and_then(|e| e.as_object()).unwrap_or(&empty);
    let mut lines: Vec<Value> = vec![];
    let mut impact: Vec<String> = vec![];
    let mut breaking = false;
    let push = |kind: &str, text: String, lines: &mut Vec<Value>| lines.push(json!({"kind": kind, "text": text}));

    for (name, def) in ne {
        let nf = def.get("fields").and_then(|f| f.as_object()).unwrap_or(&empty);
        let existing = oe.get(name);
        let rows = if existing.is_some() { count_rows(db, name) } else { 0 };
        match existing {
            None => {
                let prior = count_rows(db, name);
                push("entity_added", format!("Add entity {} ({} fields)", name, nf.len()), &mut lines);
                if prior > 0 {
                    impact.push(format!("{} existing {} records kept from an earlier version become visible again", prior, name));
                }
            }
            Some(odef) => {
                let of = odef.get("fields").and_then(|f| f.as_object()).unwrap_or(&empty);
                for (f, fdef) in nf {
                    match of.get(f) {
                        None => {
                            push("field_added", format!("Add field {}.{} ({})", name, f, ftype(fdef)), &mut lines);
                            let required = fdef.get("required").and_then(|r| r.as_bool()).unwrap_or(false);
                            if required && fdef.get("default").is_none() && rows > 0 {
                                impact.push(format!("{} existing {} records have no value for the new required field `{}`; they must be filled in on next edit", rows, name, f));
                            }
                        }
                        Some(o) if o != fdef => {
                            if o.get("type") != fdef.get("type") || o.get("entity") != fdef.get("entity") {
                                breaking = true;
                                push("field_type_changed", format!("Change type of {}.{} from {} to {}", name, f, ftype(o), ftype(fdef)), &mut lines);
                                if rows > 0 {
                                    impact.push(format!("{} existing {} records keep their old `{}` values, which may not fit the new type", rows, name, f));
                                }
                            } else {
                                push("field_changed", format!("Change settings of {}.{}", name, f), &mut lines);
                            }
                        }
                        _ => {}
                    }
                }
                for f in of.keys() {
                    if !nf.contains_key(f) {
                        breaking = true;
                        push("field_removed", format!("Remove field {}.{}", name, f), &mut lines);
                        if rows > 0 {
                            impact.push(format!("{} {} records: `{}` is hidden from the app; stored values are kept and return if the field is restored", rows, name, f));
                        }
                    }
                }
                if odef.get("documents").unwrap_or(&Value::Null) != def.get("documents").unwrap_or(&Value::Null) {
                    push("documents_changed", format!("Change the documents of {} (templates, audience or when they are issued)", name), &mut lines);
                }
                // how it is shown: its name for people, its records' names, the menu, list columns
                for part in ["title", "label", "menu", "list", "form", "sections", "search", "card", "page_size", "sort"] {
                    if odef.get(part) != def.get(part) {
                        push("display_changed", format!("Change how {} is shown ({})", name, part), &mut lines);
                    }
                }
                for part in ["computed", "invariants", "lifecycle"] {
                    if odef.get(part).unwrap_or(&Value::Null) != def.get(part).unwrap_or(&Value::Null) {
                        push("rules_changed", format!("Change {} rules of {}", part, name), &mut lines);
                    }
                }
                // where its records come from (connectors.rs)
                if odef.get("source") != def.get("source") {
                    let what = match (odef.get("source").and_then(|s| s.get("connector")).and_then(|c| c.as_str()), def.get("source").and_then(|s| s.get("connector")).and_then(|c| c.as_str())) {
                        (None, Some(c)) => format!("Fill {} from the connector {} (its records can then no longer be created, deleted or imported by hand)", name, c),
                        (Some(_), None) => format!("Stop filling {} from its connector (its records become ordinary records)", name),
                        _ => format!("Change the source of {} records (connector or its options)", name),
                    };
                    push("source_changed", what, &mut lines);
                }
                let from_of = |d: &Value| -> Vec<(String, Value)> { d.get("fields").and_then(|f| f.as_object()).into_iter().flatten().map(|(k, f)| (k.clone(), f.get("from").cloned().unwrap_or(Value::Null))).filter(|(_, v)| !v.is_null()).collect() };
                if from_of(odef) != from_of(def) {
                    push("source_changed", format!("Change which fields of {} come from its connector (`from`)", name), &mut lines);
                }
                if odef.get("access").unwrap_or(&Value::Null) != def.get("access").unwrap_or(&Value::Null) {
                    push("access_changed", format!("Change who can see and change {} records", name), &mut lines);
                    if odef.get("access").is_none() {
                        impact.push(format!("{} becomes restricted: from now on only the roles listed in its access rules (and admins) can use it", name));
                    }
                    if def.get("access").is_none() {
                        impact.push(format!("{} becomes open to everyone who can sign in", name));
                    }
                }
            }
        }
        // Dry run: how many existing records break the proposed invariants?
        if rows > 0 && def.get("invariants").map(|i| i.is_array()).unwrap_or(false) {
            let mut failing: std::collections::BTreeMap<String, i64> = Default::default();
            // linked records are read as the proposed contract describes them
            let loader = crate::lookups::Loader::new(db, new);
            if let Ok(mut st) = db.prepare(&format!("SELECT data FROM \"{}\"", name)) {
                if let Ok(it) = st.query_map([], |r| r.get::<_, String>(0)) {
                    for data in it.flatten() {
                        if let Ok(mut rec) = serde_json::from_str::<Value>(&data) {
                            loader.attach(name, def, &mut rec, 0);
                            keelson_engine::apply_computed(def, &mut rec);
                            for v in keelson_engine::check_invariants(def, &rec) {
                                *failing.entry(v.message).or_insert(0) += 1;
                            }
                        }
                    }
                }
            }
            for (msg, n) in failing {
                impact.push(format!("{} of {} existing {} records do not satisfy \"{}\"{}", n, rows, name, msg, DRY_RUN_TAIL));
            }
        }
    }
    for name in oe.keys() {
        if !ne.contains_key(name) {
            breaking = true;
            push("entity_removed", format!("Remove entity {}", name), &mut lines);
            let rows = count_rows(db, name);
            if rows > 0 {
                impact.push(format!("{} {} records are hidden from the app; the data is kept and returns if the entity is restored", rows, name));
            }
        }
    }
    // the asset library
    let (oa, na) = (crate::assets::declared(old), crate::assets::declared(new));
    for a in na.keys() {
        match oa.get(a) {
            None => push("asset_added", format!("Add asset {}", a), &mut lines),
            Some(o) if o != &na[a] => push("asset_changed", format!("Change asset {}", a), &mut lines),
            _ => {}
        }
    }
    for a in oa.keys().filter(|a| !na.contains_key(*a)) {
        push("asset_removed", format!("Remove asset {} (its uploaded versions are kept)", a), &mut lines);
    }
    // roles
    let (or, nr) = (old.get("roles").and_then(|r| r.as_object()).unwrap_or(&empty), new.get("roles").and_then(|r| r.as_object()).unwrap_or(&empty));
    for r in nr.keys().filter(|r| !or.contains_key(*r)) {
        push("role_added", format!("Add role {}", r), &mut lines);
    }
    for r in nr.keys().filter(|r| or.contains_key(*r) && or[*r] != nr[*r]) {
        push("role_changed", format!("Change role {}", r), &mut lines);
    }
    for r in or.keys().filter(|r| !nr.contains_key(*r)) {
        push("role_removed", format!("Remove role {}", r), &mut lines);
        let holders = crate::users::list(db).into_iter().filter(|u| u.3.contains(r)).count();
        if holders > 0 {
            impact.push(format!("{} person(s) hold the role {} and will lose whatever it allowed", holders, r));
        }
    }
    if old.get("menu_groups") != new.get("menu_groups") && !old.is_null() {
        push("display_changed", "Change the menu's groups (menu_groups)".to_string(), &mut lines);
    }
    let ov = old["views"].as_object().unwrap_or(&empty);
    let nv = new["views"].as_object().unwrap_or(&empty);
    for (name, v) in nv {
        if ov.get(name) == Some(v) { continue; }
        let (kind, verb) = if ov.contains_key(name) { ("view_changed", "Change") } else { ("view_added", "Add") };
        push(kind, format!("{verb} view {name} on {}", v["on"].as_str().unwrap_or("")), &mut lines);
        for role in nr.keys() {
            let actor = Actor { via: crate::auth::Via::Screen, client: None, owner: None, name: format!("{role}-user"), roles: vec![role.clone()], scope: Scope::Use, all_data: false, key: false };
            let gets = match crate::views::visible(new, &actor, v) {
                None => "nothing (withheld)".to_string(),
                Some(hidden) if hidden.is_empty() => "the whole view".to_string(),
                Some(hidden) => format!("the view without measures {}", hidden.into_iter().collect::<Vec<_>>().join(", ")),
            };
            push("access_changed", format!("Role {role} gets {gets} for view {name}"), &mut lines);
        }
    }
    for name in ov.keys().filter(|name| !nv.contains_key(*name)) {
        push("view_removed", format!("Remove view {name} on {}", ov[name]["on"].as_str().unwrap_or("")), &mut lines);
    }
    lines.extend(crate::related::review(old, new, &nr.keys().cloned().collect::<Vec<_>>()));
    impact.extend(crate::related::warnings(new));
    let (auto_lines, auto_impact) = crate::automations::review(old, new);
    lines.extend(auto_lines);
    impact.extend(auto_impact);
    if old.get("app") != new.get("app") && !old.is_null() {
        for key in ["title", "name", "description"] {
            let (o, n) = (old["app"][key].as_str().unwrap_or(""), new["app"][key].as_str().unwrap_or(""));
            if o != n {
                push("app_changed", format!("Change app {} from \"{}\" to \"{}\"", key, o, n), &mut lines);
            }
        }
    }
    let class = if lines.is_empty() {
        "none"
    } else if breaking {
        "breaking"
    } else {
        "additive"
    };
    json!({ "class": class, "changes": lines, "impact": impact, "data_loss": false })
}

fn invalid(errs: Vec<String>) -> ApiErr {
    (422, "invalid_contract", errs.join("; "), Some("contract".to_string()))
}

/// Ends every dry-run line, so a report can be redacted for whoever views it.
const DRY_RUN_TAIL: &str = "; they stay as they are but cannot be saved until fixed";

/// The invariant dry run reads every stored record, whatever the proposer may
/// see, and a proposed rule can be written to give stored values away (in its
/// counts, or in the rule's own error). Only someone who may read all data sees
/// those lines; everyone else is told the check runs when an admin reviews.
pub fn report_for(mut rep: Value, all_data: bool) -> Value {
    if all_data {
        return rep;
    }
    if let Some(impact) = rep.get_mut("impact").and_then(|i| i.as_array_mut()) {
        let before = impact.len();
        impact.retain(|l| !l.as_str().map(|s| s.ends_with(DRY_RUN_TAIL)).unwrap_or(false));
        if impact.len() != before {
            impact.push(json!("Existing records were checked against the new rules; the results are shown to admins only"));
        }
    }
    rep
}

/// A stored change (or a list of them), with its report redacted for the viewer.
pub fn change_for(mut chg: Value, all_data: bool) -> Value {
    if let Some(items) = chg.get_mut("items").and_then(|i| i.as_array_mut()) {
        for c in items.iter_mut() {
            *c = change_for(c.take(), all_data);
        }
    } else if let Some(r) = chg.get_mut("report") {
        *r = report_for(r.take(), all_data);
    }
    chg
}

/// Validate + report without storing anything (simulate before deciding).
pub fn validate(db: &Connection, cur: &Value, yaml: &str) -> Result<Value, ApiErr> {
    let new = parse_and_check(yaml).map_err(invalid)?;
    Ok(report(db, cur, &new))
}

fn row_to_json(r: &crate::db::Row, with_yaml: bool) -> Result<Value, crate::db::DbErr> {
    let report: Option<String> = r.get(5)?;
    let mut v = json!({
        "id": r.get::<_, String>(0)?,
        "status": r.get::<_, String>(1)?,
        "summary": r.get::<_, Option<String>>(2)?,
        "base_version": r.get::<_, Option<i64>>(4)?,
        "report": report.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
        "created_by": r.get::<_, Option<String>>(6)?,
        "surface": r.get::<_, Option<String>>(7)?,
        "created_at": r.get::<_, Option<String>>(8)?,
        "decided_by": r.get::<_, Option<String>>(9)?,
        "decided_at": r.get::<_, Option<String>>(10)?,
        "note": r.get::<_, Option<String>>(11)?,
    });
    if with_yaml {
        v["contract"] = json!(r.get::<_, String>(3)?);
        v["cases"] = r.get::<_, Option<String>>(12)?.and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
    }
    Ok(v)
}

const COLS: &str = "id, status, summary, yaml, base_version, report, created_by, surface, created_at, decided_by, decided_at, note, cases";

pub fn get(db: &Connection, id: &str) -> Result<Value, ApiErr> {
    db.query_row(&format!("SELECT {} FROM _changes WHERE id = ?1", COLS), params![id], |r| row_to_json(r, true))
        .map_err(|_| (404, "not_found", format!("change `{}` not found", id), None))
}

pub fn list(db: &Connection) -> Value {
    let mut items = vec![];
    if let Ok(mut st) = db.prepare(&format!("SELECT {} FROM _changes ORDER BY created_at DESC LIMIT 200", COLS)) {
        if let Ok(rows) = st.query_map([], |r| row_to_json(r, false)) {
            items.extend(rows.flatten());
        }
    }
    json!({ "items": items })
}

/// `validate`, with the results of the contract tests (`cases`, or those kept
/// with the live version) on the proposed contract. A failing test warns; it
/// does not refuse the change: an admin decides.
pub fn validate_with_tests(db: &Connection, cur: &Value, yaml: &str, cases: Option<&[Value]>) -> Result<Value, ApiErr> {
    let mut rep = validate(db, cur, yaml)?;
    let kept = current_cases(db);
    if let Some(given) = cases {
        let dup = crate::cases::duplicates(given);
        if !dup.is_empty() {
            return Err((422, "invalid_cases", format!("two contract tests have the same name: {}", dup.join(", ")), Some("cases".into())));
        }
        // a change's tests replace the kept ones: say which would go
        let gone: Vec<&str> = kept.iter().filter_map(|k| k.get("name").and_then(|n| n.as_str())).filter(|n| !given.iter().any(|g| g.get("name").and_then(|x| x.as_str()) == Some(*n))).collect();
        if !gone.is_empty() {
            if let Some(i) = rep.get_mut("impact").and_then(|i| i.as_array_mut()) {
                i.push(json!(format!("{} kept contract tests are not in this change and would be removed: {}", gone.len(), gone.join("; "))));
            }
            rep["tests_removed"] = json!(gone);
        }
    }
    let cases = cases.unwrap_or(&kept);
    if !cases.is_empty() && !crate::cases::available() {
        rep["tests"] = json!({"not_run": "contract tests cannot run on this server (no scratch database); run them with `keelson test`"});
    } else if !cases.is_empty() {
        let new = parse_and_check(yaml).map_err(invalid)?;
        let tests = crate::cases::run_all(&new, cases);
        let failed: Vec<&str> = tests["results"].as_array().into_iter().flatten().filter(|r| r["passed"] != json!(true)).filter_map(|r| r["name"].as_str()).collect();
        if !failed.is_empty() {
            let line = format!("{} of {} contract tests fail on the proposed contract: {}", failed.len(), cases.len(), failed.join("; "));
            if let Some(i) = rep.get_mut("impact").and_then(|i| i.as_array_mut()) {
                i.insert(0, json!(line));
            }
        }
        rep["tests"] = tests;
    }
    if cases != kept.as_slice() {
        rep["cases_changed"] = json!(true);
    }
    Ok(rep)
}

pub fn propose(db: &Connection, cur: &Value, yaml: &str, summary: &str, actor: &str, surface: &str) -> Result<Value, ApiErr> {
    propose_with_cases(db, cur, yaml, summary, actor, surface, None)
}

/// `propose`, carrying contract tests (`cases`): they replace the kept ones when it is approved.
pub fn propose_with_cases(db: &Connection, cur: &Value, yaml: &str, summary: &str, actor: &str, surface: &str, cases: Option<Vec<Value>>) -> Result<Value, ApiErr> {
    let rep = validate_with_tests(db, cur, yaml, cases.as_deref())?;
    if rep["class"] == "none" && rep.get("cases_changed").is_none() {
        return Err((422, "no_change", "the proposed contract is identical to the live contract".to_string(), None));
    }
    let id = format!("chg_{}", crate::new_id());
    db.execute(
        "INSERT INTO _changes (id, status, summary, yaml, base_version, report, created_by, surface, created_at, cases) VALUES (?1, 'proposed', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, summary, yaml, current_version(db), rep.to_string(), actor, surface, now(), cases.map(|c| Value::Array(c).to_string())],
    )
    .map_err(crate::dberr)?;
    crate::audit(db, "_change", &id, "propose");
    get(db, &id)
}

/// Where there is a disk the live contract is also kept as a file. The database
/// always has it, so a platform without a disk simply skips this.
fn write_contract(path: &str, yaml: &str) -> Result<(), ApiErr> {
    if cfg!(target_arch = "wasm32") {
        return Ok(());
    }
    let tmp = format!("{}.tmp", path);
    std::fs::write(&tmp, yaml)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| (500, "io_error", format!("cannot write {}: {}", path, e), None))
}

/// Apply a proposed change: write the contract file, record the version, create
/// any new tables. Returns (change, new contract) for the caller to hot-swap.
pub fn approve(db: &Connection, contract_path: &str, id: &str, actor: &str) -> Result<(Value, Value), ApiErr> {
    let chg = get(db, id)?;
    if chg["status"] != "proposed" {
        return Err((409, "not_pending", format!("change is already {}", chg["status"].as_str().unwrap_or("?")), None));
    }
    if chg["base_version"].as_i64() != Some(current_version(db)) {
        let _ = db.execute("UPDATE _changes SET status = 'stale', decided_at = ?2 WHERE id = ?1", params![id, now()]);
        return Err((409, "stale_change", "the live contract changed after this was proposed; propose it again against the current contract".to_string(), None));
    }
    let yaml = chg["contract"].as_str().unwrap_or("").to_string();
    let new = parse_and_check(&yaml).map_err(invalid)?;
    crate::ensure_tables(db, &new).map_err(|e| (500, "db_error", e, None))?;
    write_contract(contract_path, &yaml)?;
    let v = record_version(db, &yaml, actor, Some(id), chg["summary"].as_str().unwrap_or("")).map_err(|e| (500, "db_error", e, None))?;
    if let Some(cases) = chg.get("cases").and_then(|c| c.as_array()) {
        set_cases(db, cases)?;
    }
    db.execute("UPDATE _changes SET status = 'applied', decided_by = ?2, decided_at = ?3 WHERE id = ?1", params![id, actor, now()])
        .map_err(crate::dberr)?;
    crate::audit(db, "_change", id, &format!("approve -> contract v{}", v));
    Ok((get(db, id)?, new))
}

pub fn reject(db: &Connection, id: &str, actor: &str, note: &str) -> Result<Value, ApiErr> {
    let chg = get(db, id)?;
    if chg["status"] != "proposed" {
        return Err((409, "not_pending", format!("change is already {}", chg["status"].as_str().unwrap_or("?")), None));
    }
    db.execute(
        "UPDATE _changes SET status = 'rejected', decided_by = ?2, decided_at = ?3, note = ?4 WHERE id = ?1",
        params![id, actor, now(), note],
    )
    .map_err(crate::dberr)?;
    crate::audit(db, "_change", id, "reject");
    get(db, id)
}

pub fn versions(db: &Connection) -> Value {
    let mut items = vec![];
    if let Ok(mut st) = db.prepare("SELECT version, applied_at, applied_by, change_id, note FROM _contract_versions ORDER BY version DESC LIMIT 200") {
        if let Ok(rows) = st.query_map([], |r| {
            Ok(json!({
                "version": r.get::<_, i64>(0)?,
                "applied_at": r.get::<_, Option<String>>(1)?,
                "applied_by": r.get::<_, Option<String>>(2)?,
                "change_id": r.get::<_, Option<String>>(3)?,
                "note": r.get::<_, Option<String>>(4)?,
            }))
        }) {
            items.extend(rows.flatten());
        }
    }
    json!({ "items": items, "current": current_version(db) })
}

/// Roll back = re-apply an earlier contract as a new version. Data is untouched.
pub fn rollback(db: &Connection, contract_path: &str, version: i64, actor: &str) -> Result<Value, ApiErr> {
    let yaml: String = db
        .query_row("SELECT yaml FROM _contract_versions WHERE version = ?1", params![version], |r| r.get(0))
        .map_err(|_| (404, "not_found", format!("contract version {} not found", version), None))?;
    if version == current_version(db) {
        return Err((409, "no_change", "that version is already live".to_string(), None));
    }
    let new = parse_and_check(&yaml).map_err(invalid)?;
    crate::ensure_tables(db, &new).map_err(|e| (500, "db_error", e, None))?;
    write_contract(contract_path, &yaml)?;
    let then: Option<String> = db.query_row("SELECT cases FROM _contract_versions WHERE version = ?1", params![version], |r| r.get(0)).ok().flatten();
    let v = record_version(db, &yaml, actor, None, &format!("rollback to v{}", version)).map_err(|e| (500, "db_error", e, None))?;
    // the tests of the version rolled back to come back with it
    let _ = db.execute("UPDATE _contract_versions SET cases = ?1 WHERE version = ?2", params![then, v]);
    crate::audit(db, "_contract", &v.to_string(), &format!("rollback to v{}", version));
    Ok(new)
}

#[cfg(test)]
mod kept_check_tests {
    use super::parse_and_check;

    #[test]
    fn the_same_text_gives_the_same_answer_and_a_changed_text_is_checked_again() {
        let good = "app: { name: Kept }\nentities:\n  Note:\n    fields:\n      title: { type: text }\n";
        let first = parse_and_check(good).expect("valid");
        assert_eq!(parse_and_check(good).expect("valid, kept"), first);
        // a broken contract right after a good one is refused, never answered from what was kept
        let broken = good.replace("type: text", "type: nonsense");
        assert!(parse_and_check(&broken).is_err());
        assert!(parse_and_check(&broken).is_err(), "the refusal is kept too");
        assert_eq!(parse_and_check(good).expect("still valid"), first);
    }
}
