//! Change management (spec §11, minimal): AI or a developer proposes a new
//! contract, the engine validates and reports impact, an owner approves, and
//! the contract is hot-swapped. Every applied contract is kept as a version.
//! Data is never dropped: removed entities/fields are hidden, not deleted.
use crate::{now, ApiErr};
use crate::auth::{Actor, Scope, Via};
use crate::db::{Db as Connection, OptionalExtension};
use crate::params;
use serde_json::{json, Value};

const LIST_ORDER: &str = "(CASE WHEN status = 'proposed' THEN 0 ELSE 1 END), created_at DESC, id DESC";

pub fn ensure(db: &Connection) -> Result<(), String> {
    // Walk the page in order without sorting rows that carry the contract and report.
    db.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS _contract_versions (version INTEGER PRIMARY KEY AUTOINCREMENT, yaml TEXT NOT NULL, applied_at TEXT, applied_by TEXT, change_id TEXT, note TEXT);
         CREATE TABLE IF NOT EXISTS _changes (id TEXT PRIMARY KEY, status TEXT NOT NULL, summary TEXT, yaml TEXT NOT NULL, base_version INTEGER, report TEXT, created_by TEXT, surface TEXT, created_at TEXT, decided_by TEXT, decided_at TEXT, note TEXT);
         CREATE INDEX IF NOT EXISTS _changes_list_order ON _changes ({});
         CREATE INDEX IF NOT EXISTS _contract_versions_change ON _contract_versions (change_id, version);",
        LIST_ORDER,
    ))
    .map_err(|e| e.to_string())?;
    // the contract tests kept with each version and each proposed change (cases.rs): JSON lists
    for t in ["_contract_versions", "_changes"] {
        let _ = db.execute(&format!("ALTER TABLE {} ADD COLUMN cases TEXT", t), params![]);
    }
    let _ = db.execute("ALTER TABLE _changes ADD COLUMN base_cases TEXT", params![]);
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

// Serialise version writers across native servers sharing PostgreSQL.
struct VersionLock<'a>(&'a Connection);

impl<'a> VersionLock<'a> {
    fn take(db: &'a Connection) -> Result<Option<Self>, crate::db::DbErr> {
        if !db.is_postgres() {
            return Ok(None);
        }
        db.query_row("SELECT pg_advisory_lock(1262830924, 1)", [], |_| Ok(()))?;
        Ok(Some(Self(db)))
    }
}

impl Drop for VersionLock<'_> {
    fn drop(&mut self) {
        let _ = self.0.query_row("SELECT pg_advisory_unlock(1262830924, 1)", [], |_| Ok(()));
    }
}

fn insert_version(db: &Connection, yaml: &str, by: &str, change_id: Option<&str>, note: &str, cases: Option<&str>, carry: bool) -> Result<i64, String> {
    db.query_row(
        "INSERT INTO _contract_versions (yaml, applied_at, applied_by, change_id, note, cases)
         VALUES (?1, ?2, ?3, ?4, ?5,
                 CASE WHEN CAST(?7 AS BIGINT) = 1 THEN (SELECT cases FROM _contract_versions ORDER BY version DESC LIMIT 1) ELSE ?6 END)
         RETURNING version",
        params![yaml, now(), by, change_id, note, cases, i64::from(carry)],
        |r| r.get(0),
    ).map_err(|e| e.to_string())
}

pub fn record_version(db: &Connection, yaml: &str, by: &str, change_id: Option<&str>, note: &str) -> Result<i64, String> {
    let _lock = VersionLock::take(db).map_err(|e| e.to_string())?;
    insert_version(db, yaml, by, change_id, note, None, true)
}

