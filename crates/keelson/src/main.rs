mod access;
mod auth;
mod db;
mod changes;
mod mcp;
mod oauth;
mod openapi;
mod service;
mod users;

use auth::{Actor, Scope};
use db::Db as Connection;
use std::cell::RefCell;
use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

type ApiErr = (u16, &'static str, String, Option<String>);

/// One running workspace: database, live contract, and where the contract lives.
pub struct App {
    pub db: Connection,
    pub contract: Value,
    pub contract_path: String,
    pub throttle: users::Throttle,
}

thread_local! {
    /// Who is acting and through which surface, for the audit log.
    static CTX: RefCell<(String, String)> = RefCell::new(("local".to_string(), "cli".to_string()));
}

pub fn set_ctx(actor: &str, surface: &str) {
    CTX.with(|c| *c.borrow_mut() = (actor.to_string(), surface.to_string()));
}

/// Current time as ISO 8601 UTC with milliseconds, e.g. 2026-11-28T02:41:07.123Z.
fn now() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let (secs, ms) = (d.as_secs() as i64, d.subsec_millis());
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", year, month, day, rem / 3600, rem % 3600 / 60, rem % 60, ms)
}

fn new_id() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{:x}{:x}", d.as_nanos(), std::process::id())
}

/// Built-in templates (embedded) plus any `templates/<id>/contract.yaml` on disk.
fn template_text(id: &str) -> Option<String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    std::fs::read_to_string(format!("templates/{}/contract.yaml", id)).ok().or_else(|| match id {
        "crm" => Some(include_str!("../../../templates/crm/contract.yaml").to_string()),
        "empty" => Some(include_str!("../../../templates/empty/contract.yaml").to_string()),
        _ => None,
    })
}

fn template_ids() -> Vec<String> {
    let mut ids = vec!["crm".to_string(), "empty".to_string()];
    if let Ok(rd) = std::fs::read_dir("templates") {
        for e in rd.flatten() {
            let id = e.file_name().to_string_lossy().to_string();
            if e.path().join("contract.yaml").is_file() && !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids.sort_by_key(|i| (i == "empty", i.clone())); // "empty" always last
    ids
}

fn template_list() -> Value {
    let items: Vec<Value> = template_ids()
        .iter()
        .filter_map(|id| {
            let c = serde_yaml::from_str::<Value>(&template_text(id)?).ok()?;
            let ents: Vec<String> = c.get("entities").and_then(|e| e.as_object()).map(|m| m.keys().cloned().collect()).unwrap_or_default();
            Some(json!({
                "id": id,
                "title": c["app"]["title"].as_str().unwrap_or(id),
                "description": c["app"]["description"].as_str().unwrap_or(""),
                "entities": ents,
                "empty": ents.is_empty(),
            }))
        })
        .collect();
    json!({ "items": items })
}

fn ensure_tables(db: &Connection, contract: &Value) -> Result<(), String> {
    // PostgreSQL has no implicit row order, so the audit log gets its own counter there
    let mut ddl = String::from(if db.is_postgres() {
        "CREATE TABLE IF NOT EXISTS _audit (seq BIGSERIAL PRIMARY KEY, entity TEXT, record_id TEXT, action TEXT, at TEXT, actor TEXT, surface TEXT);"
    } else {
        "CREATE TABLE IF NOT EXISTS _audit (entity TEXT, record_id TEXT, action TEXT, at TEXT, actor TEXT, surface TEXT);"
    });
    // databases created before actor/surface existed
    if !db.is_postgres() {
        let _ = db.execute("ALTER TABLE _audit ADD COLUMN actor TEXT", params![]);
        let _ = db.execute("ALTER TABLE _audit ADD COLUMN surface TEXT", params![]);
    }
    if let Some(ents) = contract.get("entities").and_then(|e| e.as_object()) {
        for name in ents.keys() {
            ddl.push_str(&format!(
                "CREATE TABLE IF NOT EXISTS \"{}\" (id TEXT PRIMARY KEY, data TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1, created_at TEXT, updated_at TEXT);",
                name
            ));
        }
    }
    db.execute_batch(&ddl).map_err(|e| format!("schema: {}", e))
}

/// Setup mode only: write the chosen template as the workspace contract and load it.
fn create_workspace(db: &Connection, contract_path: &str, body: &str) -> Result<Value, ApiErr> {
    let b = parse_body(body)?;
    let id = b.get("template").and_then(|v| v.as_str()).unwrap_or("");
    let text = template_text(id).ok_or((422, "unknown_template", format!("unknown template `{}`", id), Some("template".to_string())))?;
    let c = serde_yaml::from_str::<Value>(&text).map_err(|e| (422, "invalid_template", e.to_string(), None))?;
    let errs = check_contract(&c);
    if !errs.is_empty() {
        return Err((422, "invalid_template", errs.join("; "), None));
    }
    if let Some(dir) = std::path::Path::new(contract_path).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // create_new: never overwrite an existing contract
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(contract_path)
        .map_err(|e| (409, "workspace_exists", format!("cannot create {}: {}", contract_path, e), None))?;
    f.write_all(text.as_bytes()).map_err(|e| (500, "io_error", e.to_string(), None))?;
    ensure_tables(db, &c).map_err(|e| (500, "db_error", e, None))?;
    changes::record_version(db, &text, "setup", None, &format!("created from template `{}`", id)).map_err(|e| (500, "db_error", e, None))?;
    audit(db, "_workspace", id, "create_from_template");
    Ok(c)
}

fn check_contract(c: &Value) -> Vec<String> {
    let mut errs = vec![];
    match c.get("entities").and_then(|e| e.as_object()) {
        None => errs.push("missing `entities` map".to_string()),
        Some(ents) => {
            for (name, def) in ents {
                if !name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') || name.is_empty() {
                    errs.push(format!("entity `{}`: name must be alphanumeric", name));
                }
                match def.get("fields").and_then(|f| f.as_object()) {
                    None => errs.push(format!("entity `{}`: missing `fields` map", name)),
                    Some(fields) => {
                        for (fname, fdef) in fields {
                            let t = fdef.get("type").and_then(|t| t.as_str());
                            match t {
                                None => errs.push(format!("{}.{}: missing `type`", name, fname)),
                                Some(t) if !["text", "number", "money", "date", "enum", "ref", "bool", "user"].contains(&t) => {
                                    errs.push(format!("{}.{}: unknown type `{}` (use text, number, money, date, enum, ref, bool or user)", name, fname, t))
                                }
                                _ => {}
                            }
                            if fname.is_empty() || !fname.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') || fname.chars().next().map(|ch| ch.is_ascii_digit()).unwrap_or(false) {
                                errs.push(format!("{}.{}: a field name must be letters, digits and '_' and not start with a digit", name, fname));
                            }
                            if META.contains(&fname.as_str()) {
                                errs.push(format!("{}.{}: `{}` is a reserved name", name, fname, fname));
                            }
                            if t == Some("enum") && fdef.get("values").and_then(|v| v.as_array()).is_none() {
                                errs.push(format!("{}.{}: enum needs `values` list", name, fname));
                            }
                            if t == Some("ref") {
                                let target = fdef.get("entity").and_then(|v| v.as_str()).unwrap_or("");
                                if !ents.contains_key(target) {
                                    errs.push(format!("{}.{}: ref to unknown entity `{}`", name, fname, target));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    errs
}

/// What to call a field in a message: its `label` if the contract gives one.
fn label(name: &str, fdef: &Value) -> String {
    match fdef.get("label").and_then(|l| l.as_str()) {
        Some(l) if !l.is_empty() => l.to_string(),
        _ => format!("`{}`", name),
    }
}

/// A real calendar date in YYYY-MM-DD form.
fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) {
        return false;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<u32>().unwrap_or(0);
    let (y, m, d) = (n(0..4), n(5..7), n(8..10));
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    d >= 1 && d <= days
}

/// Fields marked `unique: true` must not repeat across records of the entity.
fn check_unique(db: &Connection, ent: &str, edef: &Value, data: &Map<String, Value>, own_id: Option<&str>) -> Result<(), ApiErr> {
    let Some(fields) = edef.get("fields").and_then(|f| f.as_object()) else { return Ok(()) };
    for (name, def) in fields {
        if !def.get("unique").and_then(|u| u.as_bool()).unwrap_or(false) {
            continue;
        }
        let Some(v) = data.get(name).filter(|v| !v.is_null() && v.as_str() != Some("")) else { continue };
        let clash: i64 = db
            .query_row(
                &format!("SELECT COUNT(*) FROM \"{}\" WHERE {} AND id != ?3", ent, db.json_equals("data", 1, 2)),
                params![db.json_key(name), v.to_string(), own_id.unwrap_or("")],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if clash > 0 {
            return Err((422, "not_unique", format!("{} must be unique: another {} already has {}", label(name, def), ent, v), Some(name.clone())));
        }
    }
    Ok(())
}

fn validate(edef: &Value, input: &Map<String, Value>, base: Option<Map<String, Value>>) -> Result<Map<String, Value>, ApiErr> {
    let empty = Map::new();
    let fields = edef.get("fields").and_then(|f| f.as_object()).unwrap_or(&empty);
    let creating = base.is_none();
    let mut out = base.unwrap_or_default();
    for (k, v) in input {
        if k == "id" || k == "version" || k == "created_at" || k == "updated_at" {
            continue;
        }
        if !fields.contains_key(k) {
            return Err((422, "unknown_field", format!("unknown field `{}`", k), Some(k.clone())));
        }
        out.insert(k.clone(), v.clone());
    }
    for (k, fdef) in fields {
        if creating && !out.contains_key(k) {
            if let Some(d) = fdef.get("default") {
                out.insert(k.clone(), d.clone());
            }
        }
        let val = out.get(k).cloned().unwrap_or(Value::Null);
        let missing = val.is_null() || val.as_str().map(|s| s.is_empty()).unwrap_or(false);
        if missing {
            if fdef.get("required").and_then(|r| r.as_bool()).unwrap_or(false) {
                return Err((422, "required", format!("{} is required", label(k, fdef)), Some(k.clone())));
            }
            continue;
        }
        match fdef.get("type").and_then(|t| t.as_str()).unwrap_or("text") {
            "enum" => {
                let ok = fdef.get("values").and_then(|v| v.as_array()).map(|a| a.contains(&val)).unwrap_or(false);
                if !ok {
                    let allowed: Vec<String> = fdef.get("values").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                    return Err((422, "invalid_enum", format!("{} must be one of: {}", label(k, fdef), allowed.join(", ")), Some(k.clone())));
                }
            }
            "number" | "money" => {
                if !val.is_number() {
                    return Err((422, "invalid_number", format!("{} must be a number", label(k, fdef)), Some(k.clone())));
                }
            }
            "date" => {
                if !val.as_str().map(is_iso_date).unwrap_or(false) {
                    return Err((422, "invalid_date", format!("{} must be a date written as YYYY-MM-DD", label(k, fdef)), Some(k.clone())));
                }
            }
            "bool" => {
                if !val.is_boolean() {
                    return Err((422, "invalid_bool", format!("{} must be true or false", label(k, fdef)), Some(k.clone())));
                }
            }
            "text" => {
                if !val.is_string() {
                    return Err((422, "invalid_text", format!("{} must be text", label(k, fdef)), Some(k.clone())));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn record(id: &str, version: i64, created: &str, updated: &str, data: &str) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(id));
    m.insert("version".into(), json!(version));
    m.insert("created_at".into(), json!(created));
    m.insert("updated_at".into(), json!(updated));
    if let Ok(Value::Object(d)) = serde_json::from_str::<Value>(data) {
        for (k, v) in d {
            m.insert(k, v);
        }
    }
    Value::Object(m)
}

fn get_one(db: &Connection, ent: &str, id: &str) -> Result<Value, ApiErr> {
    db.query_row(
        &format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE id = ?1", ent),
        params![id],
        |r| {
            Ok(record(
                &r.get::<_, String>(0)?,
                r.get(1)?,
                &r.get::<_, String>(2)?,
                &r.get::<_, String>(3)?,
                &r.get::<_, String>(4)?,
            ))
        },
    )
    .map_err(|_| (404, "not_found", format!("{} `{}` not found", ent, id), None))
}

const META: [&str; 4] = ["id", "version", "created_at", "updated_at"];

fn declared(edef: &Value, k: &str) -> bool {
    META.contains(&k) || edef.get("fields").and_then(|f| f.get(k)).is_some() || edef.get("computed").and_then(|f| f.get(k)).is_some()
}

/// Only fields the live contract declares are shown. Values of fields removed
/// from the contract stay in storage (never lose data) but are hidden.
fn visible(edef: &Value, mut rec: Value) -> Value {
    if let Value::Object(m) = &mut rec {
        m.retain(|k, _| declared(edef, k));
    }
    rec
}

fn audit(db: &Connection, ent: &str, id: &str, action: &str) {
    let (actor, surface) = CTX.with(|c| c.borrow().clone());
    let _ = db.execute(
        "INSERT INTO _audit (entity, record_id, action, at, actor, surface) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![ent, id, action, now(), actor, surface],
    );
}

fn dberr(e: db::DbErr) -> ApiErr {
    (400, "db_error", e.to_string(), None)
}

fn parse_body(body: &str) -> Result<Map<String, Value>, ApiErr> {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err((400, "bad_request", "body must be a JSON object".to_string(), None)),
    }
}

/// Engine rules on every write: lifecycle transition, computed fields, invariants.
/// Rollups: computed fields that total up child records, for example
/// `total: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: line_total } }`.
/// They are worked out from the children as they are now (each child's own
/// computed fields included), never from a stored copy.
fn apply_rollups(db: &Connection, contract: &Value, ent: &str, edef: &Value, id: Option<&str>, rec: &mut Value) {
    let Some(computed) = edef.get("computed").and_then(|c| c.as_object()) else { return };
    for (name, cdef) in computed {
        let Some(r) = cdef.get("rollup") else { continue };
        let child = r.get("entity").and_then(|e| e.as_str()).unwrap_or("");
        let via = r.get("via").and_then(|e| e.as_str()).unwrap_or("");
        let op = r.get("op").and_then(|e| e.as_str()).unwrap_or("count");
        let field = r.get("field").and_then(|e| e.as_str()).unwrap_or("");
        let cdef_child = contract.get("entities").and_then(|e| e.get(child)).cloned().unwrap_or(Value::Null);
        let mut values: Vec<f64> = vec![];
        let mut count = 0usize;
        if let (Some(id), false) = (id, cdef_child.is_null()) {
            let sql = format!("SELECT data FROM \"{}\" WHERE {} = ?2", child, db.json_text("data", 1));
            if let Ok(mut st) = db.prepare(&sql) {
                if let Ok(rows) = st.query_map(params![db.json_key(via), id], |r| r.get::<_, String>(0)) {
                    for data in rows.flatten() {
                        let Ok(mut c) = serde_json::from_str::<Value>(&data) else { continue };
                        keelson_engine::apply_computed(&cdef_child, &mut c);
                        count += 1;
                        if let Some(n) = c.get(field).and_then(|v| v.as_f64()) {
                            values.push(n);
                        }
                    }
                }
            }
        }
        let _ = ent;
        let out = match op {
            "count" => json!(count),
            "sum" => json!(values.iter().sum::<f64>()),
            "min" => values.iter().cloned().reduce(f64::min).map(|v| json!(v)).unwrap_or(Value::Null),
            "max" => values.iter().cloned().reduce(f64::max).map(|v| json!(v)).unwrap_or(Value::Null),
            "avg" if !values.is_empty() => json!(values.iter().sum::<f64>() / values.len() as f64),
            _ => Value::Null,
        };
        if let Some(o) = rec.as_object_mut() {
            o.insert(name.clone(), out);
        }
    }
}

/// A stored record as a caller should see it: rollups and computed fields
/// recalculated, and only the fields the live contract declares.
fn fresh(db: &Connection, contract: &Value, ent: &str, edef: &Value, mut rec: Value) -> Value {
    let id = rec.get("id").and_then(|i| i.as_str()).map(|s| s.to_string());
    apply_rollups(db, contract, ent, edef, id.as_deref(), &mut rec);
    keelson_engine::apply_computed(edef, &mut rec);
    visible(edef, rec)
}

/// With `lock_terminal: true` on a lifecycle, a record that has reached a
/// terminal state can no longer be edited or deleted.
fn check_locked(ent: &str, edef: &Value, cur: &Value) -> Result<(), ApiErr> {
    let Some(lc) = edef.get("lifecycle").filter(|l| l.is_object()) else { return Ok(()) };
    if lc.get("lock_terminal").and_then(|l| l.as_bool()) != Some(true) {
        return Ok(());
    }
    let field = lc.get("field").and_then(|f| f.as_str()).unwrap_or("");
    let state = cur.get(field).cloned().unwrap_or(Value::Null);
    if lc.get("terminal").and_then(|t| t.as_array()).map(|t| t.contains(&state)).unwrap_or(false) {
        return Err((409, "record_locked", format!("this {} is {} and can no longer be changed", ent, state.as_str().unwrap_or("final")), Some(field.to_string())));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn rules(db: &Connection, contract: &Value, ent: &str, id: Option<&str>, edef: &Value, old: Option<&Value>, data: Map<String, Value>) -> Result<Map<String, Value>, ApiErr> {
    let mut rec = Value::Object(data);
    // totals first, so guards and invariants can use them
    apply_rollups(db, contract, ent, edef, id, &mut rec);
    keelson_engine::apply_computed(edef, &mut rec);
    let mut v = keelson_engine::check_transition(edef, old, &rec);
    v.extend(keelson_engine::check_invariants(edef, &rec));
    if let Some(x) = v.into_iter().next() {
        let code = match x.code.as_str() {
            "transition_not_allowed" => "transition_not_allowed",
            "guard_failed" => "guard_failed",
            "invariant_failed" => "invariant_failed",
            "rule_error" => "rule_error",
            _ => "rule_violation",
        };
        return Err((422, code, x.message, x.field));
    }
    match rec {
        Value::Object(m) => Ok(m),
        _ => unreachable!(),
    }
}

/// A `ref` field must point at a record that exists.
fn check_refs(db: &Connection, edef: &Value, data: &Map<String, Value>) -> Result<(), ApiErr> {
    let Some(fields) = edef.get("fields").and_then(|f| f.as_object()) else { return Ok(()) };
    for (name, def) in fields {
        if def.get("type").and_then(|t| t.as_str()) != Some("ref") {
            continue;
        }
        let target = def.get("entity").and_then(|e| e.as_str()).unwrap_or("");
        match data.get(name) {
            None | Some(Value::Null) => {}
            Some(Value::String(id)) => {
                let found = db.query_row(&format!("SELECT 1 FROM \"{}\" WHERE id = ?1", target), params![id], |_| Ok(())).is_ok();
                if !found {
                    return Err((422, "invalid_reference", format!("`{}` must be the id of an existing {}; `{}` is not", name, target, id), Some(name.clone())));
                }
            }
            Some(_) => return Err((422, "invalid_reference", format!("`{}` must be the id of a {}", name, target), Some(name.clone()))),
        }
    }
    Ok(())
}

fn pct(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(v) => {
                    out.push(v);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// List filters from the query string: `?field=value` (exact match, repeatable)
/// and `?limit=N`. A filter on something that is not a field is an error, so a
/// typo cannot quietly return everything.
fn apply_query(edef: &Value, query: &str, items: Vec<Value>) -> Result<Vec<Value>, ApiErr> {
    let mut items = items;
    let mut limit: Option<usize> = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (pct(k), pct(v));
        if k == "limit" {
            limit = Some(v.parse().map_err(|_| (400, "bad_request", "limit must be a number".to_string(), Some("limit".to_string())))?);
            continue;
        }
        if !declared(edef, &k) {
            return Err((400, "unknown_filter", format!("cannot filter on `{}`: it is not a field", k), Some(k)));
        }
        items.retain(|r| match r.get(&k) {
            Some(Value::String(s)) => *s == v,
            Some(Value::Null) | None => v.is_empty(),
            Some(other) => other.to_string() == v,
        });
    }
    if let Some(n) = limit {
        items.truncate(n);
    }
    Ok(items)
}

fn denied(what: &str) -> ApiErr {
    (403, "not_allowed", format!("your role does not allow you to {}", what), None)
}

/// `type: user` fields must name a real account; `default: current_user` fills in whoever is acting.
fn check_users(db: &Connection, edef: &Value, data: &Map<String, Value>) -> Result<(), ApiErr> {
    for (name, def) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if def.get("type").and_then(|t| t.as_str()) != Some("user") {
            continue;
        }
        match data.get(name) {
            None | Some(Value::Null) => {}
            Some(Value::String(u)) if u.is_empty() || users::exists(db, u) => {}
            Some(v) => return Err((422, "invalid_user", format!("{} must be the user name of someone with an account; {} is not", label(name, def), v), Some(name.clone()))),
        }
    }
    Ok(())
}

fn handle(db: &Connection, contract: &Value, actor: &Actor, method: &str, path: &str, body: &str) -> Result<(u16, Value), ApiErr> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if parts.len() < 3 || parts[0] != "api" || parts[1] != "v1" {
        return Err((404, "not_found", "no such route".to_string(), None));
    }
    match (method, parts[2], parts.len()) {
        ("GET", "meta", 3) => return Ok((200, access::contract_for(contract, actor))),
        ("GET", "audit", 3) => {
            let mut st = db.prepare(&format!("SELECT entity, record_id, action, at, actor, surface FROM _audit ORDER BY {} DESC LIMIT 1000", db.insertion_order())).map_err(dberr)?;
            let items: Vec<Value> = st
                .query_map([], |r| {
                    Ok(json!({"entity": r.get::<_, String>(0)?, "id": r.get::<_, String>(1)?, "action": r.get::<_, String>(2)?, "at": r.get::<_, String>(3)?,
                        "actor": r.get::<_, Option<String>>(4)?, "surface": r.get::<_, Option<String>>(5)?}))
                })
                .map_err(dberr)?
                .filter_map(|x| x.ok())
                .collect();
            return Ok((200, json!({ "items": items })));
        }
        ("GET", "explain", 5) => {
            let edef = contract
                .get("entities")
                .and_then(|e| e.get(parts[3]))
                .ok_or((404, "unknown_entity", format!("unknown entity `{}`", parts[3]), None))?;
            let rec = get_one(db, parts[3], parts[4])?;
            if !access::can(contract, edef, actor, "read", &rec) {
                return Err((404, "not_found", format!("{} `{}` not found", parts[3], parts[4]), None));
            }
            let mut rec = rec;
            apply_rollups(db, contract, parts[3], edef, Some(parts[4]), &mut rec);
            keelson_engine::apply_computed(edef, &mut rec);
            let mut out = keelson_engine::explain(edef, &rec);
            // say where each total comes from
            if let Some(c) = edef.get("computed").and_then(|c| c.as_object()) {
                let rollups: Map<String, Value> = c.iter().filter(|(_, d)| d.get("rollup").is_some()).map(|(k, d)| (k.clone(), json!({"rollup": d["rollup"], "result": rec.get(k)}))).collect();
                if !rollups.is_empty() {
                    out["rollups"] = Value::Object(rollups);
                }
            }
            // never explain with a value this person may not see
            let hide = access::hidden(contract, edef, actor);
            if !hide.is_empty() {
                let reveals = |entry: &Value| entry.get("expr").and_then(|e| e.as_str()).and_then(|e| keelson_expr::parse(e).ok()).map(|x| keelson_expr::references(&x).0.iter().any(|f| hide.contains(f))).unwrap_or(true);
                if let Some(c) = out.get_mut("computed").and_then(|c| c.as_object_mut()) {
                    c.retain(|k, v| !hide.contains(k) && !reveals(v));
                }
                if let Some(i) = out.get_mut("invariants").and_then(|c| c.as_array_mut()) {
                    i.retain(|v| !reveals(v));
                }
                if let Some(r) = out.get_mut("rollups").and_then(|c| c.as_object_mut()) {
                    r.retain(|k, _| !hide.contains(k));
                }
            }
            return Ok((200, out));
        }
        (_, "records", 4) | (_, "records", 5) => {}
        _ => return Err((404, "not_found", "no such route".to_string(), None)),
    }
    let ent = parts[3];
    let edef = contract
        .get("entities")
        .and_then(|e| e.get(ent))
        .ok_or((404, "unknown_entity", format!("unknown entity `{}`", ent), None))?;
    let hide = access::hidden(contract, edef, actor);
    let no_write = access::unwritable(contract, edef, actor);
    // what a caller gets back: current totals, declared fields only, minus what they may not see
    let shown = |rec: Value| -> Value {
        let mut r = fresh(db, contract, ent, edef, rec);
        access::strip(&mut r, &hide);
        r
    };
    let writes_blocked = |input: &Map<String, Value>| -> Result<(), ApiErr> {
        match input.keys().find(|k| no_write.contains(*k)) {
            Some(k) => Err((403, "field_not_allowed", format!("your role does not allow you to set `{}`", k), Some(k.clone()))),
            None => Ok(()),
        }
    };
    if parts.len() == 4 {
        match method {
            "GET" => {
                let mut st = db
                    .prepare(&format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" ORDER BY created_at, {}", ent, if db.is_postgres() { "id" } else { "rowid" }))
                    .map_err(dberr)?;
                let items: Vec<Value> = st
                    .query_map([], |r| {
                        Ok(record(
                            &r.get::<_, String>(0)?,
                            r.get(1)?,
                            &r.get::<_, String>(2)?,
                            &r.get::<_, String>(3)?,
                            &r.get::<_, String>(4)?,
                        ))
                    })
                    .map_err(dberr)?
                    .filter_map(|x| x.ok())
                    .collect();
                if let Some(k) = query.split('&').filter_map(|p| p.split('=').next()).map(pct).find(|k| hide.contains(k)) {
                    return Err((400, "unknown_filter", format!("cannot filter on `{}`: it is not a field", k), Some(k)));
                }
                let items: Vec<Value> = items.into_iter().filter(|r| access::can(contract, edef, actor, "read", r)).map(&shown).collect();
                let items = apply_query(edef, query, items)?;
                Ok((200, json!({ "items": items })))
            }
            "POST" => {
                let mut input = parse_body(body)?;
                writes_blocked(&input)?;
                for (k, d) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
                    if d.get("default").and_then(|x| x.as_str()) == Some("current_user") && !input.contains_key(k) {
                        input.insert(k.clone(), json!(actor.name));
                    }
                }
                let data = rules(db, contract, ent, None, edef, None, validate(edef, &input, None)?)?;
                if !access::can(contract, edef, actor, "create", &Value::Object(data.clone())) {
                    return Err(denied(&format!("create this {}", ent)));
                }
                check_users(db, edef, &data)?;
                check_refs(db, edef, &data)?;
                check_unique(db, ent, edef, &data, None)?;
                let id = new_id();
                let t = now();
                db.execute(
                    &format!("INSERT INTO \"{}\" (id, data, version, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)", ent),
                    params![id, Value::Object(data).to_string(), t],
                )
                .map_err(dberr)?;
                audit(db, ent, &id, "create");
                Ok((201, shown(get_one(db, ent, &id)?)))
            }
            _ => Err((400, "bad_request", "method not allowed".to_string(), None)),
        }
    } else {
        let id = parts[4];
        let cur = get_one(db, ent, id)?;
        // a record you may not read does not exist, as far as you can tell
        if !access::can(contract, edef, actor, "read", &cur) {
            return Err((404, "not_found", format!("{} `{}` not found", ent, id), None));
        }
        match method {
            "GET" => Ok((200, shown(cur))),
            "PATCH" | "PUT" => {
                if !access::can(contract, edef, actor, "update", &cur) {
                    return Err(denied(&format!("change this {}", ent)));
                }
                check_locked(ent, edef, &cur)?;
                let empty = Map::new();
                let fields = edef.get("fields").and_then(|f| f.as_object()).unwrap_or(&empty);
                let mut base = Map::new();
                if let Value::Object(m) = &cur {
                    for (k, v) in m {
                        if fields.contains_key(k) {
                            base.insert(k.clone(), v.clone());
                        }
                    }
                }
                let input = parse_body(body)?;
                writes_blocked(&input)?;
                if let Some(v) = input.get("version").and_then(|v| v.as_i64()) {
                    if Some(v) != cur.get("version").and_then(|x| x.as_i64()) {
                        return Err((409, "conflict", "this record was changed by someone else; reload and try again".to_string(), None));
                    }
                }
                let old = Value::Object(base.clone());
                let mut data = rules(db, contract, ent, Some(id), edef, Some(&old), validate(edef, &input, Some(base))?)?;
                // the result must still be something this person is allowed to hold
                if !access::can(contract, edef, actor, "update", &Value::Object(data.clone())) {
                    return Err(denied(&format!("make this change to the {}", ent)));
                }
                check_users(db, edef, &data)?;
                check_refs(db, edef, &data)?;
                check_unique(db, ent, edef, &data, Some(id))?;
                // carry over values of fields the contract no longer declares
                if let Value::Object(m) = &cur {
                    for (k, v) in m {
                        if !declared(edef, k) {
                            data.insert(k.clone(), v.clone());
                        }
                    }
                }
                db.execute(
                    &format!("UPDATE \"{}\" SET data = ?1, version = version + 1, updated_at = ?2 WHERE id = ?3", ent),
                    params![Value::Object(data).to_string(), now(), id],
                )
                .map_err(dberr)?;
                audit(db, ent, id, "update");
                Ok((200, shown(get_one(db, ent, id)?)))
            }
            "DELETE" => {
                if !access::can(contract, edef, actor, "delete", &cur) {
                    return Err(denied(&format!("delete this {}", ent)));
                }
                check_locked(ent, edef, &cur)?;
                // Refuse to delete a record other records still point at.
                if let Some(ents) = contract.get("entities").and_then(|e| e.as_object()) {
                    for (other, odef) in ents {
                        let Some(fields) = odef.get("fields").and_then(|f| f.as_object()) else { continue };
                        for (fname, fdef) in fields {
                            if fdef.get("type").and_then(|t| t.as_str()) != Some("ref") || fdef.get("entity").and_then(|e| e.as_str()) != Some(ent) {
                                continue;
                            }
                            let n: i64 = db
                                .query_row(&format!("SELECT COUNT(*) FROM \"{}\" WHERE {} = ?2", other, db.json_text("data", 1)), params![db.json_key(fname), id], |r| r.get(0))
                                .unwrap_or(0);
                            if n > 0 {
                                return Err((409, "in_use", format!("cannot delete this {}: {} {} record(s) still refer to it through `{}`", ent, n, other, fname), None));
                            }
                        }
                    }
                }
                db.execute(&format!("DELETE FROM \"{}\" WHERE id = ?1", ent), params![id]).map_err(dberr)?;
                audit(db, ent, id, "delete");
                Ok((200, json!({"deleted": true, "id": id})))
            }
            _ => Err((400, "bad_request", "method not allowed".to_string(), None)),
        }
    }
}

/// `roles` from a request body, checked against the roles the contract defines.
fn roles_from(contract: &Value, body: &Map<String, Value>) -> Result<Vec<String>, ApiErr> {
    let roles: Vec<String> = body.get("roles").and_then(|r| r.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    for r in &roles {
        if contract.get("roles").and_then(|d| d.get(r)).is_none() {
            return Err((422, "unknown_role", format!("`{}` is not a role in the contract", r), Some("roles".to_string())));
        }
    }
    Ok(roles)
}

fn need(actor: &Actor, scope: Scope) -> Result<(), ApiErr> {
    if actor.scope >= scope {
        Ok(())
    } else {
        Err((403, "forbidden", format!("this action needs `{}` scope; key `{}` has `{}`", scope.as_str(), actor.name, actor.scope.as_str()), None))
    }
}

/// Every surface (REST, MCP, UI) goes through here: one place for scopes.
pub fn route(app: &mut App, actor: &Actor, method: &str, path: &str, body: &str) -> Result<(u16, Value), ApiErr> {
    let full = path;
    let path = path.split('?').next().unwrap_or(path);
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let p: Vec<&str> = if parts.len() >= 2 && parts[0] == "api" && parts[1] == "v1" { parts[2..].to_vec() } else { vec![] };
    let setup = app.contract.is_null();
    match (method, p.as_slice()) {
        ("GET", ["whoami"]) => Ok((200, json!({
            "actor": actor.name, "scope": actor.scope.as_str(), "is_user": users::exists(&app.db, &actor.name),
            "roles": access::effective(&app.contract, &actor.roles), "sees_all_data": actor.all_data,
            "setup": setup, "contract_version": changes::current_version(&app.db), "version": env!("CARGO_PKG_VERSION"),
        }))),
        ("GET", ["templates"]) => Ok((200, template_list())),
        // ---- admin: people and API keys
        ("GET", ["users"]) => {
            need(actor, Scope::Owner)?;
            let items: Vec<Value> = users::list(&app.db).into_iter().map(|(n, r, c, roles)| json!({"name": n, "role": r, "created_at": c, "roles": roles})).collect();
            Ok((200, json!({ "items": items })))
        }
        ("POST", ["users"]) => {
            need(actor, Scope::Owner)?;
            let b = parse_body(body)?;
            let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            let role = Scope::parse(b.get("role").and_then(|v| v.as_str()).unwrap_or("use")).ok_or((422, "invalid_role", "role must be use, build or owner".to_string(), Some("role".to_string())))?;
            users::create(&app.db, name, b.get("password").and_then(|v| v.as_str()).unwrap_or(""), role).map_err(|e| (422, "invalid_user", e, None))?;
            audit(&app.db, "_user", name, &format!("create with role {}", role.as_str()));
            Ok((201, json!({"name": name, "role": role.as_str()})))
        }
        ("DELETE", ["users", name]) => {
            need(actor, Scope::Owner)?;
            users::remove(&app.db, name).map_err(|e| (422, "cannot_remove", e, None))?;
            audit(&app.db, "_user", name, "remove");
            Ok((200, json!({"removed": name})))
        }
        ("POST", ["users", name, "role"]) => {
            need(actor, Scope::Owner)?;
            let b = parse_body(body)?;
            let role = Scope::parse(b.get("role").and_then(|v| v.as_str()).unwrap_or("")).ok_or((422, "invalid_role", "role must be use, build or owner".to_string(), Some("role".to_string())))?;
            users::set_role(&app.db, name, role).map_err(|e| (422, "cannot_change", e, None))?;
            audit(&app.db, "_user", name, &format!("set role {}", role.as_str()));
            Ok((200, json!({"name": name, "role": role.as_str()})))
        }
        ("POST", ["users", name, "roles"]) => {
            need(actor, Scope::Owner)?;
            let roles = roles_from(&app.contract, &parse_body(body)?)?;
            users::set_roles(&app.db, name, &roles).map_err(|e| (404, "not_found", e, None))?;
            audit(&app.db, "_user", name, &format!("set roles [{}]", roles.join(", ")));
            Ok((200, json!({"name": name, "roles": roles})))
        }
        // names only, so a person field can offer a list of colleagues
        ("GET", ["people"]) => Ok((200, json!({"items": users::list(&app.db).into_iter().map(|u| json!({"name": u.0})).collect::<Vec<_>>()}))),
        ("GET", ["access"]) => {
            need(actor, Scope::Build)?;
            Ok((200, access::summary(&app.contract)))
        }
        ("POST", ["users", name, "password"]) => {
            need(actor, Scope::Owner)?;
            let b = parse_body(body)?;
            users::set_password(&app.db, name, b.get("password").and_then(|v| v.as_str()).unwrap_or("")).map_err(|e| (422, "invalid_password", e, Some("password".to_string())))?;
            audit(&app.db, "_user", name, "reset password");
            Ok((200, json!({"name": name})))
        }
        ("POST", ["account", "password"]) => {
            let b = parse_body(body)?;
            let cur = b.get("current").and_then(|v| v.as_str()).unwrap_or("");
            match users::verify(&app.db, &mut app.throttle, &actor.name, cur) {
                users::Login::Ok(_) => {}
                users::Login::Locked(s) => return Err((429, "locked", format!("too many wrong attempts; try again in {} seconds", s), None)),
                users::Login::Wrong => return Err((422, "wrong_password", "current password is not correct".to_string(), Some("current".to_string()))),
            }
            users::set_password(&app.db, &actor.name, b.get("new").and_then(|v| v.as_str()).unwrap_or("")).map_err(|e| (422, "invalid_password", e, Some("new".to_string())))?;
            audit(&app.db, "_user", &actor.name, "change own password");
            Ok((200, json!({"changed": true})))
        }
        ("GET", ["keys"]) => {
            need(actor, Scope::Owner)?;
            let items: Vec<Value> = auth::list(&app.db).into_iter().map(|(n, s, c, roles)| json!({"name": n, "scope": s, "created_at": c, "roles": roles})).collect();
            Ok((200, json!({ "items": items })))
        }
        ("POST", ["keys"]) => {
            need(actor, Scope::Owner)?;
            let b = parse_body(body)?;
            let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            let scope = Scope::parse(b.get("scope").and_then(|v| v.as_str()).unwrap_or("use")).ok_or((422, "invalid_scope", "scope must be use, build or owner".to_string(), Some("scope".to_string())))?;
            let roles = roles_from(&app.contract, &b)?;
            let key = auth::create(&app.db, name, scope, &roles).map_err(|e| (422, "invalid_key", e, Some("name".to_string())))?;
            audit(&app.db, "_key", name, &format!("create with scope {}", scope.as_str()));
            Ok((201, json!({"name": name, "scope": scope.as_str(), "key": key})))
        }
        ("DELETE", ["keys", name]) => {
            need(actor, Scope::Owner)?;
            if auth::revoke(&app.db, name) == 0 {
                return Err((404, "not_found", format!("no key named `{}`", name), None));
            }
            audit(&app.db, "_key", name, "revoke");
            Ok((200, json!({"revoked": name})))
        }
        ("GET", ["meta"]) if setup => Ok((200, json!({"setup": true, "entities": {}}))),
        ("GET", ["meta"]) => {
            let mut m = access::contract_for(&app.contract, actor);
            m["contract_version"] = json!(changes::current_version(&app.db));
            Ok((200, m))
        }
        ("POST", ["workspace"]) => {
            need(actor, Scope::Owner)?;
            if !setup {
                return Err((409, "workspace_exists", "this workspace already has a contract".to_string(), None));
            }
            app.contract = create_workspace(&app.db, &app.contract_path, body)?;
            Ok((201, app.contract.clone()))
        }
        ("GET", ["contract"]) => {
            need(actor, Scope::Build)?;
            let yaml = std::fs::read_to_string(&app.contract_path).unwrap_or_default();
            Ok((200, json!({"version": changes::current_version(&app.db), "contract": yaml})))
        }
        ("GET", ["changes"]) => {
            need(actor, Scope::Build)?;
            Ok((200, changes::list(&app.db)))
        }
        ("POST", ["changes", "validate"]) => {
            need(actor, Scope::Build)?;
            let b = parse_body(body)?;
            Ok((200, changes::validate(&app.db, &app.contract, b.get("contract").and_then(|c| c.as_str()).unwrap_or(""))?))
        }
        ("POST", ["changes"]) => {
            need(actor, Scope::Build)?;
            if setup {
                return Err((409, "no_workspace", "choose a template or an empty workspace first".to_string(), None));
            }
            let b = parse_body(body)?;
            let surface = CTX.with(|c| c.borrow().1.clone());
            let chg = changes::propose(
                &app.db,
                &app.contract,
                b.get("contract").and_then(|c| c.as_str()).unwrap_or(""),
                b.get("summary").and_then(|c| c.as_str()).unwrap_or(""),
                &actor.name,
                &surface,
            )?;
            Ok((201, chg))
        }
        ("GET", ["changes", id]) => {
            need(actor, Scope::Build)?;
            Ok((200, changes::get(&app.db, id)?))
        }
        ("POST", ["changes", id, "approve"]) => {
            need(actor, Scope::Owner)?;
            let (chg, new) = changes::approve(&app.db, &app.contract_path, id, &actor.name)?;
            app.contract = new; // hot swap: live for the next request, no restart
            Ok((200, chg))
        }
        ("POST", ["changes", id, "reject"]) => {
            need(actor, Scope::Owner)?;
            let note = serde_json::from_str::<Value>(body).ok().and_then(|b| b.get("note").and_then(|n| n.as_str()).map(|s| s.to_string())).unwrap_or_default();
            Ok((200, changes::reject(&app.db, id, &actor.name, &note)?))
        }
        ("GET", ["versions"]) => {
            need(actor, Scope::Build)?;
            Ok((200, changes::versions(&app.db)))
        }
        ("POST", ["versions", v, "rollback"]) => {
            need(actor, Scope::Owner)?;
            let v: i64 = v.parse().map_err(|_| (400, "bad_request", "version must be a number".to_string(), None))?;
            app.contract = changes::rollback(&app.db, &app.contract_path, v, &actor.name)?;
            Ok((200, changes::versions(&app.db)))
        }
        _ => handle(&app.db, &app.contract, actor, method, full, body),
    }
}

/// Where the data lives: `--database-url` / KEELSON_DATABASE_URL / DATABASE_URL
/// (PostgreSQL), otherwise the SQLite file given by `--db`.
fn database_target(rest: &[String], default_file: &str) -> String {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let url = opt(rest, "--database-url", &env("KEELSON_DATABASE_URL").or_else(|| env("DATABASE_URL")).unwrap_or_default());
    if url.is_empty() {
        opt(rest, "--db", default_file)
    } else {
        url
    }
}

fn open_db(target: &str) -> Result<Connection, String> {
    let shown = if Connection::is_postgres_url(target) { "the PostgreSQL database" } else { target };
    let db = Connection::open(target).map_err(|e| format!("cannot open {}: {}", shown, e))?;
    auth::ensure(&db)?;
    oauth::ensure(&db)?;
    users::ensure(&db)?;
    changes::ensure(&db)?;
    Ok(db)
}

fn open_app(contract_path: &str, db_path: &str) -> Result<App, String> {
    let db = open_db(db_path)?;
    // With PostgreSQL the database is the source of truth for the contract, so a
    // server with no disk of its own (or a fresh copy of the image) comes back
    // with the app it had. The file is rewritten to match.
    if db.is_postgres() {
        if let Some(yaml) = changes::current_yaml(&db) {
            if std::fs::read_to_string(contract_path).ok().as_deref() != Some(yaml.as_str()) {
                if let Some(dir) = std::path::Path::new(contract_path).parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                std::fs::write(contract_path, &yaml).map_err(|e| format!("cannot write {}: {}", contract_path, e))?;
                eprintln!("keelson: contract restored from the database (version {})", changes::current_version(&db));
            }
        }
    }
    // No contract file yet = setup mode: the UI shows the template gallery.
    let (contract, text) = if std::path::Path::new(contract_path).exists() {
        let text = std::fs::read_to_string(contract_path).map_err(|e| format!("cannot read {}: {}", contract_path, e))?;
        (changes::parse_and_check(&text).map_err(|e| e.join("\n"))?, Some(text))
    } else {
        (Value::Null, None)
    };
    ensure_tables(&db, &contract)?;
    if let Some(t) = text {
        changes::sync_from_disk(&db, &t)?;
    }
    Ok(App { db, contract, contract_path: contract_path.to_string(), throttle: users::Throttle::default() })
}

fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/assets/icon.png" | "/favicon.ico" => Some(("image/png", include_bytes!("../../../ui/assets/icon.png"))),
        "/assets/template-crm.jpg" => Some(("image/jpeg", include_bytes!("../../../ui/assets/template-crm.jpg"))),
        "/assets/template-empty.jpg" => Some(("image/jpeg", include_bytes!("../../../ui/assets/template-empty.jpg"))),
        _ => None,
    }
}

fn err_json(code: &str, msg: &str) -> String {
    json!({"error": {"code": code, "message": msg, "field": null}}).to_string()
}

fn serve(contract_path: &str, db_path: &str, host: &str, port: u16, public_url: &str, dev: bool) -> i32 {
    let mut app = match open_app(contract_path, db_path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let server = match tiny_http::Server::http((host, port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot bind {}:{}: {}", host, port, e);
            return 1;
        }
    };
    if app.contract.is_null() {
        println!("keelson: no contract at {} - open http://localhost:{} to choose a template or start empty", contract_path, port);
    } else {
        println!("keelson serving {} on http://localhost:{}  (MCP: http://localhost:{}/mcp)", contract_path, port, port);
    }
    // Until the first account exists, the next person to open the UI creates
    // the admin. From this machine that needs nothing; from anywhere else it
    // needs the code below, so a public address cannot be claimed by a stranger.
    let setup_code = users::setup_code();
    // Dev mode: the contract file is reloaded when it changes, and requests made
    // directly on this machine need no sign-in. For building and testing only.
    let mut dev_text = std::fs::read_to_string(contract_path).ok();
    let mut dev_errors: Vec<String> = vec![];
    if dev {
        println!("keelson: DEV MODE - {} is reloaded on every change, and requests from this machine need no sign-in.", contract_path);
        println!("         Do not use dev mode for real data or behind a tunnel.");
    }
    // A service has no console, so the setup code is also kept in a file beside the database.
    let code_file = std::path::Path::new(db_path).parent().map(|d| d.join("keelson-setup-code.txt")).unwrap_or_else(|| "keelson-setup-code.txt".into());
    if users::count(&app.db) == 0 && !dev {
        let _ = std::fs::write(&code_file, format!("{}\n", setup_code));
    } else {
        let _ = std::fs::remove_file(&code_file);
    }
    if !dev && users::count(&app.db) == 0 {
        println!("keelson: no admin account yet. Open http://localhost:{} on this machine to create it.", port);
        println!("         Creating it from another machine needs this setup code: {}", setup_code);
    }
    {
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
    let mut loaded_version = changes::current_version(&app.db);
    if app.db.is_postgres() {
        println!("keelson: using PostgreSQL; {}", db::postgres_security_note(db_path));
    }
    {
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
    for mut req in server.incoming_requests() {
        let method = req.method().as_str().to_string();
        let url = req.url().to_string();
        let (path, query) = url.split_once('?').map(|(p, q)| (p.to_string(), q.to_string())).unwrap_or((url.clone(), String::new()));
        let mut body = String::new();
        let _ = req.as_reader().read_to_string(&mut body);
        let header = |name: &'static str| req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str().to_string());
        let bearer = header("Authorization").and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")).map(|s| s.trim().to_string()));
        let host_hdr = header("Host").unwrap_or_default();
        let origin = header("Origin");
        let cookie = users::cookie_from(header("Cookie").as_deref());
        // "This machine" = a direct loopback connection, not one relayed by a tunnel or proxy.
        let forwarded = header("X-Forwarded-For").is_some() || header("Cf-Connecting-Ip").is_some() || header("Forwarded").is_some();
        let local = req.remote_addr().map(|a| a.ip().is_loopback()).unwrap_or(false) && !forwarded && oauth::is_loopback_host(&host_hdr);
        // Public base URL: explicit --public-url, else what the proxy/tunnel reports.
        let base = if !public_url.is_empty() {
            public_url.trim_end_matches('/').to_string()
        } else {
            let proto = header("X-Forwarded-Proto").filter(|p| p == "https" || p == "http").unwrap_or_else(|| "http".to_string());
            format!("{}://{}", proto, host_hdr)
        };
        if dev {
            let now_text = std::fs::read_to_string(contract_path).ok();
            if now_text != dev_text {
                dev_text = now_text.clone();
                match now_text.as_deref().map(changes::parse_and_check) {
                    Some(Ok(c)) => match ensure_tables(&app.db, &c).and_then(|_| changes::sync_from_disk(&app.db, now_text.as_deref().unwrap_or(""))) {
                        Ok(()) => {
                            app.contract = c;
                            dev_errors.clear();
                            eprintln!("keelson: contract reloaded (v{})", changes::current_version(&app.db));
                        }
                        Err(e) => dev_errors = vec![e],
                    },
                    Some(Err(errs)) => dev_errors = errs,
                    None => dev_errors = vec![format!("cannot read {}", contract_path)],
                }
                for e in &dev_errors {
                    eprintln!("keelson: contract NOT reloaded: {}", e);
                }
            }
        }
        // PostgreSQL may be shared by several instances, or changed by another
        // process: follow the contract the database says is live.
        if app.db.is_postgres() && !dev {
            let live = changes::current_version(&app.db);
            if live != loaded_version {
                if let Some(c) = changes::current_yaml(&app.db).and_then(|y| changes::parse_and_check(&y).ok().map(|c| (c, y))) {
                    let _ = ensure_tables(&app.db, &c.0);
                    let _ = std::fs::write(contract_path, &c.1);
                    app.contract = c.0;
                }
                loaded_version = live;
            }
        }
        let secure = base.starts_with("https://");
        let session_actor = cookie.as_deref().and_then(|c| users::session(&app.db, c));
        let app_title = app.contract["app"]["title"].as_str().unwrap_or("Keelson").to_string();

        let mut headers: Vec<(String, String)> = vec![];
        let json_out = |c: u16, v: Value| (c, "application/json", v.to_string().into_bytes());
        let protected = path == "/mcp" || path.starts_with("/api/") || path.starts_with("/oauth/");
        // A browser on another site must not drive this server (CSRF / DNS rebinding).
        let cross_site = origin.as_deref().map(|o| o != "null" && o.split("://").nth(1).unwrap_or("") != host_hdr).unwrap_or(false);

        let (code, ctype, out): (u16, &str, Vec<u8>) = if method == "GET" && (path == "/" || path == "/index.html") {
            let html = std::fs::read_to_string("ui/index.html").unwrap_or_else(|_| include_str!("../../../ui/index.html").to_string());
            (200, "text/html; charset=utf-8", html.into_bytes())
        } else if let (true, Some((ct, bytes))) = (method == "GET", asset(&path)) {
            headers.push(("Cache-Control".into(), "public, max-age=86400".into()));
            (200, ct, bytes.to_vec())
        } else if method == "GET" && path == "/healthz" {
            // for load balancers and container platforms; says nothing about the data
            let ok = app.db.query_row("SELECT 1", params![], |_| Ok(())).is_ok();
            json_out(if ok { 200 } else { 503 }, json!({"ok": ok, "version": env!("CARGO_PKG_VERSION")}))
        } else if protected && cross_site && method != "GET" {
            json_out(403, json!({"error": {"code": "cross_site", "message": "requests from other web origins are refused", "field": null}}))
        } else if method == "GET" && path == "/api/v1/auth/state" {
            json_out(200, json!({"claimed": users::count(&app.db) > 0, "setup_code_required": !local, "signed_in": session_actor.is_some(), "dev": dev && local}))
        } else if method == "GET" && path == "/api/v1/dev/status" {
            json_out(200, json!({"dev": dev, "contract_version": changes::current_version(&app.db), "contract_ok": dev_errors.is_empty(), "contract_errors": dev_errors}))
        } else if method == "POST" && path == "/api/v1/auth/setup" {
            let b = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
            let name = b["name"].as_str().unwrap_or("").trim().to_string();
            if users::count(&app.db) > 0 {
                json_out(409, json!({"error": {"code": "already_claimed", "message": "this server already has an admin; sign in instead", "field": null}}))
            } else if !local && b["setup_code"].as_str().map(|c| c.trim().to_uppercase()) != Some(setup_code.clone()) {
                json_out(403, json!({"error": {"code": "setup_code_required", "field": "setup_code",
                    "message": "Enter the setup code shown in the Keelson server console. It is needed when creating the admin account from another machine."}}))
            } else {
                match users::create_first_admin(&app.db, &name, b["password"].as_str().unwrap_or("")).and_then(|_| users::start_session(&app.db, &name)) {
                    Ok(tok) => {
                        set_ctx(&name, "ui");
                        audit(&app.db, "_user", &name, "create first admin");
                        let _ = std::fs::remove_file(&code_file);
                        headers.push(("Set-Cookie".into(), users::set_cookie(&tok, secure)));
                        json_out(201, json!({"name": name, "role": "owner"}))
                    }
                    Err(e) => json_out(422, json!({"error": {"code": "invalid_user", "message": e, "field": null}})),
                }
            }
        } else if method == "POST" && path == "/api/v1/auth/login" {
            let b = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
            let name = b["name"].as_str().unwrap_or("").trim().to_string();
            match users::verify(&app.db, &mut app.throttle, &name, b["password"].as_str().unwrap_or("")) {
                users::Login::Ok(a) => match users::start_session(&app.db, &a.name) {
                    Ok(tok) => {
                        headers.push(("Set-Cookie".into(), users::set_cookie(&tok, secure)));
                        json_out(200, json!({"name": a.name, "role": a.scope.as_str()}))
                    }
                    Err(e) => json_out(500, json!({"error": {"code": "server_error", "message": e, "field": null}})),
                },
                users::Login::Wrong => json_out(401, json!({"error": {"code": "wrong_credentials", "message": "That user name and password were not accepted.", "field": null}})),
                users::Login::Locked(secs) => json_out(429, json!({"error": {"code": "locked", "message": format!("Too many wrong attempts. Try again in {} seconds.", secs), "field": null}})),
            }
        } else if method == "POST" && path == "/api/v1/auth/logout" {
            if let Some(c) = cookie.as_deref() {
                users::end_session(&app.db, c);
            }
            headers.push(("Set-Cookie".into(), users::clear_cookie()));
            json_out(200, json!({"signed_out": true}))
        } else if method == "GET" && (path == "/.well-known/oauth-protected-resource" || path == "/.well-known/oauth-protected-resource/mcp") {
            json_out(200, oauth::resource_metadata(&base))
        } else if method == "GET" && (path == "/.well-known/oauth-authorization-server" || path == "/.well-known/oauth-authorization-server/mcp") {
            json_out(200, oauth::server_metadata(&base))
        } else if method == "POST" && path == "/oauth/register" {
            let (c, v) = oauth::register(&app.db, &body);
            json_out(c, v)
        } else if method == "POST" && path == "/oauth/token" {
            headers.push(("Cache-Control".into(), "no-store".into()));
            let (c, v) = oauth::token(&app.db, &oauth::parse_form(&body));
            json_out(c, v)
        } else if path == "/oauth/authorize" && (method == "GET" || method == "POST") {
            headers.push(("Cache-Control".into(), "no-store".into()));
            headers.push(("X-Frame-Options".into(), "DENY".into()));
            headers.push(("Content-Security-Policy".into(), "frame-ancestors 'none'".into()));
            headers.push(("Referrer-Policy".into(), "no-referrer".into()));
            if method == "GET" {
                let (c, html) = oauth::authorize_page(&app.db, &app_title, &oauth::parse_form(&query), None, session_actor.as_ref());
                (c, "text/html; charset=utf-8", html.into_bytes())
            } else if cross_site {
                (403, "text/html; charset=utf-8", b"cross-site request refused".to_vec())
            } else {
                match oauth::authorize_submit(&app.db, &mut app.throttle, &app_title, &oauth::parse_form(&body), session_actor.as_ref()) {
                    Ok(location) => {
                        headers.push(("Location".into(), location));
                        (302, "text/html; charset=utf-8", Vec::new())
                    }
                    Err((c, html)) => (c, "text/html; charset=utf-8", html.into_bytes()),
                }
            }
        } else if path == "/mcp" || path.starts_with("/api/") {
            // A bearer credential (OAuth token or API key) wins; otherwise the browser session.
            let actor = match bearer.as_deref() {
                Some(b) => oauth::lookup(&app.db, b).ok_or(()).or_else(|_| auth::authenticate(&app.db, Some(b))),
                None if dev && local => Ok(Actor { name: "dev".to_string(), scope: Scope::Owner, roles: vec![], all_data: true }),
                None => session_actor.clone().ok_or(()),
            };
            match actor {
                _ if cross_site => json_out(403, json!({"error": {"code": "cross_site", "message": "requests from other web origins are refused", "field": null}})),
                Err(()) => {
                    // RFC 9728: tell MCP clients where to start the OAuth flow
                    headers.push(("WWW-Authenticate".into(), format!("Bearer realm=\"keelson\", resource_metadata=\"{}/.well-known/oauth-protected-resource\"", base)));
                    (401, "application/json", err_json("unauthorized", "sign in, or send `Authorization: Bearer <key or token>`").into_bytes())
                }
                Ok(actor) if path == "/mcp" => {
                    set_ctx(&actor.name, "mcp");
                    if method != "POST" {
                        headers.push(("Allow".into(), "POST".into()));
                        (405, "application/json", err_json("method_not_allowed", "this MCP endpoint is stateless: POST JSON-RPC messages only").into_bytes())
                    } else {
                        match serde_json::from_str::<Value>(&body) {
                            Ok(msg) if msg.is_object() => match mcp::handle(&mut app, &actor, &msg) {
                                Some(resp) => json_out(200, resp),
                                None => (202, "application/json", Vec::new()),
                            },
                            _ => json_out(400, json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "expected one JSON-RPC message object"}})),
                        }
                    }
                }
                Ok(actor) if method == "GET" && path == "/api/v1/openapi.json" => json_out(200, openapi::build(&access::contract_for(&app.contract, &actor), &base, changes::current_version(&app.db))),
                Ok(actor) => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let target = if query.is_empty() { path.clone() } else { format!("{}?{}", path, query) };
                    match route(&mut app, &actor, &method, &target, &body) {
                        Ok((c, v)) => json_out(c, v),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
            }
        } else {
            (404, "application/json", err_json("not_found", "no such route").into_bytes())
        };
        let mut resp = tiny_http::Response::from_data(out)
            .with_status_code(code)
            .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], ctype.as_bytes()).unwrap());
        for (k, v) in headers {
            if let Ok(h) = tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()) {
                resp = resp.with_header(h);
            }
        }
        let _ = req.respond(resp);
    }
    0
}

/// stdio MCP server for local clients (Claude Desktop, Claude Code).
fn mcp_stdio(contract_path: &str, db_path: &str, scope: Scope) -> i32 {
    use std::io::{BufRead, Write};
    let mut app = match open_app(contract_path, db_path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    // a local tool on the server machine is trusted with the data, but still cannot approve
    let actor = Actor { name: "stdio".to_string(), scope, roles: vec![], all_data: true };
    set_ctx("stdio", "mcp-stdio");
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        // another process (keelson serve) may have applied a change: reload
        if let Ok(text) = std::fs::read_to_string(contract_path) {
            if let Ok(c) = changes::parse_and_check(&text) {
                app.contract = c;
            }
        }
        let resp = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => mcp::handle(&mut app, &actor, &msg),
            Err(_) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}})),
        };
        if let Some(r) = resp {
            let _ = writeln!(stdout, "{}", r);
            let _ = stdout.flush();
        }
    }
    0
}