/// Load the contract file, recording it if it differs from the last version.
/// Check templates before rebuilding any changed kept values.
pub fn sync_from_disk(db: &Connection, yaml: &str) -> Result<(), String> {
    let _lock = VersionLock::take(db).map_err(|e| e.to_string())?;
    let current = current_yaml(db);
    let proposed = parse_and_check(yaml).map_err(|errors| errors.join("; "))?;
    let changed = current.as_deref() != Some(yaml);
    if changed {
        let live = current.as_deref().and_then(|text| parse_and_check(text).ok());
        check_templates(db, live.as_ref(), &proposed).map_err(|e| e.2)?;
    }
    crate::ensure_tables(db, &proposed)?;
    if changed {
        insert_version(db, yaml, "disk", None, "loaded from contract file", None, true)?;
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
    // these only read `c`: the access walks they repeat are worked out once
    crate::access::with_shared_memo(&c, || {
        errs.extend(crate::access::check(&c));
        errs.extend(crate::approvals::check(&c));
        errs.extend(crate::inbox::check(&c));
        errs.extend(crate::numbering::check(&c));
        errs.extend(crate::fill_from::check(&c));
        errs.extend(crate::codes::check(&c));
        errs.extend(crate::assets::check(&c));
        errs.extend(crate::documents::check(&c));
        errs.extend(crate::labels::check(&c));
        errs.extend(crate::filelist::check(&c));
        errs.extend(crate::display::check(&c));
        errs.extend(crate::connectors::check(&c));
        errs.extend(crate::pwa::check(&c));
        errs.extend(crate::automations::check(&c));
    });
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
                                    errs.extend(crate::stored_rollups::check(&at, r, child, cd));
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
        if let Some(p) = pick.as_ref().filter(|_| call == "first") {
            if p != "id" && fdef.pointer(&format!("/fields/{}", p)).is_none() && fdef.pointer(&format!("/computed/{}", p)).is_none() {
                errs.push(format!("{}: first(...).{}: `{}` is not a field of {}", at, p, p, ent));
            }
        } else if let Some(p) = pick {
            let stored = p == "id" || fdef.pointer(&format!("/fields/{}", p)).is_some() || crate::stored_computed(fdef).contains(&p);
            if !stored {
                errs.push(format!("{}: find(...).{}: `{}` is not a stored field of {}{}", at, p, p, ent, if fdef.pointer(&format!("/computed/{}", p)).is_some() { " (a computed field can be read this way only when it is `index: true`, so it is kept with the record)" } else { "" }));
            }
        }
    }
    for (ent, by, cond) in keelson_expr::firsts(&ast).into_iter().filter(|_| finds) {
        let Some(fdef) = c.pointer(&format!("/entities/{}", ent)) else { continue };
        let has = |f: &str| f == "id" || fdef.pointer(&format!("/fields/{}", f)).is_some() || fdef.pointer(&format!("/computed/{}", f)).is_some();
        if !has(&by) {
            errs.push(format!("{}: first(): `{}` (what it orders by) is not a field of {}", at, by, ent));
        }
        if !cond.is_empty() {
            errs.extend(expr_errors_with(c, &format!("{} (first() condition)", at), &ent, fdef, &cond, &[], false));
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
                Some(_) if v["layout"] == "calendar" && crate::views::readable_calendar(new, &actor, v) != v["calendar"] => {
                    "the calendar with restricted colour or label fields omitted".to_string()
                }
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
    lines.extend(crate::create_from::review(old, new, &nr.keys().cloned().collect::<Vec<_>>()));
    // what is true of the stored data under the proposed contract, set against
    // what is already true under the live one: only what this change brings in
    // (or makes worse) is its impact; the rest is folded away as already true
    let base = if old.is_null() { vec![] } else { standing(db, old) };
    let mut already: Vec<String> = vec![];
    for f in standing(db, new) {
        match base.iter().find(|b| b.key == f.key) {
            Some(b) if b.count >= f.count => already.push(f.text),
            Some(b) => impact.push(match f.text.strip_suffix(DRY_RUN_TAIL) {
                Some(head) => format!("{} (was {} on the live contract){}", head, b.count, DRY_RUN_TAIL),
                None => format!("{} (was {} on the live contract)", f.text, b.count),
            }),
            None => impact.push(f.text),
        }
    }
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
    json!({ "class": class, "changes": lines, "impact": impact, "already_true": already,
        "data_loss": false, "_has_invariants": has_invariants(new) })
}

fn has_invariants(contract: &Value) -> bool {
    contract["entities"].as_object().into_iter().flatten().any(|(_, def)| {
        def["invariants"].as_array().is_some_and(|rules| !rules.is_empty())
    })
}

/// One finding about the stored data under a contract: `key` names it without
/// its count, so the same finding under two contracts can be compared.
struct Finding {
    key: String,
    count: i64,
    text: String,
}

/// What a contract says about the data as it is stored now: records that break
/// its invariants (a dry run, worked out exactly as a save works them out:
/// rollups, linked records, then computed values) and related sections that
/// cannot run in the database. Reads data, changes nothing.
fn standing(db: &Connection, c: &Value) -> Vec<Finding> {
    let mut out = vec![];
    let loader = crate::lookups::Loader::new(db, c);
    for (name, def) in c.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        if !def["invariants"].is_array() {
            continue;
        }
        let rows = count_rows(db, name);
        if rows == 0 {
            continue;
        }
        let mut failing: std::collections::BTreeMap<String, i64> = Default::default();
        if let Ok(mut st) = db.prepare(&format!("SELECT id, data FROM \"{}\"", name)) {
            if let Ok(it) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                for (id, data) in it.flatten() {
                    if let Ok(mut rec) = serde_json::from_str::<Value>(&data) {
                        // a stored copy of a rollup is never trusted: a save works it out again
                        crate::work_out(&loader, name, def, Some(&id), &mut rec);
                        for v in keelson_engine::check_invariants(def, &rec) {
                            *failing.entry(v.message).or_insert(0) += 1;
                        }
                    }
                }
            }
        }
        for (msg, n) in failing {
            out.push(Finding { key: format!("invariant\u{1f}{name}\u{1f}{msg}"), count: n, text: format!("{} of {} existing {} records do not satisfy \"{}\"{}", n, rows, name, msg, DRY_RUN_TAIL) });
        }
    }
    for w in crate::related::warnings(c) {
        out.push(Finding { key: w.clone(), count: 0, text: w });
    }
    out
}

fn invalid(errs: Vec<String>) -> ApiErr {
    (422, "invalid_contract", errs.join("; "), Some("contract".to_string()))
}

fn live_template_contract(db: &Connection, proposed: &Value) -> Option<Value> {
    if !crate::documents::has_record_templates(proposed) {
        return None;
    }
    current_yaml(db).and_then(|text| parse_and_check(&text).ok())
}

fn template_errors(db: &Connection, current: Option<&Value>, proposed: &Value) -> Result<Vec<String>, ApiErr> {
    if !crate::documents::has_record_templates(proposed) {
        return Ok(Vec::new());
    }
    db.read_snapshot(|| crate::documents::check_contract_change(db, current, proposed)).map_err(crate::dberr)?
}

fn check_templates(db: &Connection, current: Option<&Value>, proposed: &Value) -> Result<(), ApiErr> {
    let errors = template_errors(db, current, proposed)?;
    if errors.is_empty() { Ok(()) } else { Err(invalid(errors)) }
}

const TEMPLATE_CHANGE_REFUSAL: &str = "a document template in use would no longer be valid under this change; ask an admin to check it";
const TEMPLATE_CHECK_DEFERRED: &str = "Stored document templates in use are checked at the owner's approval.";

fn live_template_errors(db: &Connection, live: &Value, proposed: &Value, actor: Option<&Actor>) -> Result<Vec<String>, ApiErr> {
    db.read_snapshot(|| crate::documents::check_live_templates(db, live, proposed, actor)).map_err(crate::dberr)?
}

fn proposed_template_errors(db: &Connection, live: &Value, proposed: &Value, actor: Option<&Actor>) -> Result<Vec<String>, ApiErr> {
    if let Some(actor) = actor.filter(|actor| !actor.all_data) {
        let errors = live_template_errors(db, live, proposed, Some(actor))?;
        if !errors.is_empty() {
            return Err(invalid(errors));
        }
    }
    let errors = template_errors(db, Some(live), proposed)?;
    if actor.is_none_or(|actor| actor.all_data) && !errors.is_empty() { Err(invalid(errors)) } else { Ok(errors) }
}

fn template_note(note: &str) -> Option<&str> {
    note.strip_prefix(TEMPLATE_CHANGE_REFUSAL).and_then(|n| n.strip_prefix('\n'))
}

fn template_stale(errors: Vec<String>) -> Rebase {
    let detail = errors.join("; ");
    crate::documents::log_template_diagnostic(&detail);
    Rebase::Stale(format!("{TEMPLATE_CHANGE_REFUSAL}\n{detail}"))
}

/// Ends every dry-run line, so a report can be redacted for whoever views it.
const DRY_RUN_TAIL: &str = "; they stay as they are but cannot be saved until fixed";

/// The invariant dry run reads every stored record, whatever the proposer may
/// see, and a proposed rule can be written to give stored values away (in its
/// counts, or in the rule's own error). Only someone who may read all data sees
/// those lines; the notice for other viewers depends only on the contract.
pub fn report_for(mut rep: Value, all_data: bool) -> Value {
    if let Some(tests) = rep.get_mut("tests") {
        *tests = crate::cases::results_for(tests.take(), all_data);
    }
    let Some(fields) = rep.as_object_mut() else { return rep };
    let has_invariants = fields.remove("_has_invariants") == Some(json!(true));
    let templates = fields.remove("_template_check");
    if !all_data {
        for key in ["impact", "already_true"] {
            if let Some(lines) = fields.get_mut(key).and_then(Value::as_array_mut) {
                lines.retain(|l| !l.as_str().is_some_and(|s| s.ends_with(DRY_RUN_TAIL)));
            }
        }
    }
    if let Some(impact) = fields.get_mut("impact").and_then(Value::as_array_mut) {
        if !all_data && has_invariants {
            impact.push(json!("Existing records were checked against the new rules; the results are shown to admins only"));
        }
        if let Some(templates) = templates {
            if all_data {
                if let Some(errors) = templates["errors"].as_array().filter(|errors| !errors.is_empty()) {
                    impact.extend(errors.iter().cloned());
                } else {
                    impact.push(json!("Stored document templates passed the layout_from check."));
                }
            } else {
                impact.push(json!(TEMPLATE_CHECK_DEFERRED));
            }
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
    } else {
        if let Some(r) = chg.get_mut("report") {
            *r = report_for(r.take(), all_data);
        }
        if chg["status"] == "stale" {
            if let Some(detail) = chg["note"].as_str().and_then(template_note) {
                chg["note"] = json!(if all_data { detail } else { TEMPLATE_CHANGE_REFUSAL });
            }
        }
    }
    chg
}

/// The contract a change request names, from its body: `contract` (the whole
/// YAML), or `edits` applied to the live contract's text, each `{old, new}`
/// with `old` found exactly once. `base_version` is the version the caller
/// read: when given (required with `edits`) and no longer live, it is refused,
/// so a change made on an older contract never undoes a newer one.
///
/// Edits keep a change small to send. Repeating a large app's full contract
/// (about 150 KB or 45,000 tokens in one example) can take an AI agent minutes
/// per call, even for a one-field change.
pub fn proposed_text(db: &Connection, b: &serde_json::Map<String, Value>) -> Result<String, ApiErr> {
    let base = proposal_base(db)?;
    edits_on(b, base.version, base.yaml.as_deref())
}

#[derive(Default)]
struct ProposalBase {
    version: i64,
    yaml: Option<String>,
    cases: Option<String>,
}

impl ProposalBase {
    fn contract(&self) -> Result<Option<Value>, ApiErr> {
        self.yaml.as_deref().map(parse_and_check).transpose().map_err(invalid)
    }
}

fn proposal_base(db: &Connection) -> Result<ProposalBase, ApiErr> {
    db.query_row("SELECT version, yaml, cases FROM _contract_versions ORDER BY version DESC LIMIT 1",
        [], |r| Ok(ProposalBase { version: r.get(0)?, yaml: r.get(1)?, cases: r.get(2)? }))
        .optional().map_err(crate::dberr).map(Option::unwrap_or_default)
}

fn edits_on(b: &serde_json::Map<String, Value>, live: i64, live_yaml: Option<&str>) -> Result<String, ApiErr> {
    let base = match b.get("base_version") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or((422, "invalid_base_version", "base_version: the contract version you read (a number, from get_contract)".to_string(), Some("base_version".to_string())))?),
    };
    if let Some(base) = base.filter(|b| *b != live) {
        return Err((409, "stale_base", format!("you read contract version {}, but version {} is live now: read it again and make the change on it", base, live), Some("base_version".into())));
    }
    let edits = match b.get("edits") {
        None | Some(Value::Null) => None,
        Some(Value::Array(e)) => Some(e),
        Some(_) => return Err((422, "invalid_edits", "edits: a list of {old, new}".to_string(), Some("edits".into()))),
    };
    let whole = b.get("contract").and_then(|c| c.as_str()).filter(|c| !c.is_empty());
    let Some(edits) = edits else {
        return Ok(whole.unwrap_or("").to_string());
    };
    if whole.is_some() {
        return Err((422, "invalid_edits", "send either the whole contract or edits to the live one, not both".to_string(), Some("edits".into())));
    }
    if base.is_none() {
        return Err((422, "base_version_required", "edits need base_version: the contract version you read them from (get_contract gives it)".to_string(), Some("base_version".into())));
    }
    if edits.is_empty() {
        return Err((422, "invalid_edits", "edits is empty: nothing to change".to_string(), Some("edits".into())));
    }
    let mut text = live_yaml.ok_or((409, "no_contract", "there is no live contract to edit".to_string(), None))?.to_string();
    for (i, e) in edits.iter().enumerate() {
        let n = i + 1;
        let old = e.get("old").and_then(|v| v.as_str()).unwrap_or("");
        let Some(new) = e.get("new").and_then(|v| v.as_str()) else {
            return Err((422, "invalid_edits", format!("edit {}: `new` is required (empty text removes `old`)", n), Some("edits".into())));
        };
        if old.is_empty() {
            return Err((422, "invalid_edits", format!("edit {}: `old` is required: the exact text to replace", n), Some("edits".into())));
        }
        let first_line = old.lines().find(|l| !l.trim().is_empty()).unwrap_or(old).trim();
        match text.matches(old).count() {
            0 => return Err((422, "edit_not_found", format!("edit {}: `old` is not in the contract (as changed by the edits before it): copy it exactly, spaces and line breaks included; it starts `{}`", n, first_line), Some("edits".into()))),
            1 => text = text.replacen(old, new, 1),
            k => return Err((422, "edit_not_unique", format!("edit {}: `old` is in the contract {} times: add a neighbouring line so it names one place; it starts `{}`", n, k, first_line), Some("edits".into()))),
        }
    }
    Ok(text)
}