/// Local account administration and lock-out recovery (needs access to the database file).
fn user_cmd(rest: &[String]) -> i32 {
    let db_path = database_target(rest, "keelson.db");
    let db = match open_db(&db_path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    if let Err(e) = users::ensure(&db) {
        eprintln!("error: {}", e);
        return 1;
    }
    let name = opt(rest, "--name", "");
    let password = |given: String| -> (String, bool) {
        if given.is_empty() {
            (format!("{}-{}", users::setup_code(), users::setup_code()), true)
        } else {
            (given, false)
        }
    };
    let done = |r: Result<(), String>, pw: &str, generated: bool, what: &str| -> i32 {
        match r {
            Ok(()) => {
                if generated {
                    println!("{}", pw);
                    eprintln!("{} `{}`. Temporary password printed above; change it after signing in.", what, name);
                } else {
                    eprintln!("{} `{}`.", what, name);
                }
                0
            }
            Err(e) => {
                eprintln!("error: {}", e);
                1
            }
        }
    };
    match rest.first().map(|s| s.as_str()) {
        Some("add") => {
            let role = match Scope::parse(&opt(rest, "--role", "use")) {
                Some(s) => s,
                None => {
                    eprintln!("error: --role must be use, build or owner");
                    return 2;
                }
            };
            let (pw, generated) = password(opt(rest, "--password", ""));
            done(users::create(&db, &name, &pw, role), &pw, generated, "created user")
        }
        Some("reset-password") => {
            let (pw, generated) = password(opt(rest, "--password", ""));
            done(users::set_password(&db, &name, &pw), &pw, generated, "reset password for")
        }
        Some("list") => {
            for (n, role, _, roles) in users::list(&db) {
                println!("{:<24} {:<14} {}", n, if role == "owner" { "owner (admin)" } else { &role }, roles.join(","));
            }
            0
        }
        Some("set-roles") => {
            let roles: Vec<String> = opt(rest, "--roles", "").split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
            done(users::set_roles(&db, &name, &roles), "", false, "set roles for")
        }
        Some("remove") => done(users::remove(&db, &name), "", false, "removed user"),
        _ => {
            eprintln!("usage: keelson user add --name <name> --role use|build|owner [--password <pw>] [--db keelson.db] | user list | user set-roles --name <name> --roles a,b | user reset-password --name <name> | user remove --name <name>");
            2
        }
    }
}

/// `keelson diff` / `keelson propose`: check a locally tested contract against
/// another Keelson server (e.g. production) and submit it there for approval.
fn remote_cmd(cmd: &str, rest: &[String]) -> i32 {
    let url = opt(rest, "--url", &std::env::var("KEELSON_URL").unwrap_or_default());
    let key = opt(rest, "--key", &std::env::var("KEELSON_API_KEY").unwrap_or_default());
    let path = opt(rest, "--contract", "contract.yaml");
    let summary = opt(rest, "--summary", "");
    if url.is_empty() || key.is_empty() {
        eprintln!("usage: keelson {} --url https://keelson.example.com --key <build key> [--contract contract.yaml]{}", cmd, if cmd == "propose" { " --summary \"what changes and why\"" } else { "" });
        eprintln!("       (--url and --key default to KEELSON_URL and KEELSON_API_KEY)");
        return 2;
    }
    if cmd == "propose" && summary.trim().is_empty() {
        eprintln!("error: --summary is required: one sentence the approver will read");
        return 2;
    }
    let yaml = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read {}: {}", path, e);
            return 1;
        }
    };
    if let Err(errs) = changes::parse_and_check(&yaml) {
        for e in errs {
            eprintln!("error: {}", e);
        }
        return 1;
    }
    let endpoint = format!("{}/api/v1/changes{}", url.trim_end_matches('/'), if cmd == "diff" { "/validate" } else { "" });
    let resp = ureq::post(&endpoint).set("Authorization", &format!("Bearer {}", key)).send_json(json!({"contract": yaml, "summary": summary}));
    let body: Value = match resp {
        Ok(r) => r.into_json().unwrap_or(Value::Null),
        Err(ureq::Error::Status(code, r)) => {
            let b: Value = r.into_json().unwrap_or(Value::Null);
            eprintln!("error: {} refused it (HTTP {}): {}", url, code, b["error"]["message"].as_str().unwrap_or("no details"));
            return 1;
        }
        Err(e) => {
            eprintln!("error: cannot reach {}: {}", url, e);
            return 1;
        }
    };
    let report = if cmd == "diff" { &body } else { &body["report"] };
    for c in report["changes"].as_array().into_iter().flatten() {
        println!("  {}", c["text"].as_str().unwrap_or(""));
    }
    for i in report["impact"].as_array().into_iter().flatten() {
        println!("  ! {}", i.as_str().unwrap_or(""));
    }
    println!("class: {}", report["class"].as_str().unwrap_or("?"));
    if cmd == "propose" {
        println!("proposed as {} - waiting for an admin to approve it at {}", body["id"].as_str().unwrap_or("?"), url);
    }
    0
}