/// The top-level sections of a contract's text and each entity under
/// `entities:`, with the lines each spans (1-based, inclusive). Comment lines
/// right above a key belong to it. Lets a reader fetch one part, not the whole.
pub fn outline(yaml: &str) -> Vec<Value> {
    let lines: Vec<&str> = yaml.lines().collect();
    let key_of = |l: &str, indent: usize| -> Option<String> {
        let rest = l.strip_prefix(&" ".repeat(indent))?;
        if rest.starts_with([' ', '#', '-']) || rest.is_empty() {
            return None;
        }
        let k = rest.split(':').next()?.trim().trim_matches(['"', '\'']);
        (rest.contains(':') && !k.is_empty()).then(|| k.to_string())
    };
    // the start of a key's block: its line, moved up over comments right above it
    let start_of = |i: usize| -> usize {
        let mut s = i;
        while s > 0 && lines[s - 1].trim_start().starts_with('#') {
            s -= 1;
        }
        s
    };
    let blocks = |from: usize, to: usize, indent: usize| -> Vec<(String, usize, usize)> {
        let keys: Vec<(usize, String)> = (from..to).filter_map(|i| key_of(lines[i], indent).map(|k| (i, k))).collect();
        keys.iter()
            .enumerate()
            .map(|(j, (i, k))| {
                let end = keys.get(j + 1).map(|(n, _)| start_of(*n)).unwrap_or(to);
                // trailing blank lines are not part of it
                let mut e = end;
                while e > *i + 1 && lines[e - 1].trim().is_empty() {
                    e -= 1;
                }
                (k.clone(), start_of(*i).max(from), e)
            })
            .collect()
    };
    let mut out = vec![];
    for (k, s, e) in blocks(0, lines.len(), 0) {
        out.push(json!({"part": k, "kind": "section", "lines": [s + 1, e]}));
        if k == "entities" {
            for (ek, es, ee) in blocks(s + 1, e, 2) {
                out.push(json!({"part": ek, "kind": "entity", "lines": [es + 1, ee]}));
            }
        }
    }
    out
}

/// One part of the contract's text, exactly as it stands (so an edit can copy
/// from it): an entity by name, else a top-level section. With its lines.
pub fn part(yaml: &str, name: &str) -> Option<(String, [usize; 2])> {
    let o = outline(yaml);
    let pick = |kind: &str| o.iter().find(|p| p["kind"] == kind && p["part"] == name);
    let p = pick("entity").or_else(|| pick("section"))?;
    let (s, e) = (p["lines"][0].as_u64()? as usize, p["lines"][1].as_u64()? as usize);
    let text = yaml.lines().skip(s - 1).take(e + 1 - s).collect::<Vec<_>>().join("\n");
    Some((text + "\n", [s, e]))
}

// The library validation entry points have no signed-in actor.
fn validation_viewer(all_data: bool) -> Actor {
    Actor { via: Via::System, owner: None, client: None, name: String::new(),
        scope: Scope::Build, roles: vec![], all_data, key: false }
}

/// Validate + report without storing anything (simulate before deciding).
pub fn validate(db: &Connection, cur: &Value, yaml: &str, all_data: bool) -> Result<Value, ApiErr> {
    let new = parse_and_check(yaml).map_err(invalid)?;
    let live = proposal_base(db)?.contract()?;
    let live = live.as_ref().unwrap_or(cur);
    let viewer = validation_viewer(all_data);
    let errors = proposed_template_errors(db, live, &new, Some(&viewer))?;
    Ok(report_for(proposal_report(db, live, &new, errors), all_data))
}

fn change_fields(r: &crate::db::Row) -> Result<Value, crate::db::DbErr> {
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "status": r.get::<_, String>(1)?,
        "summary": r.get::<_, Option<String>>(2)?,
        "base_version": r.get::<_, Option<i64>>(3)?,
        "created_by": r.get::<_, Option<String>>(4)?,
        "surface": r.get::<_, Option<String>>(5)?,
        "created_at": r.get::<_, Option<String>>(6)?,
        "decided_by": r.get::<_, Option<String>>(7)?,
        "decided_at": r.get::<_, Option<String>>(8)?,
        "note": r.get::<_, Option<String>>(9)?,
    }))
}

const COLS: &str = "id, status, summary, base_version, created_by, surface, created_at, decided_by, decided_at, note, report";

fn mark_updating(change: &mut Value, live: Option<i64>) {
    if let Some(live) = live {
        if change["status"] == "proposed" && change["base_version"].as_i64() != Some(live) {
            change["updating"] = json!(true);
        }
    }
}

fn stored_report(r: &crate::db::Row, column: usize) -> Result<Value, crate::db::DbErr> {
    Ok(r.get::<_, Option<String>>(column)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null))
}

fn report_with_invariants(r: &crate::db::Row, yaml_column: usize) -> Result<Value, crate::db::DbErr> {
    let mut report = stored_report(r, 10)?;
    if report.is_object() && report.get("_has_invariants").is_none() {
        // Reports written before this flag still have the proposed YAML.
        if let Ok(contract) = serde_yaml::from_str(&r.get::<_, String>(yaml_column)?) {
            report["_has_invariants"] = json!(has_invariants(&contract));
        }
    }
    Ok(report)
}

pub fn get(db: &Connection, id: &str) -> Result<Value, ApiErr> {
    get_with_contract(db, id, true)
}