fn key_cmd(rest: &[String]) -> i32 {
    let db_path = database_target(rest, "keelson.db");
    let db = match open_db(&db_path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    if let Err(e) = auth::ensure(&db) {
        eprintln!("error: {}", e);
        return 1;
    }
    match rest.first().map(|s| s.as_str()) {
        Some("create") => {
            let name = opt(rest, "--name", "");
            let scope = match Scope::parse(&opt(rest, "--scope", "use")) {
                Some(s) => s,
                None => {
                    eprintln!("error: --scope must be use, build or owner");
                    return 2;
                }
            };
            let roles: Vec<String> = opt(rest, "--roles", "").split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
            match auth::create(&db, &name, scope, &roles) {
                Ok(key) => {
                    println!("{}", key);
                    eprintln!("created key `{}` with scope `{}`. Store it now: it is not shown again.", name, scope.as_str());
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        Some("list") => {
            let keys = auth::list(&db);
            if keys.is_empty() {
                println!("no API keys");
            }
            for (name, scope, _, roles) in keys {
                println!("{:<24} {:<8} {}", name, scope, roles.join(","));
            }
            0
        }
        Some("revoke") => {
            let name = rest.get(1).cloned().unwrap_or_default();
            if auth::revoke(&db, &name) > 0 {
                println!("revoked `{}`", name);
                0
            } else {
                eprintln!("error: no key named `{}`", name);
                1
            }
        }
        _ => {
            eprintln!("usage: keelson key create --name <name> --scope use|build|owner [--db keelson.db] | key list | key revoke <name>");
            2
        }
    }
}

/// `serve` with its command-line options (also the entry point for service mode).
pub fn serve_from_args(rest: &[String]) -> i32 {
    // Flags win; environment variables are the fallback, for containers and
    // hosting platforms. PORT is the convention most platforms use.
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let dir = env("KEELSON_DATA_DIR").map(std::path::PathBuf::from);
    let in_dir = |file: &str| dir.as_ref().map(|d| d.join(file).to_string_lossy().to_string()).unwrap_or_else(|| file.to_string());
    if let Some(d) = &dir {
        let _ = std::fs::create_dir_all(d);
    }
    let port = opt(rest, "--port", &env("KEELSON_PORT").or_else(|| env("PORT")).unwrap_or_else(|| "8080".into())).parse().unwrap_or(8080);
    serve(
        &opt(rest, "--contract", &in_dir("contract.yaml")),
        &database_target(rest, &in_dir("keelson.db")),
        &opt(rest, "--host", &env("KEELSON_HOST").unwrap_or_else(|| "127.0.0.1".into())),
        port,
        &opt(rest, "--public-url", &env("KEELSON_PUBLIC_URL").unwrap_or_default()),
        rest.iter().any(|a| a == "--dev"),
    )
}

fn opt(args: &[String], name: &str, default: &str) -> String {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

fn positional(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i].starts_with("--") {
            i += 2;
        } else {
            return Some(args[i].clone());
        }
    }
    None
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    let code = match args.first().map(|s| s.as_str()) {
        Some("init") => {
            let tpl = opt(rest, "--template", "crm");
            let dir = positional(rest).unwrap_or_else(|| ".".to_string());
            let text = template_text(&tpl);
            match text {
                None => {
                    eprintln!("error: unknown template `{}` (available: {})", tpl, template_ids().join(", "));
                    1
                }
                Some(t) => {
                    let dest = std::path::Path::new(&dir).join("contract.yaml");
                    match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&dest, t)) {
                        Ok(_) => {
                            println!("created {}", dest.display());
                            0
                        }
                        Err(e) => {
                            eprintln!("error: {}", e);
                            1
                        }
                    }
                }
            }
        }
        Some("templates") => {
            for t in template_list()["items"].as_array().unwrap() {
                println!("{:<10} {} - {}", t["id"].as_str().unwrap(), t["title"].as_str().unwrap(), t["description"].as_str().unwrap());
            }
            0
        }
        Some("validate") => {
            let p = positional(rest).unwrap_or_else(|| "contract.yaml".to_string());
            match std::fs::read_to_string(&p).map_err(|e| vec![format!("cannot read {}: {}", p, e)]).and_then(|t| changes::parse_and_check(&t)) {
                Ok(_) => {
                    println!("OK {}", p);
                    0
                }
                Err(errs) => {
                    for e in errs {
                        eprintln!("error: {}", e);
                    }
                    1
                }
            }
        }
        Some("--version" | "-V" | "version") => {
            println!("keelson {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("serve") => serve_from_args(rest),
        Some("service") => service::main(rest),
        #[cfg(windows)]
        Some("service-run") => service::run_as_windows_service(rest.first().map(|s| s.as_str()).unwrap_or("keelson")),
        Some("dev") => {
            // local build-and-test loop: template on first run, then live reload
            let contract = opt(rest, "--contract", "contract.yaml");
            if !std::path::Path::new(&contract).exists() {
                let tpl = opt(rest, "--template", "empty");
                match template_text(&tpl) {
                    Some(t) => {
                        let _ = std::fs::write(&contract, t);
                        println!("keelson: created {} from template `{}`", contract, tpl);
                    }
                    None => {
                        eprintln!("error: unknown template `{}` (available: {})", tpl, template_ids().join(", "));
                        std::process::exit(1);
                    }
                }
            }
            let port = opt(rest, "--port", "8080").parse().unwrap_or(8080);
            serve(&contract, &database_target(rest, "keelson-dev.db"), "127.0.0.1", port, "", true)
        }
        Some(cmd @ ("propose" | "diff")) => remote_cmd(cmd, rest),
        Some("pull") => {
            // fetch another server's live contract, to start a change from what is really running
            let url = opt(rest, "--url", &std::env::var("KEELSON_URL").unwrap_or_default());
            let key = opt(rest, "--key", &std::env::var("KEELSON_API_KEY").unwrap_or_default());
            let out = opt(rest, "--contract", "contract.yaml");
            if url.is_empty() || key.is_empty() {
                eprintln!("usage: keelson pull --url https://keelson.example.com --key <build key> [--contract contract.yaml] [--force]");
                2
            } else if std::path::Path::new(&out).exists() && !rest.iter().any(|a| a == "--force") {
                eprintln!("error: {} already exists; pass --force to replace it", out);
                1
            } else {
                match ureq::get(&format!("{}/api/v1/contract", url.trim_end_matches('/'))).set("Authorization", &format!("Bearer {}", key)).call() {
                    Ok(r) => {
                        let b: Value = r.into_json().unwrap_or(Value::Null);
                        match b["contract"].as_str().filter(|c| !c.is_empty()).map(|c| std::fs::write(&out, c)) {
                            Some(Ok(())) => {
                                println!("wrote {} (live contract version {} from {})", out, b["version"], url);
                                0
                            }
                            Some(Err(e)) => {
                                eprintln!("error: cannot write {}: {}", out, e);
                                1
                            }
                            None => {
                                eprintln!("error: {} has no contract yet", url);
                                1
                            }
                        }
                    }
                    Err(ureq::Error::Status(code, r)) => {
                        let b: Value = r.into_json().unwrap_or(Value::Null);
                        eprintln!("error: {} refused it (HTTP {}): {}", url, code, b["error"]["message"].as_str().unwrap_or("no details"));
                        1
                    }
                    Err(e) => {
                        eprintln!("error: cannot reach {}: {}", url, e);
                        1
                    }
                }
            }
        }
        Some("claude-skill") => {
            // install the Keelson skill into a project so Claude Code knows the build flow
            let dir = std::path::Path::new(&positional(rest).unwrap_or_else(|| ".".to_string())).join(".claude/skills/keelson");
            match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join("SKILL.md"), include_str!("../../../skills/keelson/SKILL.md"))) {
                Ok(()) => {
                    println!("wrote {}", dir.join("SKILL.md").display());
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        Some("mcp") => match Scope::parse(&opt(rest, "--scope", "build")).filter(|s| *s != Scope::Owner) {
            Some(scope) => mcp_stdio(&opt(rest, "--contract", "contract.yaml"), &database_target(rest, "keelson.db"), scope),
            None => {
                eprintln!("error: --scope must be use or build (approval stays with a human owner)");
                2
            }
        },
        Some("backup") => {
            // A consistent copy of the database while the server keeps running, plus the contract.
            let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
            let dir = env("KEELSON_DATA_DIR").unwrap_or_else(|| ".".into());
            let db_path = database_target(rest, &std::path::Path::new(&dir).join("keelson.db").to_string_lossy());
            let contract = opt(rest, "--contract", &std::path::Path::new(&dir).join("contract.yaml").to_string_lossy());
            let out = opt(rest, "--out", "");
            if out.is_empty() {
                eprintln!("usage: keelson backup --out <new folder> [--db keelson.db] [--contract contract.yaml]");
                2
            } else if std::path::Path::new(&out).join("keelson.db").exists() {
                eprintln!("error: {} already holds a backup; choose a new folder", out);
                1
            } else {
                let dest = std::path::Path::new(&out).join("keelson.db");
                let result = std::fs::create_dir_all(&out)
                    .map_err(|e| e.to_string())
                    .and_then(|_| if Connection::is_postgres_url(&db_path) || std::path::Path::new(&db_path).exists() { Ok(()) } else { Err(format!("no database at {}", db_path)) })
                    .and_then(|_| Connection::open(&db_path).map_err(|e| e.to_string()))
                    .and_then(|db| db.sqlite_backup_to(&dest.to_string_lossy()).map_err(|e| e.to_string()))
                    .and_then(|_| if std::path::Path::new(&contract).exists() { std::fs::copy(&contract, std::path::Path::new(&out).join("contract.yaml")).map(|_| ()).map_err(|e| e.to_string()) } else { Ok(()) });
                match result {
                    Ok(()) => {
                        println!("backup written to {}", out);
                        0
                    }
                    Err(e) => {
                        eprintln!("error: {}", e);
                        1
                    }
                }
            }
        }
        Some("key") => key_cmd(rest),
        Some("user") => user_cmd(rest),
        _ => {
            eprintln!("usage: keelson service install|start|stop|status|uninstall | dev [--template crm|empty] [--port 8080] | claude-skill [project dir] | pull|diff|propose --url <server> --key <key> | templates | init --template <crm|empty|...> [dir] | validate [contract.yaml] | serve [--contract contract.yaml] [--db keelson.db] [--host 127.0.0.1] [--port 8080] [--public-url https://keelson.example.com] | mcp [--contract ..] [--db ..] [--scope use|build] | backup --out <folder> | key create|list|revoke | user add|list|reset-password|remove");
            2
        }
    };
    std::process::exit(code);
}