pub fn get_with_contract(db: &Connection, id: &str, with_contract: bool) -> Result<Value, ApiErr> {
    refresh_waiting_reports(db);
    let extra = if with_contract { ", yaml, cases" } else { ", yaml" };
    let available = crate::cases::available();
    let live = if available { ", (SELECT MAX(version) FROM _contract_versions)" } else { "" };
    db.query_row(&format!("SELECT {}{}{} FROM _changes WHERE id = ?1", COLS, extra, live), params![id], |r| {
        let mut v = change_fields(r)?;
        v["report"] = report_with_invariants(r, 11)?;
        if with_contract {
            v["contract"] = json!(r.get::<_, String>(11)?);
            v["cases"] = json!(r.get::<_, Option<String>>(12)?.and_then(|t| serde_json::from_str::<Value>(&t).ok()));
        }
        if available {
            mark_updating(&mut v, r.get(if with_contract { 13 } else { 12 })?);
        }
        Ok(v)
    }).map_err(|_| (404, "not_found", format!("change `{}` not found", id), None))
}

/// Refresh and store reports for waiting changes on the live version that
/// predate `already_true`, keeping their contract-test lines. The SQL text
/// check selects candidate IDs before any contract YAML is loaded. The parsed
/// report determines whether a candidate needs refreshing.
fn refresh_waiting_reports(db: &Connection) {
    let Ok(mut st) = db.prepare(
        r#"SELECT id FROM _changes WHERE status = 'proposed'
           AND base_version = (SELECT MAX(version) FROM _contract_versions)
           AND report NOT LIKE '%"already!_true":%' ESCAPE '!'"#,
    ) else { return };
    let Ok(waiting) = st.query_map([], |r| r.get::<_, String>(0)) else { return };
    if waiting.as_slice().is_empty() {
        return;
    }
    let Ok((live, live_yaml)) = db.query_row(
        "SELECT version, yaml FROM _contract_versions ORDER BY version DESC LIMIT 1",
        [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
    ) else { return };
    let Ok(cur) = parse_and_check(&live_yaml) else { return };
    for id in waiting.flatten() {
        let Ok((yaml, old_text)) = db.query_row(
            "SELECT yaml, report FROM _changes WHERE id = ?1 AND status = 'proposed' AND base_version = ?2",
            params![id, live], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        ) else { continue };
        let Ok(old_rep) = serde_json::from_str::<Value>(&old_text) else { continue };
        if old_rep.get("already_true").is_some() {
            continue;
        }
        let Ok(new) = parse_and_check(&yaml) else { continue };
        let mut rep = report(db, &cur, &new);
        let tests: Vec<Value> = old_rep["impact"].as_array().into_iter().flatten().filter(|l| l.as_str().is_some_and(|s| s.contains(" contract tests "))).cloned().collect();
        if let Some(impact) = rep.get_mut("impact").and_then(|i| i.as_array_mut()) {
            impact.splice(0..0, tests);
        }
        for key in ["tests", "tests_removed", "cases_changed", "rebased"] {
            if let Some(v) = old_rep.get(key) {
                rep[key] = v.clone();
            }
        }
        let _ = db.execute(
            "UPDATE _changes SET report = ?1 WHERE id = ?2 AND status = 'proposed' AND base_version = ?3
             AND report = ?4 AND base_version = (SELECT MAX(version) FROM _contract_versions)",
            params![rep.to_string(), id, live, old_text],
        );
    }
}

pub fn list_sql(with_report: bool) -> String {
    let extra = if with_report { ", yaml" } else {
        ", (SELECT version FROM _contract_versions WHERE change_id = _changes.id ORDER BY version DESC LIMIT 1)"
    };
    format!("SELECT {}{} FROM _changes ORDER BY {} LIMIT ?1 OFFSET ?2", COLS, extra, LIST_ORDER)
}

pub fn list(db: &Connection, limit: i64, offset: i64, with_report: bool) -> Result<Value, ApiErr> {
    if with_report {
        refresh_waiting_reports(db);
    }
    db.read_snapshot(|| {
        let total: i64 = db.query_row("SELECT COUNT(*) FROM _changes", [], |r| r.get(0)).map_err(crate::dberr)?;
        let live = if crate::cases::available() {
            db.query_row("SELECT MAX(version) FROM _contract_versions", [], |r| r.get(0)).map_err(crate::dberr)?
        } else {
            None
        };
        let mut st = db.prepare(&list_sql(with_report)).map_err(crate::dberr)?;
        let items = st.query_map(params![limit, offset], |r| {
            let mut v = change_fields(r)?;
            mark_updating(&mut v, live);
            if with_report {
                v["report"] = report_with_invariants(r, 11)?;
            } else {
                let report = stored_report(r, 10)?;
                v["version"] = json!(r.get::<_, Option<i64>>(11)?);
                v["class"] = json!(report["class"].as_str());
                let tests = &report["tests"];
                v["tests"] = match (tests["passed"].as_u64(), tests["failed"].as_u64()) {
                    (Some(passed), Some(failed)) => json!({"passed": passed, "failed": failed}),
                    _ => Value::Null,
                };
            }
            Ok(v)
        }).map_err(crate::dberr)?.collect::<Result<Vec<_>, _>>().map_err(crate::dberr)?;
        let next = offset + items.len() as i64;
        let mut page = json!({"items": items, "total": total, "limit": limit, "offset": offset});
        if next < total {
            page["next_offset"] = json!(next);
        }
        Ok(page)
    }).map_err(crate::dberr)?
}

/// `validate`, with the results of the contract tests (`cases`, or those kept
/// with the live version) on the proposed contract. A failing test warns; it
/// does not refuse the change: an admin decides.
pub fn validate_with_tests(db: &Connection, cur: &Value, yaml: &str, cases: Option<&[Value]>, all_data: bool) -> Result<Value, ApiErr> {
    let viewer = validation_viewer(all_data);
    validate_on_base(db, cur, yaml, cases, &proposal_base(db)?, &viewer)
}

pub(crate) fn validate_request(db: &Connection, cur: &Value, body: &serde_json::Map<String, Value>, actor: &Actor) -> Result<Value, ApiErr> {
    let base = proposal_base(db)?;
    let cases = crate::cases_in(body)?;
    let yaml = edits_on(body, base.version, base.yaml.as_deref())?;
    validate_on_base(db, cur, &yaml, cases.as_deref(), &base, actor)
}

fn validate_on_base(db: &Connection, cur: &Value, yaml: &str, cases: Option<&[Value]>, base: &ProposalBase, actor: &Actor) -> Result<Value, ApiErr> {
    let new = parse_and_check(yaml).map_err(invalid)?;
    let live = base.contract()?;
    let live = live.as_ref().unwrap_or(cur);
    let errors = proposed_template_errors(db, live, &new, Some(actor))?;
    let report = report_with_tests(proposal_report(db, live, &new, errors), &new, cases, &read_cases(base.cases.as_deref())?)?;
    Ok(report_for(report, actor.all_data))
}

fn proposal_report(db: &Connection, live: &Value, proposed: &Value, template_errors: Vec<String>) -> Value {
    let mut rep = report(db, live, proposed);
    if crate::documents::has_record_templates(proposed) {
        rep["_template_check"] = json!({
            "errors": template_errors,
        });
    }
    rep
}

fn report_with_tests(mut rep: Value, new: &Value, cases: Option<&[Value]>, kept: &[Value]) -> Result<Value, ApiErr> {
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
    let cases = cases.unwrap_or(kept);
    if !cases.is_empty() && !crate::cases::available() {
        rep["tests"] = json!({"not_run": "contract tests cannot run on this server (no scratch database); run them with `keelson test`"});
    } else if !cases.is_empty() {
        let tests = crate::cases::run_for_report(new, cases);
        let failed: Vec<&str> = tests["results"].as_array().into_iter().flatten().filter(|r| r["passed"] != json!(true)).filter_map(|r| r["name"].as_str()).collect();
        if !failed.is_empty() {
            let line = format!("{} of {} contract tests fail on the proposed contract: {}", failed.len(), cases.len(), failed.join("; "));
            if let Some(i) = rep.get_mut("impact").and_then(|i| i.as_array_mut()) {
                i.insert(0, json!(line));
            }
        }
        rep["tests"] = tests;
    }
    if cases != kept {
        rep["cases_changed"] = json!(true);
    }
    Ok(rep)
}

pub fn propose(db: &Connection, cur: &Value, yaml: &str, summary: &str, actor: &str, surface: &str) -> Result<Value, ApiErr> {
    propose_with_cases(db, cur, yaml, summary, actor, surface, None)
}

/// `propose`, carrying contract tests (`cases`): they replace the kept ones when it is approved.
pub fn propose_with_cases(db: &Connection, cur: &Value, yaml: &str, summary: &str, actor: &str, surface: &str, cases: Option<Vec<Value>>) -> Result<Value, ApiErr> {
    store_proposal(db, cur, yaml, summary, actor, surface, cases, proposal_base(db)?, None)
}

pub(crate) fn propose_request(db: &Connection, cur: &Value, body: &serde_json::Map<String, Value>, actor: &Actor, surface: &str) -> Result<Value, ApiErr> {
    let base = proposal_base(db)?;
    let yaml = edits_on(body, base.version, base.yaml.as_deref())?;
    let cases = crate::cases_in(body)?;
    let summary = body.get("summary").and_then(Value::as_str).unwrap_or("");
    store_proposal(db, cur, &yaml, summary, &actor.name, surface, cases, base, Some(actor))
}

fn store_proposal(db: &Connection, cur: &Value, yaml: &str, summary: &str, actor: &str, surface: &str, cases: Option<Vec<Value>>, base: ProposalBase, viewer: Option<&Actor>) -> Result<Value, ApiErr> {
    let kept = read_cases(base.cases.as_deref())?;
    let new = parse_and_check(yaml).map_err(invalid)?;
    let live = base.contract()?;
    let live = live.as_ref().unwrap_or(cur);
    let errors = proposed_template_errors(db, live, &new, viewer)?;
    let rep = report_with_tests(proposal_report(db, live, &new, errors), &new, cases.as_deref(), &kept)?;
    if rep["class"] == "none" && rep.get("cases_changed").is_none() {
        return Err((422, "no_change", "the proposed contract is identical to the live contract".to_string(), None));
    }
    let id = format!("chg_{}", crate::new_id());
    let base_cases = cases.as_ref().map(|_| Value::Array(kept).to_string());
    db.execute(
        "INSERT INTO _changes (id, status, summary, yaml, base_version, report, created_by, surface, created_at, cases, base_cases) VALUES (?1, 'proposed', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![id, summary, yaml, base.version, rep.to_string(), actor, surface, now(), cases.map(|c| Value::Array(c).to_string()), base_cases],
    )
    .map_err(crate::dberr)?;
    crate::audit(db, "_change", &id, "propose");
    // Tell owners when a proposal is waiting for their decision.
    let what = if summary.trim().is_empty() { "No summary given." } else { summary.trim() };
    crate::push::notify_admins(db, &id, "Contract change to review", &format!("{} (proposed by {})", what, actor), "#/Changes");
    Ok(change_for(get(db, &id)?, viewer.is_none_or(|actor| actor.all_data)))
}

fn read_cases(text: Option<&str>) -> Result<Vec<Value>, ApiErr> {
    text.map(|t| serde_json::from_str(t).map_err(|e| (500, "db_error", format!("cannot read the stored contract tests: {e}"), None)))
        .transpose().map(|cases| cases.unwrap_or_default())
}

fn case_name(case: &Value) -> &str {
    case["name"].as_str().unwrap_or("")
}

fn merge_case_lists(base: &[Value], live: &[Value], proposed: &[Value]) -> Result<Vec<Value>, String> {
    use std::collections::{HashMap, HashSet};
    fn by_name(cases: &[Value]) -> HashMap<&str, &Value> {
        cases.iter().map(|c| (case_name(c), c)).collect()
    }
    let (before, current, wanted) = (by_name(base), by_name(live), by_name(proposed));
    let mut seen = HashSet::new();
    let mut merged = vec![];
    for name in live.iter().chain(proposed).chain(base).map(case_name).filter(|n| seen.insert(*n)) {
        let (b, l, p) = (before.get(name), current.get(name), wanted.get(name));
        let take = if p == b || p == l {
            l
        } else if l == b {
            p
        } else {
            return Err(format!("both change the contract test \"{name}\""));
        };
        if let Some(c) = take {
            merged.push((*c).clone());
        }
    }
    Ok(merged)
}

const ALREADY_LIVE: &str = "everything in this change is already in the live contract";

enum Rebase {
    Ready { yaml: String, cases: Option<Vec<Value>>, report: Value },
    Stale(String),
}

pub struct Prepared {
    id: String,
    summary: Option<String>,
    base: Option<i64>,
    live: i64,
    live_cases: Option<String>,
    result: Rebase,
}

/// Waiting changes and the version they need, oldest first.
pub fn rebase_needed(db: &Connection) -> Result<Vec<(String, i64)>, ApiErr> {
    if !crate::cases::available() {
        return Ok(vec![]);
    }
    let mut st = db.prepare("SELECT c.id, live.version FROM _changes c
        CROSS JOIN (SELECT MAX(version) AS version FROM _contract_versions) live
        WHERE c.status = 'proposed' AND live.version IS NOT NULL
          AND c.base_version IS DISTINCT FROM live.version
        ORDER BY c.created_at ASC, c.id ASC").map_err(crate::dberr)?;
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(crate::dberr)?
        .collect::<Result<_, _>>().map_err(crate::dberr)
}

struct RestoreClock(Option<keelson_engine::Clock>);

impl Drop for RestoreClock {
    fn drop(&mut self) {
        keelson_engine::set_clock(self.0);
    }
}

/// Merge, validate and test a waiting change without writing to the live database.
pub fn prepare_rebase(db: &Connection, id: &str) -> Result<Option<Prepared>, ApiErr> {
    prepare_rebase_for(db, id, None)
}

/// Skip work if the live version moved since the host picked the change.
pub fn prepare_rebase_at(db: &Connection, id: &str, live: i64) -> Result<Option<Prepared>, ApiErr> {
    prepare_rebase_for(db, id, Some(live))
}

fn prepare_rebase_for(db: &Connection, id: &str, expected_live: Option<i64>) -> Result<Option<Prepared>, ApiErr> {
    if !crate::cases::available() {
        return Ok(None);
    }
    let row = db.query_row(
        "SELECT c.summary, c.base_version, c.yaml, c.cases, c.base_cases, c.report,
                base.yaml, base.cases, live.version, live.yaml, live.cases
         FROM _changes c
         LEFT JOIN _contract_versions base ON base.version = c.base_version
         JOIN _contract_versions live ON live.version = (SELECT MAX(version) FROM _contract_versions)
         WHERE c.id = ?1 AND c.status = 'proposed' AND c.base_version IS DISTINCT FROM live.version",
        params![id], |r| Ok((
            r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, stored_report(r, 5)?,
            r.get::<_, Option<String>>(6)?, r.get::<_, Option<String>>(7)?,
            r.get::<_, i64>(8)?, r.get::<_, String>(9)?, r.get::<_, Option<String>>(10)?,
        )),
    ).optional().map_err(crate::dberr)?;
    let Some((summary, base, proposed_yaml, proposed_cases, base_cases, old_report,
              base_yaml, version_cases, live, live_yaml, live_cases)) = row else { return Ok(None) };
    if expected_live.is_some_and(|v| v != live) {
        return Ok(None);
    }
    let prepare = || -> Result<Rebase, ApiErr> {
        let Some(base_yaml) = base_yaml else {
            return Ok(Rebase::Stale("the contract version this change was based on is missing".into()));
        };
        let yaml = match crate::merge3::merge(&base_yaml, &live_yaml, &proposed_yaml) {
            Ok(yaml) => yaml,
            Err(e) => return Ok(Rebase::Stale(e.to_string())),
        };
        let new = match parse_and_check(&yaml) {
            Ok(new) => new,
            Err(errs) => return Ok(Rebase::Stale(format!("the merged contract is invalid: {}", errs.join("; ")))),
        };
        let cur = parse_and_check(&live_yaml).map_err(invalid)?;
        let errors = live_template_errors(db, &cur, &new, None)?;
        if !errors.is_empty() {
            return Ok(template_stale(errors));
        }
        let kept = read_cases(live_cases.as_deref())?;
        let cases = if let Some(raw) = proposed_cases.as_deref() {
            let before = read_cases(base_cases.as_deref().or(version_cases.as_deref()))?;
            let wanted = read_cases(Some(raw))?;
            match merge_case_lists(&before, &kept, &wanted) {
                Ok(cases) => Some(cases),
                Err(reason) => return Ok(Rebase::Stale(reason)),
            }
        } else {
            None
        };
        if new == cur && cases.as_deref().unwrap_or(&kept) == kept {
            return Ok(Rebase::Stale(ALREADY_LIVE.into()));
        }
        let _clock = RestoreClock(keelson_engine::clock());
        crate::set_clock(&cur);
        let errors = template_errors(db, Some(&cur), &new)?;
        let mut report = report_with_tests(proposal_report(db, &cur, &new, errors), &new, cases.as_deref(), &kept)?;
        let from = old_report["rebased"]["from"].as_i64().or(base);
        report["rebased"] = json!({"from": from, "to": live});
        Ok(Rebase::Ready { yaml, cases, report })
    };
    let result = prepare()?;
    Ok(Some(Prepared { id: id.into(), summary, base, live, live_cases, result }))
}

/// Store a rebase only while its proposal and tested version are still current.
pub fn commit_rebase(db: &Connection, prepared: Prepared) -> Result<bool, ApiErr> {
    let Prepared { id, summary, base, live, live_cases, result } = prepared;
    const GUARD: &str = "WHERE id = ?1 AND status = 'proposed' AND base_version IS NOT DISTINCT FROM ?2
        AND (SELECT MAX(version) FROM _contract_versions) = ?3
        AND (SELECT cases FROM _contract_versions WHERE version = ?3) IS NOT DISTINCT FROM ?4";
    db.transaction(|| {
        // A template might have started to apply while the merged cases ran.
        let result = if let Rebase::Ready { yaml, .. } = &result {
            let proposed = parse_and_check(yaml).map_err(invalid)?;
            crate::documents::lock_template_writes(db, &proposed)?;
            let live = live_template_contract(db, &proposed);
            let errors = match &live {
                Some(live) => live_template_errors(db, live, &proposed, None)?,
                None => Vec::new(),
            };
            if errors.is_empty() { result } else { template_stale(errors) }
        } else {
            result
        };
        if db.is_postgres() {
            // Keep version and case writes outside the guarded update's transaction.
            db.execute_batch("LOCK TABLE _contract_versions IN SHARE MODE").map_err(crate::dberr)?;
        }
        let (written, action, notice) = match result {
            Rebase::Ready { yaml, cases, report } => {
                let base_cases = if cases.is_some() {
                    Some(live_cases.clone().unwrap_or_else(|| "[]".into()))
                } else {
                    None
                };
                let written = db.execute(
                    &format!("UPDATE _changes SET base_version = ?3, yaml = ?5, cases = ?6, report = ?7, base_cases = ?8 {GUARD}"),
                    params![id, base, live, live_cases, yaml, cases.map(|c| Value::Array(c).to_string()), report.to_string(), base_cases],
                ).map_err(crate::dberr)?;
                (written, format!("rebase v{} -> v{live}", base.unwrap_or_default()), None)
            }
            Rebase::Stale(reason) => {
                let written = db.execute(
                    &format!("UPDATE _changes SET status = 'stale', decided_at = ?5, note = ?6 {GUARD}"),
                    params![id, base, live, live_cases, now(), reason],
                ).map_err(crate::dberr)?;
                let reason = if template_note(&reason).is_some() { TEMPLATE_CHANGE_REFUSAL } else { &reason };
                let notice = (reason != ALREADY_LIVE).then(|| {
                    let what = summary.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("No summary given");
                    format!("{what}: {}. Ask for it to be proposed again.", reason.trim_end_matches('.'))
                });
                (written, format!("stale: {reason}"), notice)
            }
        };
        if written == 0 {
            return Ok(false);
        }
        let ctx = crate::ctx();
        let ip = crate::client_ip();
        let reliable = crate::throttle_ip().is_some();
        crate::set_ctx("keelson", "rebase");
        crate::set_client_ip(None, false);
        let audited = crate::audit_checked(db, "_change", &id, &action);
        crate::set_ctx(&ctx.0, &ctx.1);
        crate::set_client_ip(ip, reliable);
        audited?;
        if let Some(body) = notice {
            crate::push::notify_admins_checked(db, &format!("{id}-stale"), "Contract change could not be updated", &body, "#/Changes")?;
        }
        Ok(true)
    }).map_err(crate::dberr)?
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

/// Apply a proposal that has never been rebased. Returns (change, new contract)
/// for the caller to hot-swap.
pub fn approve(db: &Connection, contract_path: &str, id: &str, actor: &str) -> Result<(Value, Value), ApiErr> {
    approve_with_report(db, contract_path, id, actor, "")
}

pub(crate) fn approve_with_report(db: &Connection, contract_path: &str, id: &str, actor: &str, body: &str) -> Result<(Value, Value), ApiErr> {
    let _lock = VersionLock::take(db).map_err(crate::dberr)?;
    let chg = get(db, id)?;
    if chg["status"] != "proposed" {
        return Err((409, "not_pending", format!("change is already {}", chg["status"].as_str().unwrap_or("?")), None));
    }
    let base = chg["base_version"].as_i64();
    let rebased = chg["report"].get("rebased").is_some();
    let trimmed = body.trim();
    let approval = if trimmed.is_empty() || (rebased && trimmed == "null") {
        None
    } else {
        Some(crate::parse_body(body)?)
    };
    if let Some(version) = approval.as_ref().and_then(|b| b.get("base_version")) {
        let number = version.as_number().ok_or((422, "invalid_base_version", "base_version must be a contract version number".into(), Some("base_version".into())))?;
        let seen = number.as_i64().or_else(|| {
            let n = number.as_f64().filter(|_| number.is_f64())?;
            (n.fract() == 0.0 && n >= i64::MIN as f64 && n < i64::MAX as f64).then_some(n as i64)
        });
        if seen.is_none() || seen != base {
            let version = base.map_or_else(|| "unknown".to_string(), |v| v.to_string());
            return Err((409, "change_updated", format!("this change was updated to contract version {version} after you opened it: read its report again, then approve"), None));
        }
    } else if rebased {
        return Err((409, "change_updated", "This change was updated. Reload the change, read its report again, and approve with its base_version.".into(), None));
    }
    if base != Some(current_version(db)) {
        if crate::cases::available() {
            return Err((409, "change_updating", "another change went live after this one was proposed; this one is being updated to the live contract and tested again. Try again in a minute.".into(), None));
        }
        let _ = db.execute("UPDATE _changes SET status = 'stale', decided_at = ?2 WHERE id = ?1", params![id, now()]);
        return Err((409, "stale_change", "the live contract changed after this was proposed; propose it again against the current contract".to_string(), None));
    }
    let yaml = chg["contract"].as_str().unwrap_or("").to_string();
    let new = parse_and_check(&yaml).map_err(invalid)?;
    let live = live_template_contract(db, &new);
    check_templates(db, live.as_ref(), &new)?;
    crate::ensure_tables(db, &new).map_err(|e| (500, "db_error", e, None))?;
    write_contract(contract_path, &yaml)?;
    let cases = chg.get("cases").filter(|c| c.is_array()).map(Value::to_string);
    let v = insert_version(db, &yaml, actor, Some(id), chg["summary"].as_str().unwrap_or(""), cases.as_deref(), cases.is_none())
        .map_err(|e| (500, "db_error", e, None))?;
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
    let _lock = VersionLock::take(db).map_err(crate::dberr)?;
    let (yaml, cases) = db
        .query_row("SELECT yaml, cases FROM _contract_versions WHERE version = ?1", params![version],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))
        .map_err(|_| (404, "not_found", format!("contract version {} not found", version), None))?;
    if version == current_version(db) {
        return Err((409, "no_change", "that version is already live".to_string(), None));
    }
    let new = parse_and_check(&yaml).map_err(invalid)?;
    let live = live_template_contract(db, &new);
    check_templates(db, live.as_ref(), &new)?;
    crate::ensure_tables(db, &new).map_err(|e| (500, "db_error", e, None))?;
    write_contract(contract_path, &yaml)?;
    let v = insert_version(db, &yaml, actor, None, &format!("rollback to v{}", version), cases.as_deref(), false)
        .map_err(|e| (500, "db_error", e, None))?;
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
