//! Keelson's logic, free of anything tied to one platform: no web server, no
//! database driver, no threads. The native program (`crates/keelson`) and the
//! Cloudflare Worker build both sit on top of this crate, so the rules, access
//! checks, change flow, MCP and sign-in behave identically on each.
pub mod access;
pub mod approvals;
pub mod assets;
pub mod auth;
pub mod automations;
pub mod cases;
pub mod barcode;
pub mod blocks;
pub mod changes;
pub mod codes;
pub mod connectors;
pub mod db;
pub mod display;
pub mod documents;
pub mod files;
mod fill_from;
pub mod filelist;
pub mod guides;
pub mod http;
pub mod import;
pub mod inbox;
pub mod labels;
pub mod listing;
pub mod views;
pub mod lookups;
pub mod move_creates;
pub mod mcp;
pub mod merge;
pub mod merge3;
pub mod numbering;
pub mod oauth;
pub mod openapi;
pub mod parts;
pub mod pdf;
pub mod push;
pub mod pwa;
pub mod related;
pub mod create_from;
pub mod remote_access;
pub mod backups;
pub mod search;
pub mod stored_rollups;
pub mod uploadlink;
pub mod users;

use auth::{Actor, Scope};
pub use db::Db as Connection;
use serde_json::{json, Map, Value};
use std::cell::RefCell;

pub type ApiErr = (u16, &'static str, String, Option<String>);

/// One running workspace: database, live contract, and where the contract lives.
pub struct App {
    pub db: Connection,
    pub contract: Value,
    pub contract_path: String,
    pub throttle: users::Throttle,
    /// Where uploaded files are kept; `None` on a host with no file storage.
    pub files: Option<std::rc::Rc<dyn files::FileStore>>,
}

thread_local! {
    /// Who is acting and through which surface, for the audit log.
    static CTX: RefCell<(String, String)> = RefCell::new(("local".to_string(), "cli".to_string()));
}

pub fn set_ctx(actor: &str, surface: &str) {
    CTX.with(|c| *c.borrow_mut() = (actor.to_string(), surface.to_string()));
}

/// Who is acting and through which surface, as `set_ctx` last set them.
pub fn ctx() -> (String, String) {
    CTX.with(|c| c.borrow().clone())
}

thread_local! {
    /// The client address of the request being answered, and whether it can
    /// be relied on to tell one client from another (see `http::client_ip`).
    static CLIENT: RefCell<(Option<String>, bool)> = const { RefCell::new((None, false)) };
}

/// Sets the client address for this thread's current request (`None`: no
/// request, such as the command line or the automation runner).
pub fn set_client_ip(ip: Option<String>, reliable: bool) {
    CLIENT.with(|c| *c.borrow_mut() = (ip, reliable));
}

/// The client address of the current request, as recorded in the audit log.
pub fn client_ip() -> Option<String> {
    CLIENT.with(|c| c.borrow().0.clone())
}

/// The client address when it really tells one client from another, for the
/// per-address login brake; `None` for this machine, an unknown address, or
/// one behind a proxy that is not trusted.
pub fn throttle_ip() -> Option<String> {
    CLIENT.with(|c| {
        let c = c.borrow();
        if c.1 { c.0.clone() } else { None }
    })
}

thread_local! {
    /// A time fixed with `set_time`, instead of the platform's.
    static FIXED_TIME: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The time fixed on this thread with `set_time`, if any.
pub fn fixed_time() -> Option<u64> {
    FIXED_TIME.with(std::cell::Cell::get)
}

/// Fixes the time on this thread (`None`: the platform's clock again). For
/// tests of what happens at a time: date triggers, schedules, retries.
pub fn set_time(millis: Option<u64>) {
    FIXED_TIME.with(|t| t.set(millis));
}

/// Milliseconds since 1970. The one place that asks the platform for the time
/// (WebAssembly has no system clock of its own).
pub fn unix_millis() -> u64 {
    if let Some(t) = FIXED_TIME.with(std::cell::Cell::get) {
        return t;
    }
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as u64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
    }
}

/// Current time as ISO 8601 UTC with milliseconds, e.g. 2026-11-28T02:41:07.123Z.
pub fn now() -> String {
    iso(unix_millis())
}

/// Milliseconds since 1970 as ISO 8601 UTC with milliseconds.
pub fn iso(millis: u64) -> String {
    let (secs, ms) = ((millis / 1000) as i64, millis % 1000);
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

/// The workspace's offset from UTC in minutes, from `app.timezone` (a fixed
/// offset such as `"+08:00"`; `"+00:00"` when not set). Names such as
/// `Asia/Kuala_Lumpur` are not supported yet.
pub fn timezone_offset(contract: &Value) -> Result<i32, String> {
    match contract.get("app").and_then(|a| a.get("timezone")) {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v.as_str().and_then(keelson_expr::parse_offset).ok_or_else(|| {
            format!("app.timezone: must be a fixed offset from UTC such as \"+08:00\" or \"-05:00\", not {} (time zone names are not supported yet)", v)
        }),
    }
}

/// A moment for people to read, in the workspace's time zone:
/// `2026-12-06 11:14 (UTC+08:00)`, or `2026-12-06 03:14 UTC` without one.
pub fn local_time(contract: &Value, millis: u64) -> String {
    let off = timezone_offset(contract).unwrap_or(0);
    let shifted = (millis as i64).saturating_add(off as i64 * 60_000).max(0) as u64;
    let t = iso(shifted);
    let day_time = format!("{} {}", &t[..10], &t[11..16]);
    if off == 0 {
        format!("{} UTC", day_time)
    } else {
        let (sign, a) = if off < 0 { ('-', -off) } else { ('+', off) };
        format!("{} (UTC{}{:02}:{:02})", day_time, sign, a / 60, a % 60)
    }
}

/// Gives the rules on this thread the current time and the workspace's time
/// zone. Called at the start of every request, so all rules in one request
/// see the same instant.
pub fn set_clock(contract: &Value) {
    let offset_min = timezone_offset(contract).unwrap_or(0);
    keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: unix_millis() as i64, offset_min }));
}

/// A new record id: time first, so ids sort in creation order, then random.
pub fn new_id() -> String {
    let mut r = [0u8; 5];
    let _ = getrandom::getrandom(&mut r);
    format!("{:012x}{}", unix_millis(), r.iter().map(|b| format!("{:02x}", b)).collect::<String>())
}

/// Built-in templates (embedded) plus any `templates/<id>/contract.yaml` on disk.
pub fn template_text(id: &str) -> Option<String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    std::fs::read_to_string(format!("templates/{}/contract.yaml", id)).ok().or_else(|| match id {
        "crm" => Some(include_str!("../../../templates/crm/contract.yaml").to_string()),
        "empty" => Some(include_str!("../../../templates/empty/contract.yaml").to_string()),
        "wms" => Some(include_str!("../../../templates/wms/contract.yaml").to_string()),
        _ => None,
    })
}

pub fn template_ids() -> Vec<String> {
    let mut ids = vec!["crm".to_string(), "empty".to_string(), "wms".to_string()];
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

pub fn template_list() -> Value {
    let items: Vec<Value> = template_ids()
        .iter()
        .filter_map(|id| {
            let c = serde_yaml::from_str::<Value>(&template_text(id)?).ok()?;
            let ents: Vec<String> = c.get("entities").and_then(|e| e.as_object()).map(|m| m.keys().cloned().collect()).unwrap_or_default();
            Some(json!({
                "id": id,
                "title": c["app"]["title"].as_str().unwrap_or(id),
                "description": c["app"]["description"].as_str().unwrap_or(""),
                "version": c["app"]["version"].as_str().unwrap_or(""),
                "entities": ents,
                "empty": ents.is_empty(),
            }))
        })
        .collect();
    json!({ "items": items })
}

pub fn ensure_tables(db: &Connection, contract: &Value) -> Result<(), String> {
    // PostgreSQL has no implicit row order, so the audit log gets its own counter there
    let mut ddl = String::from(if db.is_postgres() {
        "CREATE TABLE IF NOT EXISTS _audit (seq BIGSERIAL PRIMARY KEY, entity TEXT, record_id TEXT, action TEXT, at TEXT, actor TEXT, surface TEXT, ip TEXT);"
    } else {
        "CREATE TABLE IF NOT EXISTS _audit (entity TEXT, record_id TEXT, action TEXT, at TEXT, actor TEXT, surface TEXT, ip TEXT);"
    });
    // databases created before actor/surface existed
    if !db.is_postgres() {
        let _ = db.execute("ALTER TABLE _audit ADD COLUMN actor TEXT", params![]);
        let _ = db.execute("ALTER TABLE _audit ADD COLUMN surface TEXT", params![]);
    }
    ddl.push_str(files::DDL);
    ddl.push_str(uploadlink::DDL);
    ddl.push_str(connectors::DDL);
    ddl.push_str(connectors::sending::DDL);
    ddl.push_str(numbering::DDL);
    ddl.push_str(assets::DDL);
    ddl.push_str(documents::DDL);
    ddl.push_str(automations::DDL);
    ddl.push_str(push::DDL);
    ddl.push_str(stored_rollups::DDL);
    ddl.push_str(merge::DDL);
    if let Some(ents) = contract.get("entities").and_then(|e| e.as_object()) {
        for name in ents.keys() {
            ddl.push_str(&format!(
                "CREATE TABLE IF NOT EXISTS \"{}\" (id TEXT PRIMARY KEY, data TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1, created_at TEXT, updated_at TEXT);",
                name
            ));
        }
    }
    db.execute_batch(&ddl).map_err(|e| format!("schema: {}", e))?;
    // audit logs from before the client address was recorded
    let _ = db.execute(if db.is_postgres() { "ALTER TABLE _audit ADD COLUMN IF NOT EXISTS ip TEXT" } else { "ALTER TABLE _audit ADD COLUMN ip TEXT" }, params![]);
    documents::migrate(db);
    connectors::migrate(db);
    connectors::sending::migrate(db);
    push::migrate(db);
    // databases created by an earlier build of automations
    for m in automations::MIGRATIONS {
        let _ = db.execute(m, params![]);
    }
    // date automations and schedules added or changed are armed from now
    automations::clock::sync(db, contract);
    ensure_indexes(db, contract);
    refresh_stored(db, contract);
    stored_rollups::refresh(db, contract);
    Ok(())
}

/// The fields of an entity that get an index: links to other records (`ref`),
/// `unique` and `searchable` fields, the lifecycle field, and any field marked
/// `index: true`, computed fields kept with the record included. These are the
/// fields Keelson looks up by and people filter on.
pub fn indexed_fields(edef: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for (name, f) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        let flag = |k: &str| f.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        if f.get("type").and_then(|t| t.as_str()) == Some("ref") || flag("unique") || flag("searchable") || flag("index") || numbering::is_numbered(f) {
            out.push(name.clone());
        }
    }
    out.extend(stored_computed(edef));
    if let Some(lf) = edef.get("lifecycle").and_then(|l| l.get("field")).and_then(|f| f.as_str()) {
        if !out.iter().any(|n| n == lf) {
            out.push(lf.to_string());
        }
    }
    out
}

/// Computed fields marked `index: true`. Every computed value is kept with the
/// record when it is written; one of these is worked out from the record's own
/// stored fields only (no link, rollup or clock), so the kept value is always
/// the value, and it gets an index: records can be found by it (`find` in
/// automations). Records written before it existed or changed are brought up
/// to date when the contract loads (`refresh_stored`).
pub fn stored_computed(edef: &Value) -> Vec<String> {
    edef.get("computed")
        .and_then(|c| c.as_object())
        .into_iter()
        .flatten()
        .filter(|(_, d)| d.get("index") == Some(&Value::Bool(true)) && d.get("expr").is_some())
        .map(|(k, _)| k.clone())
        .collect()
}

/// Contract checks for `index:` on a computed field.
pub fn stored_computed_errors(ename: &str, edef: &Value, name: &str, cdef: &Value) -> Vec<String> {
    let at = format!("{}.computed.{}.index", ename, name);
    match cdef.get("index") {
        None | Some(Value::Bool(false)) => return vec![],
        Some(Value::Bool(true)) => {}
        Some(_) => return vec![format!("{}: must be true or false", at)],
    }
    let Some(src) = cdef.get("expr").and_then(|e| e.as_str()) else { return vec![format!("{}: only a computed field with `expr` can be indexed, not a rollup", at)] };
    let mut errs = vec![];
    if !matches!(cdef.get("type").and_then(|t| t.as_str()), Some("text" | "email")) {
        errs.push(format!("{}: an indexed computed field must be `type: text` or `type: email`", at));
    }
    if let Ok(ast) = keelson_expr::parse(src) {
        let (_, calls) = keelson_expr::references(&ast);
        for p in keelson_expr::paths(&ast) {
            if p.len() > 1 || (edef.pointer(&format!("/fields/{}", p[0])).is_none() && !matches!(p[0].as_str(), "null" | "true" | "false")) {
                errs.push(format!("{}: `{}` is not a stored field of {}; an indexed computed field is worked out from the record's own stored fields only, so its kept value never goes stale", at, p.join("."), ename));
            }
        }
        for c in calls.iter().filter(|c| matches!(c.as_str(), "today" | "now")) {
            errs.push(format!("{}: it uses {}(), so its kept value would go stale; an indexed computed field cannot depend on the time", at, c));
        }
    }
    errs
}

/// Brings the kept value of each indexed computed field (`stored_computed`) up
/// to date on records written before it existed or last changed: once per
/// definition, remembered in `_stored_computed`; and, on every load, on
/// records that have none (loaded by `keelson import`, which runs no rules). A derived value, like an
/// index: the records' versions and audit are not touched.
pub fn refresh_stored(db: &Connection, contract: &Value) {
    let _ = db.execute_batch("CREATE TABLE IF NOT EXISTS _stored_computed (entity TEXT NOT NULL, field TEXT NOT NULL, expr TEXT NOT NULL, PRIMARY KEY (entity, field))");
    for (ent, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for f in stored_computed(edef) {
            let src = edef.pointer(&format!("/computed/{}/expr", f)).and_then(|e| e.as_str()).unwrap_or("").to_string();
            let done: Option<String> = db.query_row("SELECT expr FROM _stored_computed WHERE entity = ?1 AND field = ?2", params![ent, f], |r| r.get(0)).ok();
            // the expression unchanged: only records with no kept value (written around the rules, e.g. by `keelson import`), through the index
            let sql = if done.as_deref() == Some(src.as_str()) {
                format!("SELECT id, data FROM \"{}\" WHERE {} IS NULL", ent, db.data_field(&f))
            } else {
                format!("SELECT id, data FROM \"{}\"", ent)
            };
            let only: std::collections::BTreeSet<String> = [f.clone()].into_iter().collect();
            let computed = keelson_engine::Computed::compile_only(edef, &only);
            let rows: Vec<(String, String)> = match db.prepare(&sql) {
                Ok(mut st) => st.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?))).map(|r| r.flatten().collect()).unwrap_or_default(),
                Err(_) => continue,
            };
            let mut ok = true;
            for (id, data) in rows {
                let Ok(mut rec) = serde_json::from_str::<Value>(&data) else { continue };
                let before = rec.get(&f).cloned();
                computed.apply(edef, &mut rec);
                if rec.get(&f) != before.as_ref() {
                    // only if the record was not written meanwhile (a write keeps the value itself)
                    ok &= db.execute(&format!("UPDATE \"{}\" SET data = ?1 WHERE id = ?2 AND data = ?3", ent), params![rec.to_string(), id, data]).is_ok();
                }
            }
            if ok && done.as_deref() != Some(src.as_str()) {
                let _ = db.execute("DELETE FROM _stored_computed WHERE entity = ?1 AND field = ?2", params![ent, f]);
                let _ = db.execute("INSERT INTO _stored_computed (entity, field, expr) VALUES (?1, ?2, ?3)", params![ent, f, src]);
            }
        }
    }
}

/// The sets of fields an entity's `unique` says must be unique together:
/// `unique: [a, b]` is one set, `unique: [[a, b], [c, d]]` two.
pub fn unique_keys(edef: &Value) -> Vec<Vec<String>> {
    let Some(list) = edef.get("unique").and_then(|u| u.as_array()) else { return vec![] };
    let names = |a: &[Value]| a.iter().filter_map(|f| f.as_str().map(String::from)).collect::<Vec<_>>();
    let keys = if list.iter().all(Value::is_string) { vec![names(list)] } else { list.iter().filter_map(|k| k.as_array().map(|a| names(a))).collect() };
    keys.into_iter().filter(|k| !k.is_empty()).collect()
}

/// Contract checks for an entity's `unique` (fields unique together).
fn check_unique_keys(name: &str, def: &Value) -> Vec<String> {
    let Some(u) = def.get("unique") else { return vec![] };
    let at = format!("{}.unique", name);
    let shape = u.as_array().filter(|l| !l.is_empty() && (l.iter().all(Value::is_string) || l.iter().all(|k| k.as_array().is_some_and(|a| a.iter().all(Value::is_string)))));
    if shape.is_none() {
        return vec![format!("{}: list the fields that must be unique together, e.g. `unique: [catalogue_item, currency]`, or several such lists", at)];
    }
    let mut errs = vec![];
    for key in unique_keys(def) {
        if key.len() < 2 {
            errs.push(format!("{}: [{}] has one field; for that, mark the field itself `unique: true`", at, key.join(", ")));
        }
        for (i, f) in key.iter().enumerate() {
            match def.get("fields").and_then(|x| x.get(f)) {
                _ if key[..i].contains(f) => errs.push(format!("{}: `{}` is named twice", at, f)),
                None if def.get("computed").and_then(|x| x.get(f)).is_some() => errs.push(format!("{}: `{}` is computed; only stored fields can be unique", at, f)),
                None => errs.push(format!("{}: `{}` is not a field of {}", at, f, name)),
                Some(d) if d.get("type").and_then(|t| t.as_str()) == Some("file") => errs.push(format!("{}: `{}` is a file field, which cannot be unique", at, f)),
                Some(_) => {}
            }
        }
    }
    errs
}

/// The name Keelson gives the index on `entity.field` (`field` is `a+b` for
/// fields unique together); only indexes named this way are ever created or
/// dropped by Keelson.
pub fn index_name(ent: &str, field: &str) -> String {
    format!("kx_{}_{}", ent, field)
}

/// Keep each entity's indexes in step with the contract: create the ones it
/// needs and drop the ones it no longer needs. Indexes only make reads faster,
/// so a database that refuses one still works; the failure is only logged.
pub fn ensure_indexes(db: &Connection, contract: &Value) {
    let Some(ents) = contract.get("entities").and_then(|e| e.as_object()) else { return };
    // PostgreSQL cuts names at 63 bytes; compare with what it keeps, or a long
    // name would be dropped and made again on every start
    let fit = |n: String| if db.is_postgres() && n.len() > 63 { n[..63].to_string() } else { n };
    for (ent, edef) in ents {
        // one field each, then the fields that are unique together (`unique: [a, b]`)
        let mut want: Vec<(String, Vec<String>)> = indexed_fields(edef).into_iter().map(|f| (index_name(ent, &f), vec![f])).collect();
        want.extend(unique_keys(edef).into_iter().map(|k| (index_name(ent, &k.join("+")), k)));
        for (name, cols) in &want {
            let exprs: Vec<String> = cols.iter().map(|f| db.data_field(f)).collect();
            let sql = format!("CREATE INDEX IF NOT EXISTS \"{}\" ON \"{}\" ({})", name, ent, exprs.join(", "));
            if let Err(e) = db.execute(&sql, params![]) {
                eprintln!("keelson: could not create index on {}.{}: {}", ent, cols.join("+"), e);
            }
        }
        // an indexed email field is also found ignoring case and spaces (`find` in automations)
        for f in indexed_fields(edef).into_iter().filter(|f| lookups::email_field(edef, f)) {
            let name = format!("{}_ci", index_name(ent, &f));
            let sql = format!("CREATE INDEX IF NOT EXISTS \"{}\" ON \"{}\" ({})", name, ent, lookups::match_sql(db, edef, &f));
            if let Err(e) = db.execute(&sql, params![]) {
                eprintln!("keelson: could not create index on {}.{}: {}", ent, f, e);
            }
            want.push((name, vec![f]));
        }
        let mut want: Vec<String> = want.into_iter().map(|(n, _)| fit(n)).collect();
        for (name, expr) in db.list_indexes(ent, edef) {
            if let Err(e) = db.execute(&format!("CREATE INDEX IF NOT EXISTS \"{name}\" ON \"{ent}\" ({expr})"), params![]) {
                eprintln!("keelson: could not create index {name}: {e}");
            }
            want.push(name);
        }
        let existing_sql = if db.is_postgres() {
            "SELECT indexname FROM pg_indexes WHERE tablename = ?1"
        } else {
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = ?1"
        };
        let prefix = format!("kx_{}_", ent);
        let existing: Vec<String> = match db.prepare(existing_sql) {
            Ok(mut st) => st.query_map(params![ent.as_str()], |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect()).unwrap_or_default(),
            Err(_) => vec![],
        };
        for name in existing.into_iter().filter(|n| n.starts_with(&prefix)) {
            if !want.contains(&name) {
                let _ = db.execute(&format!("DROP INDEX IF EXISTS \"{}\"", name), params![]);
            }
        }
    }
}

/// The contract tests a request carries (`cases`: a list, or YAML text), if any.
fn cases_in(b: &Map<String, Value>) -> Result<Option<Vec<Value>>, ApiErr> {
    match b.get("cases") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => Ok(Some(a.clone())),
        Some(Value::String(t)) => cases::parse(t).map(Some).map_err(|e| (422, "invalid_cases", e, Some("cases".to_string()))),
        Some(_) => Err((422, "invalid_cases", "cases: a list of cases, or their YAML".to_string(), Some("cases".to_string()))),
    }
}

/// Setup mode only: write the chosen template as the workspace contract and load it.
pub fn create_workspace(db: &Connection, contract_path: &str, body: &str) -> Result<Value, ApiErr> {
    let b = parse_body(body)?;
    let id = b.get("template").and_then(|v| v.as_str()).unwrap_or("");
    let text = template_text(id).ok_or((422, "unknown_template", format!("unknown template `{}`", id), Some("template".to_string())))?;
    // the same checks as any other contract: names, types, expressions, access rules
    let c = changes::parse_and_check(&text).map_err(|errs| (422, "invalid_template", errs.join("; "), None))?;
    if let Some(dir) = std::path::Path::new(contract_path).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if changes::current_version(db) > 0 {
        return Err((409, "workspace_exists", "this workspace already has a contract".to_string(), None));
    }
    // Where there is a disk, the contract is also kept as a file. create_new: never overwrite one.
    if !cfg!(target_arch = "wasm32") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(contract_path)
            .map_err(|e| (409, "workspace_exists", format!("cannot create {}: {}", contract_path, e), None))?;
        f.write_all(text.as_bytes()).map_err(|e| (500, "io_error", e.to_string(), None))?;
    }
    ensure_tables(db, &c).map_err(|e| (500, "db_error", e, None))?;
    changes::record_version(db, &text, "setup", None, &format!("created from template `{}`", id)).map_err(|e| (500, "db_error", e, None))?;
    audit(db, "_workspace", id, "create_from_template");
    Ok(c)
}

pub fn check_contract(c: &Value) -> Vec<String> {
    let mut errs = views::check(c);
    errs.extend(related::check(c));
    errs.extend(create_from::check(c));
    if let Err(e) = timezone_offset(c) {
        errs.push(e);
    }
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
                                Some(t) if !FIELD_TYPES.contains(&t) => {
                                    errs.push(format!("{}.{}: unknown type `{}` (use {})", name, fname, t, FIELD_TYPES.join(", ")))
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
                            if t == Some("file") {
                                errs.extend(files::check_field(&format!("{}.{}", name, fname), fdef));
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
                for section in ["fields", "computed"] {
                    for (fname, fdef) in def.get(section).and_then(Value::as_object).into_iter().flatten() {
                        if let Some(currency) = fdef.get("currency") {
                            let prefix = format!("{name}.{fname}");
                            if fdef["type"] != "money" {
                                errs.push(format!("{prefix}: currency is only allowed on money fields"));
                            } else if let Some(field) = currency.as_str() {
                                let target = def["fields"].get(field).or_else(|| def["computed"].get(field));
                                let fixed_code = field.len() == 3 && field.bytes().all(|b| b.is_ascii_uppercase());
                                match target {
                                    // a fixed currency for every value (`currency: MYR`)
                                    None if fixed_code => {}
                                    None => errs.push(format!("{prefix}: currency `{field}` is not a field of {name} (name a field, or a fixed code such as MYR)")),
                                    Some(f) if !matches!(f["type"].as_str(), Some("enum" | "text")) => errs.push(format!("{prefix}: currency `{field}` must be enum or text")),
                                    _ => {}
                                }
                            } else {
                                errs.push(format!("{prefix}: currency must name an enum or text field"));
                            }
                        }
                        // Formatted text is stored and served as written.
                        if let Some(format) = fdef.get("format") {
                            match format.as_str() {
                                Some(format @ ("html" | "markdown")) if fdef["type"] != "text" => {
                                    errs.push(format!("{name}.{fname}: format `{format}` is only allowed on text fields"));
                                }
                                Some("html" | "markdown") => {}
                                _ => errs.push(format!("{name}.{fname}: format must be `html` or `markdown`")),
                            }
                        }
                    }
                }
                errs.extend(check_unique_keys(name, def));
            }
        }
    }
    errs.extend(parts::check(c));
    errs.extend(check_locks(c));
    errs.extend(merge::check(c));
    errs
}

/// Every field type a contract may use. `email`, `phone` and `url` are text
/// that must also look like what they say.
pub const FIELD_TYPES: [&str; 13] = ["text", "email", "phone", "url", "number", "money", "date", "datetime", "enum", "ref", "bool", "user", "file"];

/// One address, `name@domain.tld`, with no spaces.
pub fn is_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else { return false };
    !local.is_empty() && !s.chars().any(|c| c.is_whitespace()) && !domain.contains('@') && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.') && domain.rsplit('.').next().map(|t| t.len() >= 2).unwrap_or(false)
}

/// A phone number as people write it: digits with an optional leading `+`,
/// spaces, dashes, dots and brackets; 6 to 15 digits in all.
pub fn is_phone(s: &str) -> bool {
    let body = s.strip_prefix('+').unwrap_or(s);
    let digits = body.chars().filter(|c| c.is_ascii_digit()).count();
    body.chars().all(|c| c.is_ascii_digit() || " -.()".contains(c)) && (6..=15).contains(&digits)
}

/// A web address starting with http:// or https://, with a host.
pub fn is_url(s: &str) -> bool {
    let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"));
    match rest {
        Some(r) => {
            let host = r.split(['/', '?', '#']).next().unwrap_or("");
            !host.is_empty() && host.contains('.') && !s.chars().any(|c| c.is_whitespace())
        }
        None => false,
    }
}

/// What to call a field in a message: its `label` if the contract gives one.
pub fn label(name: &str, fdef: &Value) -> String {
    match fdef.get("label").and_then(|l| l.as_str()) {
        Some(l) if !l.is_empty() => l.to_string(),
        _ => format!("`{}`", name),
    }
}

/// A real calendar date in YYYY-MM-DD form.
pub fn is_iso_date(s: &str) -> bool {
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
pub fn check_unique(db: &Connection, ent: &str, edef: &Value, data: &Map<String, Value>, own_id: Option<&str>) -> Result<(), ApiErr> {
    let Some(fields) = edef.get("fields").and_then(|f| f.as_object()) else { return Ok(()) };
    for (name, def) in fields {
        if !def.get("unique").and_then(|u| u.as_bool()).unwrap_or(false) && !numbering::is_numbered(def) {
            continue;
        }
        let Some(v) = data.get(name).filter(|v| !v.is_null() && v.as_str() != Some("")) else { continue };
        // Text values (the usual case: emails, codes, names) compare on the
        // indexed expression; other values keep the typed JSON comparison.
        let clash: i64 = match v.as_str() {
            Some(s) => db.query_row(
                &format!("SELECT COUNT(*) FROM \"{}\" WHERE {} = ?1 AND id != ?2", ent, db.data_field(name)),
                params![s, own_id.unwrap_or("")],
                |r| r.get(0),
            ),
            None => db.query_row(
                &format!("SELECT COUNT(*) FROM \"{}\" WHERE {} AND id != ?3", ent, db.json_equals("data", 1, 2)),
                params![db.json_key(name), v.to_string(), own_id.unwrap_or("")],
                |r| r.get(0),
            ),
        }
        .unwrap_or(0);
        if clash > 0 {
            let next = codes::next_free_note(db, ent, name, def, data);
            return Err((422, "not_unique", format!("{} must be unique: another {} already has {}{}", label(name, def), ent, v, next), Some(name.clone())));
        }
    }
    // fields unique together (`unique: [a, b]`): checked only when every one has a value
    for key in unique_keys(edef) {
        let vals: Vec<&Value> = key.iter().filter_map(|f| data.get(f).filter(|v| !v.is_null() && v.as_str() != Some(""))).collect();
        if vals.len() < key.len() {
            continue;
        }
        let (mut conds, mut ps): (Vec<String>, Vec<crate::db::Param>) = (vec![], vec![]);
        for (f, v) in key.iter().zip(vals) {
            match v.as_str() {
                // text on the indexed expression, as for a single field
                Some(s) => {
                    ps.push(crate::db::Param::Text(s.to_string()));
                    conds.push(format!("{} = ?{}", db.data_field(f), ps.len()));
                }
                None => {
                    ps.push(crate::db::Param::Text(db.json_key(f)));
                    ps.push(crate::db::Param::Text(v.to_string()));
                    conds.push(db.json_equals("data", ps.len() - 1, ps.len()));
                }
            }
        }
        ps.push(crate::db::Param::Text(own_id.unwrap_or("").to_string()));
        let sql = format!("SELECT COUNT(*) FROM \"{}\" WHERE {} AND id != ?{}", ent, conds.join(" AND "), ps.len());
        let clash: i64 = db.query_row(&sql, ps, |r| r.get(0)).unwrap_or(0);
        if clash > 0 {
            let names: Vec<String> = key.iter().map(|f| label(f, &edef["fields"][f])).collect();
            // the values are not repeated: the person may not see all of them
            return Err((422, "not_unique", format!("{} must be unique together: another {} already has the same {}", names.join(" and "), ent, if key.len() == 2 { "pair" } else { "values" }), Some(key[0].clone())));
        }
    }
    Ok(())
}

/// `now` for a `default: now` date-time field, `today` for a `default: today` date field.
pub fn clock_default(fdef: &Value) -> Option<&'static str> {
    match (fdef.get("type").and_then(Value::as_str), fdef.get("default").and_then(Value::as_str)) {
        (Some("datetime"), Some("now")) => Some("now"),
        (Some("date"), Some("today")) => Some("today"),
        _ => None,
    }
}

pub fn validate(edef: &Value, input: &Map<String, Value>, base: Option<Map<String, Value>>) -> Result<Map<String, Value>, ApiErr> {
    let mut out = input_with_defaults(edef, input, base)?;
    validate_values(edef, &mut out, true)?;
    Ok(out)
}

fn input_with_defaults(edef: &Value, input: &Map<String, Value>, base: Option<Map<String, Value>>) -> Result<Map<String, Value>, ApiErr> {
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
    for (k, fdef) in fields.iter().filter(|_| creating) {
        // `default: now` / `today` on a date-time / date field: the moment of creation, also when sent empty
        if let Some(kw) = clock_default(fdef) {
            if out.get(k).is_none_or(|v| v.is_null() || v.as_str() == Some("")) {
                if let Some(v) = approvals::clock_value(kw, &now()) {
                    out.insert(k.clone(), v);
                }
            }
        }
        if !out.contains_key(k) {
            // `current_user` is a keyword, filled in (or left empty) by whoever creates the record
            if let Some(d) = fdef.get("default").filter(|d| d.as_str() != Some("current_user")) {
                out.insert(k.clone(), d.clone());
            }
        }
    }
    Ok(out)
}

fn require_value(k: &str, fdef: &Value) -> Result<(), ApiErr> {
    // A code is assigned on create and may never be cleared.
    if fdef.get("required").and_then(Value::as_bool).unwrap_or(false) || fdef.get("code").is_some() {
        return Err((422, "required", format!("{} is required", label(k, fdef)), Some(k.into())));
    }
    Ok(())
}

fn validate_values(edef: &Value, out: &mut Map<String, Value>, required: bool) -> Result<(), ApiErr> {
    for (k, fdef) in edef.get("fields").and_then(Value::as_object).into_iter().flatten() {
        let val = out.get(k).cloned().unwrap_or(Value::Null);
        let missing = val.is_null() || val.as_str().map(|s| s.is_empty()).unwrap_or(false);
        if missing {
            if required {
                require_value(k, fdef)?;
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
            "datetime" => match val.as_str().and_then(keelson_expr::normalize_datetime) {
                // kept in UTC, so text order is time order
                Some(utc) => {
                    out.insert(k.clone(), Value::String(utc));
                }
                None => return Err((422, "invalid_datetime", format!("{} must be a date and time with a time zone, such as 2026-11-29T09:30:00+08:00 or 2026-11-29T01:30:00Z", label(k, fdef)), Some(k.clone()))),
            },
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
            "email" => {
                if !val.as_str().map(|s| is_email(s.trim())).unwrap_or(false) {
                    return Err((422, "invalid_email", format!("{} must be an email address, such as name@example.com", label(k, fdef)), Some(k.clone())));
                }
            }
            "phone" => {
                if !val.as_str().map(|s| is_phone(s.trim())).unwrap_or(false) {
                    return Err((422, "invalid_phone", format!("{} must be a phone number, such as +60 12-345 6789", label(k, fdef)), Some(k.clone())));
                }
            }
            "url" if !val.as_str().map(|s| is_url(s.trim())).unwrap_or(false) => {
                return Err((422, "invalid_url", format!("{} must be a web address starting with https://", label(k, fdef)), Some(k.clone())));
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn record(id: &str, version: i64, created: &str, updated: &str, data: &str) -> Value {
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

pub fn get_one(db: &Connection, ent: &str, id: &str) -> Result<Value, ApiErr> {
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

pub const META: [&str; 4] = ["id", "version", "created_at", "updated_at"];

pub fn declared(edef: &Value, k: &str) -> bool {
    META.contains(&k) || edef.get("fields").and_then(|f| f.get(k)).is_some() || edef.get("computed").and_then(|f| f.get(k)).is_some()
}

/// Only fields the live contract declares are shown. Values of fields removed
/// from the contract stay in storage (never lose data) but are hidden.
pub fn visible(edef: &Value, mut rec: Value) -> Value {
    if let Value::Object(m) = &mut rec {
        m.retain(|k, _| declared(edef, k));
    }
    rec
}

pub fn audit(db: &Connection, ent: &str, id: &str, action: &str) {
    let _ = audit_checked(db, ent, id, action);
}

fn audit_checked(db: &Connection, ent: &str, id: &str, action: &str) -> Result<usize, ApiErr> {
    let (actor, surface) = CTX.with(|c| c.borrow().clone());
    db.execute(
        "INSERT INTO _audit (entity, record_id, action, at, actor, surface, ip) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![ent, id, action, now(), actor, surface, client_ip()],
    ).map_err(dberr)
}

pub fn dberr(e: db::DbErr) -> ApiErr {
    (400, "db_error", e.to_string(), None)
}

pub fn parse_body(body: &str) -> Result<Map<String, Value>, ApiErr> {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err((400, "bad_request", "body must be a JSON object".to_string(), None)),
    }
}

/// Engine rules on every write: lifecycle transition, computed fields, invariants.
/// Rollups: computed fields that total up child records, for example
/// `total: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: line_total } }`.
/// An optional `where` counts only the children for which it is exactly true.
/// They are worked out from the children as they are now (each child's own
/// computed fields included), never from a stored copy.
pub fn apply_rollups(db: &Connection, contract: &Value, ent: &str, edef: &Value, id: Option<&str>, rec: &mut Value) {
    rollups_with(&lookups::Loader::new(db, contract), ent, edef, id, rec, 0);
}

/// `apply_rollups` with a loader shared across the operation, so the records
/// the children read through links are read once. `link_depth` is how many
/// links away from the record being worked on this one is.
pub fn rollups_with(loader: &lookups::Loader, ent: &str, edef: &Value, id: Option<&str>, rec: &mut Value, link_depth: usize) {
    rollups_at(loader, ent, edef, id, rec, 0, link_depth, None);
}

/// Everything a record's rules need, worked out fresh: rollups, the records it
/// reads through links (left in `rec` under `keelson_expr::LINKS_KEY` for the
/// rules that follow; `visible` or `lookups::detach` removes them), then
/// computed fields.
pub fn work_out(loader: &lookups::Loader, ent: &str, edef: &Value, id: Option<&str>, rec: &mut Value) {
    rollups_with(loader, ent, edef, id, rec, 0);
    loader.attach(ent, edef, rec, 0);
    keelson_engine::apply_computed(edef, rec);
}

/// Rollups of rollups are worked out fresh down to this depth, so a total over
/// children (or a `where` on them) never reads a child's stale stored total.
const ROLLUP_DEPTH: usize = 8;

#[allow(clippy::too_many_arguments)]
fn rollups_at(loader: &lookups::Loader, ent: &str, edef: &Value, id: Option<&str>, rec: &mut Value, depth: usize, link_depth: usize, only: Option<&std::collections::BTreeSet<String>>) {
    let contract = loader.contract;
    let Some(computed) = edef.get("computed").and_then(|c| c.as_object()) else { return };
    for (name, cdef) in computed {
        if only.is_some_and(|s| !s.contains(name)) { continue; }
        let Some(r) = cdef.get("rollup") else { continue };
        // a kept total (`store: true`): one stored row, not a walk over every child
        if stored_rollups::is_stored(cdef) {
            let v = loader.kept_rollup(ent, name, id);
            if let Some(o) = rec.as_object_mut() {
                o.insert(name.clone(), v);
            }
            continue;
        }
        let child = r.get("entity").and_then(|e| e.as_str()).unwrap_or("");
        let via = r.get("via").and_then(|e| e.as_str()).unwrap_or("");
        let op = r.get("op").and_then(|e| e.as_str()).unwrap_or("count");
        let field = r.get("field").and_then(|e| e.as_str()).unwrap_or("");
        let cdef_child = contract.get("entities").and_then(|e| e.get(child)).cloned().unwrap_or(Value::Null);
        let mut values: Vec<f64> = vec![];
        let mut count = 0usize;
        // `latest` / `earliest`: the child with the greatest / least `by` so far (its `by`, id and `field`)
        let by = r.get("by").and_then(|e| e.as_str()).unwrap_or("");
        let mut pick: Option<(Value, String, Value)> = None;
        if let (Some(id), false) = (id, cdef_child.is_null()) {
            let child_computed = keelson_engine::Computed::compile(&cdef_child);
            // `where` picks the children that count, e.g. only approved leave
            let filter_src = r.get("where").and_then(|w| w.as_str());
            let filter = filter_src.map(keelson_expr::parse);
            // All rollups over this child group share one worked child, including
            // the union of lookup paths used by their independent filters.
            let filters: Vec<&str> = computed.iter().filter(|(n, d)| only.is_none_or(|s| s.contains(*n)) && d.pointer("/rollup/entity").and_then(Value::as_str) == Some(child) && d.pointer("/rollup/via").and_then(Value::as_str) == Some(via)).filter_map(|(_, d)| d.pointer("/rollup/where").and_then(Value::as_str)).collect();
            for (cid, mut c) in loader.children(child, via, id) {
                let key = (child.to_string(), cid.clone(), depth, link_depth, filters.join("\n"));
                let cached = loader.worked.borrow().get(&key).cloned();
                if let Some(worked) = cached { c = worked; } else {
                    if depth < ROLLUP_DEPTH {
                        rollups_at(loader, child, &cdef_child, Some(&cid), &mut c, depth + 1, link_depth, None);
                    }
                    if link_depth < lookups::MAX_DEPTH {
                        loader.attach_for_all(child, &cdef_child, &mut c, link_depth, &filters);
                    }
                    child_computed.apply(&cdef_child, &mut c);
                    loader.worked.borrow_mut().insert(key, c.clone());
                }
                let counts = match &filter {
                    None => true,
                    Some(Ok(e)) => keelson_expr::eval(e, &keelson_engine::bindings(&cdef_child, &c)) == Ok(Value::Bool(true)),
                    Some(Err(_)) => false,
                };
                if !counts {
                    continue;
                }
                count += 1;
                if op == "latest" || op == "earliest" {
                    let key = c.get(by).cloned().unwrap_or(Value::Null);
                    let better = match &pick {
                        _ if key.is_null() || key.as_str() == Some("") => false,
                        None => true,
                        Some((best, best_id, _)) => {
                            let o = order(&key, best).then_with(|| cid.cmp(best_id));
                            if op == "latest" { o.is_gt() } else { o.is_lt() }
                        }
                    };
                    if better {
                        pick = Some((key, cid.clone(), c.get(field).cloned().unwrap_or(Value::Null)));
                    }
                } else if let Some(n) = c.get(field).and_then(|v| v.as_f64()) {
                    values.push(n);
                }
            }
        }
        let _ = ent;
        let out = match op {
            "latest" | "earliest" => pick.map(|p| p.2).unwrap_or(Value::Null),
            "count" => json!(count),
            // `Sum` for f64 starts at -0.0, so a total of nothing would show as "-0"
            "sum" => json!(values.iter().fold(0.0, |a, b| a + b)),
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

/// How a `latest` / `earliest` rollup orders its `by` values: numbers by
/// size, text (dates and datetimes included) as text, false before true;
/// numbers before text before anything else, so a mix still has one order.
fn order(a: &Value, b: &Value) -> std::cmp::Ordering {
    let rank = |v: &Value| match v {
        Value::Number(_) => 0,
        Value::String(_) => 1,
        Value::Bool(_) => 2,
        _ => 3,
    };
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64().unwrap_or(0.0).total_cmp(&y.as_f64().unwrap_or(0.0)),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => rank(a).cmp(&rank(b)),
    }
}

/// A stored record as a caller should see it: rollups and computed fields
/// recalculated, and only the fields the live contract declares.
pub fn fresh(db: &Connection, contract: &Value, ent: &str, edef: &Value, rec: Value) -> Value {
    fresh_with(&lookups::Loader::new(db, contract), ent, edef, rec)
}

/// `fresh` with a loader shared across the operation (a list).
pub fn fresh_with(loader: &lookups::Loader, ent: &str, edef: &Value, mut rec: Value) -> Value {
    let id = rec.get("id").and_then(|i| i.as_str()).map(|s| s.to_string());
    work_out(loader, ent, edef, id.as_deref(), &mut rec);
    visible(edef, rec)
}

/// How a record is locked by its lifecycle, if it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lock {
    /// `lock_terminal: true` and in a terminal state: nothing may change.
    Final,
    /// In one of `lock_states`: only the lifecycle's moves may be made (and
    /// the fields their `set` fills are filled); nothing else may change.
    Moves,
}

/// The lock a record of `edef` is under in its current state `cur`.
pub fn lock_of(edef: &Value, cur: &Value) -> Option<Lock> {
    let lc = edef.get("lifecycle").filter(|l| l.is_object())?;
    let field = lc.get("field").and_then(|f| f.as_str()).unwrap_or("");
    let state = cur.get(field).cloned().unwrap_or(Value::Null);
    let listed = |k: &str| lc.get(k).and_then(|t| t.as_array()).map(|t| t.contains(&state)).unwrap_or(false);
    if lc.get("lock_terminal").and_then(|l| l.as_bool()) == Some(true) && listed("terminal") {
        return Some(Lock::Final);
    }
    listed("lock_states").then_some(Lock::Moves)
}

/// The names of the moves that lead out of the state `cur` is in.
fn moves_from(edef: &Value, cur: &Value) -> Vec<String> {
    let field = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).unwrap_or("");
    let state = cur.get(field).cloned().unwrap_or(Value::Null);
    edef.pointer("/lifecycle/transitions")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
        .filter(|t| t.get("from").and_then(|f| f.as_array()).map(|f| f.contains(&state)).unwrap_or(false))
        .filter_map(|t| t.get("name").and_then(|n| n.as_str()).or_else(|| t.get("to").and_then(|n| n.as_str())).map(String::from))
        .collect()
}

/// A locked record (`lock_terminal` in a terminal state, or one of
/// `lock_states`) cannot be deleted, and its parts cannot change.
pub fn check_locked(ent: &str, edef: &Value, cur: &Value) -> Result<(), ApiErr> {
    let Some(lock) = lock_of(edef, cur) else { return Ok(()) };
    let field = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).unwrap_or("");
    let state = cur.get(field).and_then(|s| s.as_str()).unwrap_or("final");
    let msg = match lock {
        Lock::Final => format!("this {} is {} and can no longer be changed", ent, state),
        Lock::Moves => format!("this {} is {} and can no longer be changed; only its moves can be made", ent, state),
    };
    Err((409, "record_locked", msg, Some(field.to_string())))
}

/// An update of a record in one of its `lock_states` (`old`, as stored) to
/// `new` (validated, before the move fills anything): it must change the
/// lifecycle field and nothing else. A field sent with the value it already
/// has is fine (a form sends every field); fields the move's `set` fills were
/// taken out of the request before. A change of stage with no move leading
/// there is left for the lifecycle check to refuse with its own message.
pub fn check_lock_moves(ent: &str, edef: &Value, old: &Value, new: &Map<String, Value>) -> Result<(), ApiErr> {
    check_lock_moves_as(ent, edef, old, new, None)
}

fn check_lock_moves_as(ent: &str, edef: &Value, old: &Value, new: &Map<String, Value>, actor: Option<&Actor>) -> Result<(), ApiErr> {
    if lock_of(edef, old) != Some(Lock::Moves) {
        return Ok(());
    }
    let field = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).unwrap_or("");
    let state = old.get(field).and_then(|s| s.as_str()).unwrap_or("locked");
    let moves = moves_from(edef, old);
    let only = if moves.is_empty() { "it has no moves from here".to_string() } else { format!("only its moves can be made ({})", moves.join(", ")) };
    let declared_fields = edef.get("fields").and_then(|f| f.as_object());
    // the fields the move being made takes as input (a reason, a reference)
    let from = old.get(field).cloned().unwrap_or(Value::Null);
    let to = new.get(field).cloned().unwrap_or(Value::Null);
    let inputs: Vec<&str> = edef
        .pointer("/lifecycle/transitions")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
        .filter(|t| t.get("to") == Some(&to) && t.get("from").and_then(|f| f.as_array()).map(|f| f.contains(&from)).unwrap_or(false))
        .flat_map(|t| t.get("inputs").and_then(|i| i.as_array()).into_iter().flatten().filter_map(|i| i.as_str()))
        .collect();
    for (k, v) in new {
        if k == field || !declared_fields.map(|f| f.contains_key(k)).unwrap_or(false) || (to != from && inputs.contains(&k.as_str())) {
            continue;
        }
        let before = old.get(k).unwrap_or(&Value::Null);
        // a file is the same file whether it is sent as an id or as its description
        let same = if edef.pointer(&format!("/fields/{}/type", k)).and_then(|t| t.as_str()) == Some("file") { files::ids_in(Some(v)) == files::ids_in(Some(before)) } else { same_value(v, before) };
        if !same && !actor.is_some_and(|a| connectors::sending::fills_result(a, edef, k, old, new)) {
            let fdef = edef.pointer(&format!("/fields/{}", k)).cloned().unwrap_or(Value::Null);
            return Err((409, "record_locked", format!("this {} is {} and {} can no longer be changed; {}", ent, state, label(k, &fdef), only), Some(k.clone())));
        }
    }
    if new.get(field).unwrap_or(&Value::Null) == old.get(field).unwrap_or(&Value::Null) {
        return Err((409, "record_locked", format!("this {} is {} and can no longer be changed; {}", ent, state, only), Some(field.to_string())));
    }
    Ok(())
}

/// Is a value sent back the value a field holds? As a form sends it back:
/// numbers by value (`100` is `100.0`), and no value, `null` and `''` alike.
pub fn same_value(a: &Value, b: &Value) -> bool {
    let empty = |v: &Value| v.is_null() || v.as_str() == Some("");
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ if empty(a) && empty(b) => true,
        _ => a == b,
    }
}

/// Contract checks for the locks of a lifecycle: `lock_terminal` is true or
/// false, `lock_states` a list of its states.
pub fn check_locks(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        let Some(lc) = edef.get("lifecycle").filter(|l| l.is_object()) else { continue };
        if lc.get("lock_terminal").map(|l| !l.is_boolean()).unwrap_or(false) {
            errs.push(format!("{}.lifecycle.lock_terminal: must be true or false", ename));
        }
        // a move's `inputs`: fields of this entity the move may fill when made,
        // even in a locked state (not the lifecycle field, not a numbered field)
        let lfield = lc.get("field").and_then(|f| f.as_str()).unwrap_or("");
        for t in lc.get("transitions").and_then(|t| t.as_array()).into_iter().flatten() {
            let Some(inp) = t.get("inputs") else { continue };
            let tname = t.get("name").and_then(|n| n.as_str()).or_else(|| t.get("to").and_then(|n| n.as_str())).unwrap_or("?");
            let Some(list) = inp.as_array() else {
                errs.push(format!("{}.lifecycle.transitions.{}.inputs: must be a list of fields, e.g. [void_reason]", ename, tname));
                continue;
            };
            for i in list {
                match i.as_str() {
                    Some(f) if f == lfield => errs.push(format!("{}.lifecycle.transitions.{}.inputs: `{}` is the lifecycle field; the move sets it", ename, tname, f)),
                    Some(f) => match edef.pointer(&format!("/fields/{}", f)) {
                        None => errs.push(format!("{}.lifecycle.transitions.{}.inputs: `{}` is not a field of {}", ename, tname, f, ename)),
                        Some(fd) if crate::numbering::is_numbered(fd) => errs.push(format!("{}.lifecycle.transitions.{}.inputs: `{}` is numbered by the engine", ename, tname, f)),
                        _ => {}
                    },
                    None => errs.push(format!("{}.lifecycle.transitions.{}.inputs: each entry must be a field name", ename, tname)),
                }
            }
        }
        let Some(ls) = lc.get("lock_states") else { continue };
        let Some(list) = ls.as_array() else {
            errs.push(format!("{}.lifecycle.lock_states: must be a list of states, e.g. [Issued]", ename));
            continue;
        };
        // the states: `states`, or else the values of the lifecycle field
        let field = lc.get("field").and_then(|f| f.as_str()).unwrap_or("");
        let states = lc.get("states").and_then(|s| s.as_array()).or_else(|| edef.pointer(&format!("/fields/{}/values", field)).and_then(|v| v.as_array()));
        for s in list {
            match s.as_str() {
                Some(_) if states.map(|st| st.contains(s)).unwrap_or(false) => {}
                Some(name) => errs.push(format!("{}.lifecycle.lock_states: `{}` is not a state of the lifecycle", ename, name)),
                None => errs.push(format!("{}.lifecycle.lock_states: each entry must be a state name", ename)),
            }
        }
    }
    errs
}

#[allow(clippy::too_many_arguments)]
pub fn rules(db: &Connection, contract: &Value, ent: &str, id: Option<&str>, edef: &Value, old: Option<&Value>, data: Map<String, Value>, actor: &Actor) -> Result<Map<String, Value>, ApiErr> {
    let mut rec = Value::Object(data);
    let loader = lookups::Loader::new(db, contract);
    // who may make this move, and what it fills in (before anything reads those fields)
    let mv = keelson_engine::find_move(edef, old, &rec);
    if let Some(t) = mv {
        approvals::apply(&loader, ent, edef, id, old, t, actor, &mut rec)?;
    }
    approvals::protect_set_fields(edef, mv, old, &rec, actor)?;
    numbering::protect(edef, old, &rec)?;
    // a connector's fields: only the connector changes them
    connectors::protect(edef, actor, old, &rec)?;
    // every create path, not only POST: a connector entity's records come from its connector
    if old.is_none() {
        connectors::check_create(ent, edef, actor)?;
    }
    // the send move: the document attached and the mail answered must be ones this person may read
    if connectors::sending::is_on(edef, mv) {
        connectors::sending::check_refs(db, contract, edef, actor, &rec)?;
    }
    // totals and the records read through links first, so guards and invariants can use them
    work_out(&loader, ent, edef, id, &mut rec);
    let mut v = keelson_engine::check_transition_as(edef, old, &rec, Some(&access::user_binding(contract, actor)));
    // in a batch, a record's own invariants are checked here too, but a failure
    // is not final: the record is checked again at the end of the batch
    if !parts::deferring() {
        v.extend(keelson_engine::check_invariants(edef, &rec));
    } else {
        parts::note_own(keelson_engine::check_invariants(edef, &rec).is_empty());
    }
    lookups::detach(&mut rec);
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
pub fn check_refs(db: &Connection, edef: &Value, data: &Map<String, Value>) -> Result<(), ApiErr> {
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

pub fn pct(s: &str) -> String {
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

/// Field types whose values are stored as JSON text, so an exact-match filter
/// on them can run in the database against the field's index.
pub const TEXT_LIKE: [&str; 9] = ["text", "email", "phone", "url", "enum", "ref", "user", "date", "datetime"];

/// A filter value as it is stored: a datetime filter may be written with any
/// offset and still matches the UTC value kept for it.
pub fn filter_value(edef: &Value, field: &str, v: String) -> String {
    let ty = edef.get("fields").and_then(|f| f.get(field)).and_then(|f| f.get("type")).and_then(|t| t.as_str());
    match ty {
        Some("datetime") => keelson_expr::normalize_datetime(&v).unwrap_or(v),
        _ => v,
    }
}

/// Does this list request look at computed values (rollups included) before
/// paging? A search (`q`) can match them, and a sort or filter can name one.
pub fn needs_computed(edef: &Value, query: &str) -> bool {
    let Some(computed) = edef.get("computed").and_then(|c| c.as_object()).filter(|c| !c.is_empty()) else { return false };
    query.split('&').filter(|p| !p.is_empty()).any(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (pct(k), pct(v));
        match k.as_str() {
            "q" => !v.trim().is_empty(),
            "sort" => computed.contains_key(v.trim_start_matches('-')),
            "limit" | "offset" => false,
            field => computed.contains_key(listing::filter_key(field).0),
        }
    })
}

fn is_file_field(edef: &Value, name: &str) -> bool {
    edef.get("fields").and_then(|f| f.get(name)).and_then(|f| f.get("type")).and_then(|t| t.as_str()) == Some("file")
}

/// List options from the query string: `?field=value` (exact match,
/// repeatable), `?q=text` (search: any field value containing the text,
/// ignoring case), `?sort=field` or `?sort=-field` (descending), `?limit=N`
/// and `?offset=N`. Returns the page and, when more records follow, the offset
/// of the next page. A filter or sort on something that is not a field is an
/// error, so a typo cannot quietly return everything.
pub fn apply_query(edef: &Value, query: &str, items: Vec<Value>) -> Result<(Vec<Value>, Option<usize>), ApiErr> {
    query_page(edef, query, items).map(|(items, next, _)| (items, next))
}

/// `apply_query`, plus how many records matched before paging.
pub fn query_page(edef: &Value, query: &str, items: Vec<Value>) -> Result<(Vec<Value>, Option<usize>, usize), ApiErr> {
    query_page_at(edef, query, items, 0, None).map(|(items, next, total, _)| (items, next, total))
}

/// The page, the next offset, the total and (keyset only) how many records
/// were left out for an empty sort field.
pub(crate) fn query_page_at(edef: &Value, query: &str, items: Vec<Value>, offset_min: i32, seek: Option<&listing::Seek>) -> Result<(Vec<Value>, Option<usize>, usize, usize), ApiErr> {
    let mut items = items;
    let mut limit: Option<usize> = None;
    let mut offset: usize = 0;
    let mut sort: Option<(String, bool)> = None;
    let number = |k: &str, v: &str| -> Result<usize, ApiErr> { v.parse().map_err(|_| (400, "bad_request", format!("{} must be a number", k), Some(k.to_string()))) };
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (pct(k), pct(v));
        if k == "q" {
            // the caller's own copy of each record: hidden fields are already gone
            let needle = v.trim().to_lowercase();
            if !needle.is_empty() {
                items.retain(|r| {
                    r.as_object().map(|o| o.iter().any(|(f, val)| f != "version" && match val {
                        Value::String(s) => s.to_lowercase().contains(&needle),
                        Value::Number(n) => n.to_string().contains(&needle),
                        _ => false,
                    })).unwrap_or(false)
                });
            }
            continue;
        }
        if k == "limit" {
            limit = Some(number("limit", &v)?);
            continue;
        }
        if k == "offset" {
            offset = number("offset", &v)?;
            continue;
        }
        if k == "sort" {
            let (field, desc) = match v.strip_prefix('-') { Some(f) => (f.to_string(), true), None => (v.clone(), false) };
            if !declared(edef, &field) {
                return Err((400, "unknown_sort", format!("cannot sort on `{}`: it is not a field", field), Some("sort".to_string())));
            }
            if is_file_field(edef, &field) {
                return Err((400, "unknown_sort", format!("cannot sort on `{}`: it is a file field", field), Some("sort".to_string())));
            }
            sort = Some((field, desc));
            continue;
        }
        let v = listing::prepare_filter(edef, &k, v, offset_min)?;
        items.retain(|r| listing::matches_filter(edef, &k, &v, r));
    }
    // Numbers by value, everything else as text.
    let value_cmp = |x: &Value, y: &Value| match (x.as_f64(), y.as_f64()) {
        (Some(p), Some(q)) => p.partial_cmp(&q).unwrap_or(std::cmp::Ordering::Equal),
        _ => x.as_str().map(String::from).unwrap_or_else(|| x.to_string()).cmp(&y.as_str().map(String::from).unwrap_or_else(|| y.to_string())),
    };
    let id_of = |r: &Value| r.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    // keyset (listing::Seek): only records with a value; ties by id, in the sort's direction
    let before = items.len();
    if let (Some(_), Some((field, _))) = (seek, &sort) {
        items.retain(|r| r.get(field).is_some_and(|v| !v.is_null() && v.as_str() != Some("")));
    }
    let missing = before - items.len();
    if let Some((field, desc)) = &sort {
        // Records with no value go last either way.
        items.sort_by(|a, b| {
            let (x, y) = (a.get(field).filter(|v| !v.is_null()), b.get(field).filter(|v| !v.is_null()));
            let ord = match (x, y) {
                (None, None) => return std::cmp::Ordering::Equal,
                (None, Some(_)) => return std::cmp::Ordering::Greater,
                (Some(_), None) => return std::cmp::Ordering::Less,
                (Some(x), Some(y)) => value_cmp(x, y),
            };
            let ord = if seek.is_some() { ord.then_with(|| id_of(a).cmp(&id_of(b))) } else { ord };
            if *desc { ord.reverse() } else { ord }
        });
    }
    let total = items.len();
    if let (Some(listing::Seek { after: Some((v, after)), .. }), Some((field, desc))) = (seek, &sort) {
        items.retain(|r| {
            let ord = value_cmp(&r[field.as_str()], v).then_with(|| id_of(r).as_str().cmp(after.as_str()));
            if *desc { ord.is_lt() } else { ord.is_gt() }
        });
    }
    if seek.is_some() {
        let more = limit.is_some_and(|n| items.len() > n);
        items.truncate(limit.unwrap_or(usize::MAX));
        let next = more.then_some(items.len());
        return Ok((items, next, total, missing));
    }
    let items: Vec<Value> = items.into_iter().skip(offset).take(limit.unwrap_or(usize::MAX)).collect();
    let next = offset + items.len();
    Ok((items, if limit.is_some() && next < total { Some(next) } else { None }, total, missing))
}

/// Takes `labels=1` (or `true`) out of a query string. Like `q`, `sort`,
/// `limit` and `offset` it is a word of the API, never a filter on a field
/// (an entity with a field called `labels` cannot be filtered on it).
pub fn labels_flag(_edef: &Value, query: &str) -> (String, bool) {
    let mut on = false;
    let rest: Vec<&str> = query
        .split('&')
        .filter(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, "1"));
            if pct(k) == "labels" {
                on = matches!(pct(v).as_str(), "1" | "true" | "yes" | "");
                false
            } else {
                true
            }
        })
        .collect();
    (rest.join("&"), on)
}

pub fn denied(what: &str) -> ApiErr {
    (403, "not_allowed", format!("your role does not allow you to {}", what), None)
}

/// `type: user` fields must name a real account; `default: current_user` fills in whoever is acting.
pub fn check_users(db: &Connection, edef: &Value, data: &Map<String, Value>) -> Result<(), ApiErr> {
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

fn items_len(v: &Value) -> i64 {
    v["items"].as_array().map(|a| a.len() as i64).unwrap_or(0)
}

/// The one write pipeline behind record create (`target` is `None`) and
/// update (`target` is the record's id and its current state). The caller has
/// already parsed the body and checked `writes_blocked`, and for an update also
/// permission, the lock and the version. From here the order is fixed:
/// validate, files, rules, then the permission check on the result (after the
/// rules, so they cannot be used to slip past it), then the checks that read
/// the database and the writes, all in one transaction so that a failure
/// leaves nothing behind. It returns the stored record, before `shown`.
fn write_record(db: &Connection, contract: &Value, ent: &str, edef: &Value, actor: &Actor, input: Map<String, Value>, target: Option<(&str, &Value)>) -> Result<Value, ApiErr> {
    let mut validated;
    let plan;
    let mut data;
    let mut old_rec: Option<Value> = None;
    let id = match target {
        None => {
            // an empty `code:` field gets the first free code made from its name
            let mut input = input.clone();
            codes::fill(db, ent, edef, &mut input)?;
            validated = input_with_defaults(edef, &input, None)?;
            if fill_from::applies(edef, &validated) {
                validate_values(edef, &mut validated, false)?;
                fill_from::apply(db, contract, ent, edef, actor, &mut validated)?;
                for (k, fdef) in edef.get("fields").and_then(Value::as_object).into_iter().flatten() {
                    let empty = |s: &str| s.is_empty() || (fdef.get("fill_from").is_some() && s.trim().is_empty());
                    if validated.get(k).is_none_or(|v| v.is_null() || v.as_str().is_some_and(empty)) {
                        require_value(k, fdef)?;
                    }
                }
            } else {
                validate_values(edef, &mut validated, true)?;
            }
            plan = files::check(db, contract, ent, None, edef, actor, &mut validated, None)?;
            data = rules(db, contract, ent, None, edef, None, validated, actor)?;
            if !access::can(db, contract, edef, actor, "create", &Value::Object(data.clone())) {
                return Err(denied(&format!("create this {}", ent)));
            }
            new_id()
        }
        Some((rid, cur)) => {
            let empty = Map::new();
            let fields = edef.get("fields").and_then(|f| f.as_object()).unwrap_or(&empty);
            let mut base = Map::new();
            if let Value::Object(m) = cur {
                for (k, v) in m {
                    if fields.contains_key(k) {
                        base.insert(k.clone(), v.clone());
                    }
                }
            }
            let old = Value::Object(base.clone());
            validated = validate(edef, &input, Some(base))?;
            plan = files::check(db, contract, ent, Some(rid), edef, actor, &mut validated, Some(&old))?;
            // in one of `lock_states`, a move and nothing else (before a number is taken)
            check_lock_moves_as(ent, edef, &old, &validated, Some(actor))?;
            data = rules(db, contract, ent, Some(rid), edef, Some(&old), validated, actor)?;
            old_rec = Some(old.clone());
            // the result must still be something this person is allowed to hold. A save that is only a
            // lifecycle move (the stage and what the move fills in changed, nothing else) needs the
            // result to stay readable, not editable: "edit while a draft" must not stop the move that
            // ends the draft (submit), and a move cannot carry the record out of reach otherwise.
            let result = Value::Object(data.clone());
            let only_move = keelson_engine::find_move(edef, Some(&old), &result).is_some_and(|mv| {
                let stage = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).unwrap_or("");
                let set: Vec<&str> = mv.get("set").and_then(|s| s.as_object()).map(|s| s.keys().map(String::as_str).collect()).unwrap_or_default();
                let inputs: Vec<&str> = mv.get("inputs").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
                {
                    // an empty value is the same however it is written (no value, `[]`, `""`)
                    let empty = |v: Option<&Value>| match v { None | Some(Value::Null) => true, Some(Value::Array(a)) => a.is_empty(), Some(Value::String(t)) => t.is_empty(), _ => false };
                    fields.keys().all(|k| k == stage || set.contains(&k.as_str()) || inputs.contains(&k.as_str())
                        || old.get(k) == data.get(k) || (empty(old.get(k)) && empty(data.get(k))))
                }
            });
            if !access::can(db, contract, edef, actor, if only_move { "read" } else { "update" }, &result) {
                return Err(denied(&format!("make this change to the {}", ent)));
            }
            rid.to_string()
        }
    };
    // a part: its parents' locks, and their rules as they will be after this write
    parts::before_write(db, contract, actor, ent, edef, &id, old_rec.as_ref(), Some(&Value::Object(data.clone())))?;
    // the move this write makes decides whether a number is due and which documents are kept
    let mv = keelson_engine::find_move(edef, old_rec.as_ref(), &Value::Object(data.clone())).cloned();
    if !db.transactional() && connectors::sending::is_on(edef, mv.as_ref()) {
        return Err((409, "send_unavailable", "Sending email needs the native Keelson server".into(), None));
    }
    let creating = target.is_none();
    // records the move makes (`creates:`): kept with the move or not at all, so only where a save can be undone
    if move_creates::makes(mv.as_ref()) && (creating || !db.transactional()) {
        return Err((409, "creates_unavailable", if creating { "a move that makes records can only be made from an existing record".into() } else { "a move that makes records needs the native Keelson server (on the Cloudflare Worker, use a batch)".into() }, None));
    }
    let numbered = numbering::due(edef, creating, mv.as_ref(), &data);
    // documents kept on this move: in a batch, made at its end from the records
    // as it leaves them; otherwise checked here before anything is written or a
    // number taken (who may issue them, the bytes they embed, and where a failed
    // write cannot be undone, a dry render with the number it will most likely get)
    let freezing = documents::freezes(edef, mv.as_ref());
    let conditional_freeze = freezing && documents::conditional_freeze(edef, mv.as_ref());
    let transactional = db.transactional();
    let template_writes = documents::has_record_templates(contract);
    if freezing && parts::deferring() {
        parts::defer_freeze(ent, &id, mv.as_ref());
    } else if freezing && !template_writes && !conditional_freeze {
        let dry_run = numbered && !db.transactional();
        let mut shown = data.clone();
        if dry_run {
            numbering::preview(db, contract, ent, edef, creating, mv.as_ref(), &mut shown)?;
        }
        documents::prepare(db, contract, ent, edef, &id, mv.as_ref(), &shown, actor, dry_run, None)?;
    }
    // files a kept document wrote, deleted again if the write does not commit
    let mut kept: Vec<String> = vec![];
    let done = db.transaction(|| {
        documents::lock_template_writes(db, contract)?;
        let _access = documents::scope_template_write_access(&lookups::Loader::new(db, contract), actor)?;
        if template_writes {
            if let Some((_, cur)) = target {
                if get_one(db, ent, &id)?["version"] != cur["version"] {
                    return Err((409, "conflict", "this record was changed by someone else; reload and try again".into(), None));
                }
            }
        }
        let at = now();
        let pending = |data: &Map<String, Value>| {
            let mut rec = Value::Object(data.clone());
            rec["id"] = json!(id);
            rec["version"] = json!(target.and_then(|(_, cur)| cur["version"].as_i64()).unwrap_or(0) + 1);
            rec["created_at"] = target.map(|(_, cur)| cur["created_at"].clone()).unwrap_or_else(|| json!(at));
            rec["updated_at"] = json!(at);
            rec
        };
        // the checks that can refuse come before the number is taken: where a
        // failed write cannot be undone (Cloudflare Worker), a refusal uses none
        check_users(db, edef, &data)?;
        check_refs(db, edef, &data)?;
        check_unique(db, ent, edef, &data, target.map(|t| t.0))?;
        let before = if transactional && template_writes {
            Some(documents::templates_before_write(&lookups::Loader::new(db, contract), Some(actor))?)
        } else {
            None
        };
        if !transactional {
            let mut shown = data.clone();
            if numbered {
                numbering::preview(db, contract, ent, edef, creating, mv.as_ref(), &mut shown)?;
                check_unique(db, ent, edef, &shown, target.map(|t| t.0))?;
            }
            // The pending loader projects the kept totals too. A refusal here
            // changes neither a total nor a sequence on the Worker.
            if template_writes {
                documents::check_pending_template_write(db, contract, ent, &id, Some(pending(&shown)), actor)?;
            }
            if (template_writes || conditional_freeze) && freezing && !parts::deferring() {
                let rec = pending(&shown);
                documents::prepare(db, contract, ent, edef, &id, mv.as_ref(), &shown, actor, true, Some(&rec))?;
            }
            stored_rollups::check_write(db, contract, ent, target.map(|(_, cur)| cur), Some(&Value::Object(shown)))?;
        }
        if numbered {
            numbering::assign(db, contract, ent, edef, creating, mv.as_ref(), &mut data)?;
            check_unique(db, ent, edef, &data, target.map(|t| t.0))?;
        }
        if !transactional && freezing && !parts::deferring() {
            let rec = (template_writes || conditional_freeze).then(|| pending(&data));
            kept = documents::freeze(db, contract, ent, edef, &id, mv.as_ref(), &data, actor, rec.as_ref())?;
        }
        // Use the final data, including any number used by a kept rollup's filter.
        stored_rollups::on_write(db, contract, ent, target.map(|(_, cur)| cur), Some(&Value::Object(data.clone())))?;
        match target {
            None => {
                db.execute(
                    &format!("INSERT INTO \"{}\" (id, data, version, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)", ent),
                    params![id, Value::Object(data.clone()).to_string(), at],
                )
                .map_err(dberr)?;
                audit(db, ent, &id, "create");
            }
            Some((_, cur)) => {
                // carry over values of fields the contract no longer declares
                let mut data = data.clone();
                if let Value::Object(m) = cur {
                    for (k, v) in m {
                        if !declared(edef, k) {
                            data.insert(k.clone(), v.clone());
                        }
                    }
                }
                let mut sql = format!("UPDATE \"{}\" SET data = ?1, version = version + 1, updated_at = ?2 WHERE id = ?3", ent);
                let mut args = params![Value::Object(data).to_string(), at, id];
                let check_version = template_writes || edef.get("send").is_some();
                if check_version {
                    sql.push_str(" AND version = ?4");
                    args.extend(params![cur["version"].as_i64()]);
                }
                if db.execute(&sql, args).map_err(dberr)? == 0 && check_version {
                    return Err((409, "conflict", "this record was changed by someone else; reload and try again".into(), None));
                }
                audit(db, ent, &id, "update");
            }
        }
        if let Some(before) = &before {
            let loader = lookups::Loader::new(db, contract);
            documents::check_template_write(&loader, before, Some(actor), |entity, record| entity == ent && record == id)?;
        }
        if transactional && freezing && !parts::deferring() {
            if template_writes || conditional_freeze {
                documents::prepare(db, contract, ent, edef, &id, mv.as_ref(), &data, actor, false, None)?;
            }
            kept = documents::freeze(db, contract, ent, edef, &id, mv.as_ref(), &data, actor, None)?;
        }
        // the records this move makes, once the move is stored: their checks see the record
        // in its new state (a pick no longer reserving stock), and its new lock does not bar them
        if let Some(m) = mv.as_ref().filter(|m| move_creates::makes(Some(m))) {
            move_creates::run(db, contract, ent, edef, &id, &data, m, actor)?;
        }
        files::apply(db, ent, &id, &plan);
        // last: the automations this write fires, committed with it or not at all
        let version = target.and_then(|(_, cur)| cur.get("version").and_then(|v| v.as_i64())).map(|v| v + 1).unwrap_or(1);
        connectors::sending::enqueue(db, ent, edef, &id, version, mv.as_ref(), actor)?;
        automations::on_write(db, contract, ent, &id, old_rec.as_ref(), &data, mv.as_ref(), version)
    });
    if !matches!(done, Ok(Ok(()))) {
        documents::forget(&kept);
    }
    done.map_err(dberr)??;
    get_one(db, ent, &id)
}

/// Decodes the `%XX` escapes of one URL path segment, so an id such as `cat_adobe_cc:MYR`
/// sent as `cat_adobe_cc%3AMYR` finds its record. `+` stays `+` (that is a query-string rule),
/// and a malformed escape or a result that isn't UTF-8 is kept exactly as sent.
pub fn path_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Encodes one value for use as a URL path segment: everything but `A-Z a-z 0-9 - . _ ~` becomes `%XX`.
pub fn path_encode(s: &str) -> String {
    s.bytes()
        .map(|c| if c.is_ascii_alphanumeric() || b"-._~".contains(&c) { (c as char).to_string() } else { format!("%{:02X}", c) })
        .collect()
}

pub fn handle(db: &Connection, contract: &Value, actor: &Actor, method: &str, path: &str, body: &str) -> Result<(u16, Value), ApiErr> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let segs: Vec<String> = path.trim_matches('/').split('/').map(path_decode).collect();
    let parts: Vec<&str> = segs.iter().map(|s| s.as_str()).collect();
    if parts.len() < 3 || parts[0] != "api" || parts[1] != "v1" {
        return Err((404, "not_found", "no such route".to_string(), None));
    }
    match (method, parts[2], parts.len()) {
        ("POST", "summarize", 3) => { need(actor, Scope::Use)?; return Ok((200, views::summarize(db, contract, actor, &Value::Object(parse_body(body)?))?)) },
        ("GET", "views", 3) => { need(actor, Scope::Use)?; return Ok((200, json!({"items": views::list(contract, actor)}))) },
        ("GET", "views", 4) => { need(actor, Scope::Use)?; return Ok((200, views::run(db, contract, actor, parts[3], &views::query_args(query)?)?)) },
        ("GET", "audit", 3) => {
            // The whole log names every record id, actor and account change across all entities,
            // regardless of record read rules, so only an admin reads it.
            need(actor, Scope::Owner)?;
            // newest first; `?limit=` (default 100, at most 1000), `?offset=`, `?q=` (search)
            let mut limit: i64 = 100;
            let mut offset: i64 = 0;
            let mut q = String::new();
            for pair in query.split('&').filter(|p| !p.is_empty()) {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let num = |name: &str| pct(v).parse::<i64>().ok().filter(|n| *n >= 0).ok_or((400, "bad_request", format!("{} must be a number", name), Some(name.to_string())));
                match pct(k).as_str() {
                    "limit" => limit = num("limit")?.clamp(1, 1000),
                    "offset" => offset = num("offset")?,
                    "q" => q = pct(v).trim().to_lowercase(),
                    other => return Err((400, "unknown_filter", format!("the audit log takes limit, offset and q, not `{}`", other), Some(other.to_string()))),
                }
            }
            let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            let filter = "(?1 = '%%' OR LOWER(COALESCE(entity,'')) LIKE ?1 ESCAPE '\\' OR LOWER(COALESCE(record_id,'')) LIKE ?1 ESCAPE '\\' OR LOWER(COALESCE(action,'')) LIKE ?1 ESCAPE '\\' OR LOWER(COALESCE(actor,'')) LIKE ?1 ESCAPE '\\')";
            let total: i64 = db.query_row(&format!("SELECT COUNT(*) FROM _audit WHERE {}", filter), params![like], |r| r.get(0)).map_err(dberr)?;
            let mut st = db.prepare(&format!("SELECT entity, record_id, action, at, actor, surface, ip FROM _audit WHERE {} ORDER BY {} DESC LIMIT ?2 OFFSET ?3", filter, db.insertion_order())).map_err(dberr)?;
            let items: Vec<Value> = st
                .query_map(params![like, limit, offset], |r| {
                    Ok(json!({"entity": r.get::<_, String>(0)?, "id": r.get::<_, String>(1)?, "action": r.get::<_, String>(2)?, "at": r.get::<_, String>(3)?,
                        "actor": r.get::<_, Option<String>>(4)?, "surface": r.get::<_, Option<String>>(5)?, "ip": r.get::<_, Option<String>>(6)?}))
                })
                .map_err(dberr)?
                .filter_map(|x| x.ok())
                .collect();
            let mut out = json!({ "items": items, "total": total });
            if offset + (items_len(&out)) < total {
                out["next_offset"] = json!(offset + items_len(&out));
            }
            return Ok((200, out));
        }
        ("GET", "explain", 5) => {
            let edef = contract
                .get("entities")
                .and_then(|e| e.get(parts[3]))
                .ok_or((404, "unknown_entity", format!("unknown entity `{}`", parts[3]), None))?;
            let rec = get_one(db, parts[3], parts[4])?;
            if !access::can(db, contract, edef, actor, "read", &rec) {
                return Err((404, "not_found", format!("{} `{}` not found", parts[3], parts[4]), None));
            }
            let mut rec = rec;
            work_out(&lookups::Loader::new(db, contract), parts[3], edef, Some(parts[4]), &mut rec);
            let mut out = keelson_engine::explain(edef, &rec);
            // say where each total comes from
            if let Some(c) = edef.get("computed").and_then(|c| c.as_object()) {
                let rollups: Map<String, Value> = c.iter().filter(|(_, d)| d.get("rollup").is_some()).map(|(k, d)| (k.clone(), json!({"rollup": d["rollup"], "result": rec.get(k)}))).collect();
                if !rollups.is_empty() {
                    out["rollups"] = Value::Object(rollups);
                }
            }
            // never explain with a value this person may not see, their own or one read through a link
            let hide = access::hidden_paths(contract, edef, actor);
            if !hide.is_empty() {
                // an entry without an expression to check is left out, too
                let reveals = |entry: &Value| entry.get("expr").and_then(|e| e.as_str()).map(|e| access::expr_reveals(e, &hide)).unwrap_or(true);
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
    // an automation creating a record leaves a field filled with the person creating it empty, even one its role may not write
    let left_empty = |k: &str, v: &Value| {
        method == "POST" && actor.name.starts_with("automation:") && (v.is_null() || v.as_str() == Some("")) && edef.pointer(&format!("/fields/{}/default", k)).and_then(|d| d.as_str()) == Some("current_user")
    };
    let writes_blocked = |input: &Map<String, Value>| -> Result<(), ApiErr> {
        match input.iter().find(|(k, v)| no_write.contains(*k) && !left_empty(k, v)).map(|(k, _)| k) {
            Some(k) => Err((403, "field_not_allowed", format!("your role does not allow you to set `{}`", k), Some(k.clone()))),
            None => Ok(()),
        }
    };
    if parts.len() == 4 {
        match method {
            "GET" => {
                listing::list(db, contract, actor, ent, edef, query).map(|out| (200, out))
            }
            "POST" => {
                let mut input = parse_body(body)?;
                // records of a connector entity are made by its connector alone
                connectors::check_create(ent, edef, actor)?;
                writes_blocked(&input)?;
                let own_connector = connectors::is_own(actor, edef);
                for (k, d) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
                    if d.get("default").and_then(|x| x.as_str()) == Some("current_user") && !input.contains_key(k) {
                        // the app itself, filling a connector entity: no person to name, so left empty
                        if own_connector {
                            continue;
                        }
                        if actor.key {
                            return Err((422, "invalid_user", format!("{} is filled with the person creating the record, so someone signed in must create it, not an API key", label(k, d)), Some(k.clone())));
                        }
                        input.insert(k.clone(), json!(actor.name));
                    }
                }
                Ok((201, shown(write_record(db, contract, ent, edef, actor, input, None)?)))
            }
            _ => Err((400, "bad_request", "method not allowed".to_string(), None)),
        }
    } else {
        let id = parts[4];
        let cur = get_one(db, ent, id)?;
        // a record you may not read does not exist, as far as you can tell
        if !access::can(db, contract, edef, actor, "read", &cur) {
            return Err((404, "not_found", format!("{} `{}` not found", ent, id), None));
        }
        match method {
            "GET" => {
                let stall = edef["lifecycle"]["field"].as_str().filter(|field| !hide.contains(*field))
                    .and_then(|_| connectors::sending::stalled_record(db, ent, edef, id, &cur));
                let mut record = listing::get_one_shown(db, contract, actor, ent, edef, cur, query)?;
                if let Some((since, queued_at)) = stall {
                    record["$sending"] = json!({"stalled_since": since, "queued_at": queued_at});
                }
                Ok((200, record))
            }
            "PATCH" | "PUT" => {
                if !access::can(db, contract, edef, actor, "update", &cur) {
                    return Err(denied(&format!("change this {}", ent)));
                }
                // final: nothing changes; in a `lock_states` state only a move (`write_record`)
                if lock_of(edef, &cur) == Some(Lock::Final) {
                    check_locked(ent, edef, &cur)?;
                }
                parts::check_locks(db, contract, actor, ent, &parts::parents(db, contract, edef, &cur))?;
                let mut input = parse_body(body)?;
                // fields the move fills in itself: the client's value is replaced, not refused
                let engine_set = approvals::set_fields(edef, &cur, &input);
                input.retain(|k, _| !engine_set.contains(k));
                writes_blocked(&input)?;
                if let Some(v) = input.get("version").and_then(|v| v.as_i64()) {
                    if Some(v) != cur.get("version").and_then(|x| x.as_i64()) {
                        return Err((409, "conflict", "this record was changed by someone else; reload and try again".to_string(), None));
                    }
                }
                Ok((200, shown(write_record(db, contract, ent, edef, actor, input, Some((id, &cur)))?)))
            }
            "DELETE" => {
                if !access::can(db, contract, edef, actor, "delete", &cur) {
                    return Err(denied(&format!("delete this {}", ent)));
                }
                // removed at the source is kept and flagged, never deleted
                connectors::check_delete(ent, edef)?;
                check_locked(ent, edef, &cur)?;
                parts::before_write(db, contract, actor, ent, edef, id, Some(&cur), None)?;
                db.transaction(|| {
                    let template_writes = documents::has_record_templates(contract);
                    if template_writes {
                        documents::lock_template_writes(db, contract)?;
                        if get_one(db, ent, id)?["version"] != cur["version"] {
                            return Err((409, "conflict", "this record was changed by someone else; reload and try again".into(), None));
                        }
                    }
                    // Refuse to delete a record other records still point at.
                    if let Some(ents) = contract.get("entities").and_then(|e| e.as_object()) {
                        for (other, odef) in ents {
                            let Some(fields) = odef.get("fields").and_then(|f| f.as_object()) else { continue };
                            for (fname, fdef) in fields {
                                if fdef.get("type").and_then(|t| t.as_str()) != Some("ref") || fdef.get("entity").and_then(|e| e.as_str()) != Some(ent) {
                                    continue;
                                }
                                let n: i64 = db
                                    .query_row(&format!("SELECT COUNT(*) FROM \"{}\" WHERE {} = ?1", other, db.data_field(fname)), params![id], |r| r.get(0))
                                    .unwrap_or(0);
                                if n > 0 {
                                    return Err((409, "in_use", format!("cannot delete this {}: {} {} record(s) still refer to it through `{}`", ent, n, other, fname), None));
                                }
                            }
                        }
                    }
                    let _access = documents::scope_template_write_access(&lookups::Loader::new(db, contract), actor)?;
                    let before = if template_writes && db.transactional() {
                        Some(documents::templates_before_write(&lookups::Loader::new(db, contract), Some(actor))?)
                    } else {
                        None
                    };
                    if template_writes && !db.transactional() {
                        documents::check_pending_template_write(db, contract, ent, id, None, actor)?;
                    }
                    stored_rollups::on_write(db, contract, ent, Some(&cur), None)?;
                    db.execute(&format!("DELETE FROM \"{}\" WHERE id = ?1", ent), params![id]).map_err(dberr)?;
                    if let Some(before) = &before {
                        let loader = lookups::Loader::new(db, contract);
                        documents::check_template_write(&loader, before, Some(actor), |_, _| false)?;
                    }
                    audit(db, ent, id, "delete");
                    automations::clock::on_delete(db, ent, id);
                    files::detach_record(db, ent, id);
                    push::on_delete(db, ent, id)?;
                    Ok(())
                })
                .map_err(dberr)??;
                Ok((200, json!({"deleted": true, "id": id})))
            }
            _ => Err((400, "bad_request", "method not allowed".to_string(), None)),
        }
    }
}

/// `roles` from a request body, checked against the roles the contract defines.
pub fn roles_from(contract: &Value, body: &Map<String, Value>) -> Result<Vec<String>, ApiErr> {
    let roles: Vec<String> = body.get("roles").and_then(|r| r.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    for r in &roles {
        if contract.get("roles").and_then(|d| d.get(r)).is_none() {
            return Err((422, "unknown_role", format!("`{}` is not a role in the contract", r), Some("roles".to_string())));
        }
    }
    Ok(roles)
}

pub fn need(actor: &Actor, scope: Scope) -> Result<(), ApiErr> {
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
    let segs: Vec<String> = path.trim_matches('/').split('/').map(path_decode).collect();
    let parts: Vec<&str> = segs.iter().map(|s| s.as_str()).collect();
    let p: Vec<&str> = if parts.len() >= 2 && parts[0] == "api" && parts[1] == "v1" { parts[2..].to_vec() } else { vec![] };
    let setup = app.contract.is_null();
    set_clock(&app.contract);
    documents::set_store(app.files.clone());
    match (method, p.as_slice()) {
        ("GET", ["whoami"]) => Ok((200, json!({
            "actor": actor.name, "scope": actor.scope.as_str(), "is_user": !actor.key && users::exists(&app.db, &actor.name),
            "roles": access::effective(&app.contract, &actor.roles), "sees_all_data": actor.all_data,
            "setup": setup, "contract_version": changes::current_version(&app.db), "version": env!("CARGO_PKG_VERSION"),
            // the screen's build now served (pwa.rs): an open screen with another one offers a refresh
            "build": pwa::build_tag(&http::ui_page()),
        }))),
        ("GET", ["templates"]) => Ok((200, template_list())),
        // ---- remote access: the status, read only on this surface (MCP, batch). Changes are
        // answered by http.rs, only for an admin's UI session on this machine (remote_access.rs).
        ("GET", ["remote-access"]) => Ok((200, remote_access::status(actor, false).map_err(|(c, code, m)| (c, code, m, None))?)),
        (_, ["remote-access", ..]) => Err((403, "local_only", remote_access::LOCAL_ONLY.to_string(), None)),
        // ---- connectors: the native host's settings, status and sync (connectors/service.rs)
        ("GET", ["connectors", ent, "sends"]) => Ok((200, connectors::sending::list(app, actor, ent, full.split_once('?').map(|x| x.1).unwrap_or(""))?)),
        ("GET", ["connectors"]) => Ok((200, connectors::service::status(actor, app).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("GET", ["connectors", "jobs"]) => Ok((200, connectors::service::jobs(actor, app).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("POST", ["connectors", "jobs", "restart"]) => Ok((200, connectors::service::call(actor, &app.contract, "restart_jobs", None, &Value::Null).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("PUT", ["connectors", ent, "settings"]) => Ok((200, connectors::service::call(actor, &app.contract, "settings", Some(ent), &Value::Object(parse_body(body)?)).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("POST", ["connectors", ent, action @ ("connect" | "disconnect")]) => Ok((200, connectors::service::call(actor, &app.contract, action, Some(ent), &Value::Object(parse_body(if body.trim().is_empty() { "{}" } else { body })?)).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("GET", ["connectors", ent, "connect"]) => Ok((200, connectors::service::call(actor, &app.contract, "connect_state", Some(ent), &Value::Null).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("GET", ["connectors", ent, "mailboxes"]) => {
            // `?verify=<address>`: check one typed address on the spot
            let verify = full.split_once('?').map(|x| x.1).unwrap_or("").split('&').find_map(|kv| kv.strip_prefix("verify=")).map(pct);
            Ok((200, connectors::service::call(actor, &app.contract, "mailboxes", Some(ent), &json!({"verify": verify})).map_err(|(c, code, m)| (c, code, m, None))?))
        }
        ("POST", ["connectors", ent, action @ ("check" | "sync" | "reread")]) => Ok((200, connectors::service::call(actor, &app.contract, action, Some(ent), &Value::Object(parse_body(if body.trim().is_empty() { "{}" } else { body })?)).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("GET", ["backups"]) => Ok((200, backups::call(actor, "status", &Value::Null).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("PUT", ["backups", "settings"]) => Ok((200, backups::call(actor, "settings", &Value::Object(parse_body(body)?)).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("POST", ["backups", action @ ("run" | "check")]) => Ok((200, backups::call(actor, action, &Value::Object(parse_body(body)?)).map_err(|(c, code, m)| (c, code, m, None))?)),
        ("POST", ["backups", "r2", action @ ("verify" | "buckets" | "create-bucket")]) => Ok((200, backups::call(actor, action, &Value::Object(parse_body(body)?)).map_err(|(c, code, m)| (c, code, m, None))?)),
        // Sign in with Cloudflare (OAuth): start returns the page to open; the browser comes back
        // to /connect/callback, whose page sends the one-time code to finish.
        ("POST", ["backups", "cloudflare", action @ ("start" | "finish" | "disconnect")]) => Ok((200, backups::call(actor, &format!("cloudflare-{action}"), &Value::Object(parse_body(if body.trim().is_empty() { "{}" } else { body })?)).map_err(|(c, code, m)| (c, code, m, None))?)),
        // ---- notifications: the person's own list, and their browsers for Web Push (push.rs)
        ("GET", ["notifications"]) => Ok((200, push::list(&app.db, actor, full.split_once('?').map(|x| x.1).unwrap_or(""))?)),
        ("POST", ["notifications", "read-all"]) => Ok((200, push::mark_read(&app.db, actor, None)?)),
        ("POST", ["notifications", id, "read"]) => Ok((200, push::mark_read(&app.db, actor, Some(id))?)),
        ("POST", ["notifications", "clear-read"]) => Ok((200, push::clear(&app.db, actor, None)?)),
        ("POST", ["notifications", id, "clear"]) => Ok((200, push::clear(&app.db, actor, Some(id))?)),
        ("GET", ["push", "key"]) => Ok((200, push::key_info(&app.db, actor))),
        ("POST", ["push", "test"]) => Ok((200, push::send_test(&app.db, actor)?)),
        ("POST", ["push", "subscriptions"]) =>Ok((201, push::subscribe(&app.db, actor, &parse_body(body)?)?)),
        ("DELETE", ["push", "subscriptions"]) => Ok((200, push::unsubscribe(&app.db, actor, &parse_body(body)?)?)),
        // ---- search across the app by record names and searchable fields (search.rs)
        // ---- every file and kept document the person may open, in one list (filelist.rs)
        ("POST", ["uploads"]) if !setup => Ok((201, uploadlink::create(app, actor, &Value::Object(parse_body(body)?))?)),
        ("GET", ["files"]) if !setup => Ok((200, filelist::run(&app.db, &app.contract, actor, full.split_once('?').map(|x| x.1).unwrap_or(""))?)),
        ("GET", ["search"]) if !setup => Ok((200, search::run(&app.db, &app.contract, actor, full.split_once('?').map(|x| x.1).unwrap_or(""))?)),
        // ---- the approval inbox: records waiting for a decision the caller may make (inbox.rs)
        ("GET", ["inbox"]) if !setup => Ok((200, inbox::run(&app.db, &app.contract, actor, full.split_once('?').map(|x| x.1).unwrap_or(""))?)),
        // ---- several record writes, all or nothing
        ("POST", ["batch"]) => parts::batch(&app.db, &app.contract, actor, body),
        // ---- admin: where each automatic number series stands
        ("GET", ["sequences"]) => {
            need(actor, Scope::Owner)?;
            Ok((200, numbering::list(&app.db)))
        }
        ("PUT", ["sequences", ent, field]) => {
            need(actor, Scope::Owner)?;
            Ok((200, numbering::set_next(&app.db, &app.contract, actor, ent, field, &parse_body(body)?)?))
        }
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
        // ---- automations: their runs, "Run again" and the pause switch (outside the contract)
        ("GET", ["automations"]) => {
            need(actor, Scope::Build)?;
            Ok((200, automations::list(&app.db, &app.contract)))
        }
        ("GET", ["automations", "runs"]) => {
            need(actor, Scope::Build)?;
            Ok((200, automations::runs(&app.db, actor, full.split_once('?').map(|x| x.1).unwrap_or(""))?))
        }
        ("POST", ["automations", "runs", id, "retry"]) => {
            need(actor, Scope::Owner)?;
            Ok((200, automations::retry(&app.db, &app.contract, actor, id)?))
        }
        ("PUT", ["automations", name, "paused"]) => {
            need(actor, Scope::Owner)?;
            Ok((200, automations::set_paused(&app.db, &app.contract, actor, name, &parse_body(body)?)?))
        }
        // ---- the dry run of an automation, and a draft case from one (they quote stored values: admins)
        ("POST", ["automations", name, "try"]) => {
            need(actor, Scope::Owner)?;
            let b = parse_body(body)?;
            let record = b.get("record").and_then(|r| r.as_str()).ok_or((422, "bad_request", "give `record`, the id of the record to try it on".to_string(), Some("record".to_string())))?;
            let proposed = match b.get("contract").and_then(|c| c.as_str()) {
                Some(yaml) => Some(changes::parse_and_check(yaml).map_err(|e| (422, "invalid_contract", e.join("; "), Some("contract".to_string())))?),
                None => None,
            };
            Ok((200, automations::run::try_run(app, name, record, proposed)?))
        }
        ("POST", ["automations", name, "try", "case"]) => {
            need(actor, Scope::Owner)?;
            let b = parse_body(body)?;
            let record = b.get("record").and_then(|r| r.as_str()).ok_or((422, "bad_request", "give `record`, the id of the record to try it on".to_string(), Some("record".to_string())))?;
            Ok((200, cases::draft(app, name, record)?))
        }
        // ---- contract tests kept with the contract (cases.rs)
        ("GET", ["tests"]) => {
            need(actor, Scope::Build)?;
            Ok((200, json!({"version": changes::current_version(&app.db), "items": changes::current_cases(&app.db)})))
        }
        ("POST", ["tests", "run"]) => {
            need(actor, Scope::Build)?;
            let b = if body.trim().is_empty() { Map::new() } else { parse_body(body)? };
            let contract = match b.get("contract").and_then(|c| c.as_str()) {
                Some(yaml) => changes::parse_and_check(yaml).map_err(|e| (422, "invalid_contract", e.join("; "), Some("contract".to_string())))?,
                None => app.contract.clone(),
            };
            let kept = changes::current_cases(&app.db);
            let chosen: Vec<Value> = match (b.get("case"), b.get("names").and_then(|n| n.as_array())) {
                (Some(c), _) => vec![c.clone()],
                (None, Some(names)) => kept.into_iter().filter(|k| names.contains(k.get("name").unwrap_or(&Value::Null))).collect(),
                _ => kept,
            };
            Ok((200, cases::results_for(cases::run_for_report(&contract, &chosen), actor.all_data)))
        }
        ("GET", ["tests", name]) => {
            need(actor, Scope::Build)?;
            changes::current_cases(&app.db).into_iter().find(|c| c.get("name").and_then(|n| n.as_str()) == Some(*name)).map(|c| (200, c)).ok_or((404, "not_found", format!("no test named `{}`", name), None))
        }
        ("POST", ["tests", name, "run"]) => {
            need(actor, Scope::Build)?;
            let case = changes::current_cases(&app.db).into_iter().find(|c| c.get("name").and_then(|n| n.as_str()) == Some(*name)).ok_or((404, "not_found", format!("no test named `{}`", name), None))?;
            Ok((200, cases::results_for(cases::run_for_report(&app.contract, &[case]), actor.all_data)))
        }
        ("PUT", ["tests", name]) => {
            need(actor, Scope::Owner)?;
            let b = parse_body(body)?;
            let mut case = b.get("case").cloned().ok_or((422, "bad_request", "give `case`".to_string(), Some("case".to_string())))?;
            case["name"] = json!(name);
            let errs = cases::check(&app.contract, &case);
            if !errs.is_empty() {
                return Err((422, "invalid_case", errs.join("; "), Some("case".to_string())));
            }
            let mut kept = changes::current_cases(&app.db);
            match kept.iter_mut().find(|c| c.get("name").and_then(|n| n.as_str()) == Some(*name)) {
                Some(c) => *c = case.clone(),
                None => kept.push(case.clone()),
            }
            changes::set_cases(&app.db, &kept)?;
            audit(&app.db, "_test", name, "save");
            Ok((200, case))
        }
        ("DELETE", ["tests", name]) => {
            need(actor, Scope::Owner)?;
            let mut kept = changes::current_cases(&app.db);
            let before = kept.len();
            kept.retain(|c| c.get("name").and_then(|n| n.as_str()) != Some(*name));
            if kept.len() == before {
                return Err((404, "not_found", format!("no test named `{}`", name), None));
            }
            changes::set_cases(&app.db, &kept)?;
            audit(&app.db, "_test", name, "delete");
            Ok((200, json!({"deleted": name})))
        }
        ("POST", ["automations", name, "existing"]) => {
            need(actor, Scope::Owner)?;
            let b = if body.trim().is_empty() { Map::new() } else { parse_body(body)? };
            Ok((200, automations::run_existing(&app.db, &app.contract, actor, name, &b)?))
        }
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
            match users::verify(&app.db, &mut app.throttle, &actor.name, cur, throttle_ip().as_deref()) {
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
            let key = auth::create_for(&app.db, name, scope, &roles, actor.owner.as_deref().filter(|_| !actor.key)).map_err(|e| (422, "invalid_key", e, Some("name".to_string())))?;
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
        ("GET", ["records", ent, id, "email"]) => Ok((200, connectors::sending::preview::get(app, actor, ent, id)?)),
        // ---- merging two records into one: preview, then confirm (merge.rs)
        ("POST", ["records", ent, id, "merge"]) if !setup => { need(actor, Scope::Use)?; merge::run(&app.db, &app.contract, actor, ent, id, body) }
        // ---- related records on a record's page (related.rs)
        ("GET", ["records", ent, id, "related"]) if !setup => { need(actor, Scope::Use)?; Ok((200, related::run_all(&app.db, &app.contract, actor, ent, id, full.split_once('?').map(|x| x.1).unwrap_or(""))?)) }
        ("GET", ["records", ent, id, "create_from"]) if !setup => { need(actor, Scope::Use)?; Ok((200, create_from::run_all(&app.db, &app.contract, actor, ent, id)?)) }
        ("GET", ["records", ent, id, "create_from", name]) if !setup => { need(actor, Scope::Use)?; Ok((200, create_from::run_one(&app.db, &app.contract, actor, ent, id, name)?)) }
        ("GET", ["records", ent, id, "related", section]) if !setup => { need(actor, Scope::Use)?; Ok((200, related::run_one(&app.db, &app.contract, actor, ent, id, section, full.split_once('?').map(|x| x.1).unwrap_or(""))?)) }
        // ---- the asset library and documents
        ("GET", ["assets"]) => Ok((200, assets::list(&app.db, &app.contract, actor)?)),
        ("POST", ["assets", name, "restore"]) => Ok((200, assets::restore(app, actor, name, &parse_body(body)?)?)),
        ("GET", ["documents", rest @ ..]) => Ok((200, documents::route(app, actor, rest, full.split_once('?').map(|x| x.1).unwrap_or(""))?)),
        ("GET", ["meta"]) => {
            let mut m = access::contract_for(&app.contract, actor);
            // templates and layouts stay out of /meta: a screen needs a document's name and title, not how it is drawn
            for (name, e) in m.get_mut("entities").and_then(|e| e.as_object_mut()).into_iter().flatten() {
                if connectors::sending::connector_of(&app.contract["entities"][name]).is_some() {
                    e["sends"] = json!(true);
                }
                for (_, d) in e.get_mut("documents").and_then(|d| d.as_object_mut()).into_iter().flatten() {
                    if let Some(o) = d.as_object_mut() {
                        let pdf = o.contains_key("layout");
                        for k in ["template", "layout", "page", "style"] {
                            o.remove(k);
                        }
                        if let Some(from) = o.get_mut("layout_from").and_then(Value::as_object_mut) {
                            from.retain(|key, _| key == "entity" || key == "source");
                        }
                        o.insert("pdf".into(), json!(pdf));
                    }
                }
            }
            // how each entity's records are named (labels.rs), when this person may read what it is made from
            for (name, e) in m.get_mut("entities").and_then(|e| e.as_object_mut()).into_iter().flatten() {
                let label = app.contract.get("entities").and_then(|x| x.get(name)).and_then(|d| labels::template_for(&app.contract, d, actor));
                e["label"] = json!(label);
            }
            // names people see, the menu and list columns (display.rs)
            display::annotate(&app.contract, &mut m);
            // each related section's title, kind and rows shown (related.rs)
            related::annotate(&mut m);
            // each create_from button's title (create_from.rs)
            create_from::annotate(&mut m);
            approvals::annotate(&app.contract, actor, &mut m);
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
            let yaml = changes::current_yaml(&app.db).or_else(|| std::fs::read_to_string(&app.contract_path).ok()).unwrap_or_default();
            let version = changes::current_version(&app.db);
            // `?outline=1`: the parts and their lines; `?part=<entity or section>`: one part's text;
            // `?cases=0`: the whole contract without its tests (they can be larger than it)
            let q = full.split_once('?').map(|x| x.1).unwrap_or("");
            let arg = |k: &str| q.split('&').find_map(|kv| kv.strip_prefix(&format!("{}=", k))).map(pct);
            if arg("outline").is_some_and(|v| v == "1" || v == "true") {
                return Ok((200, json!({"version": version, "lines": yaml.lines().count(), "outline": changes::outline(&yaml)})));
            }
            if let Some(name) = arg("part").filter(|p| !p.is_empty()) {
                let (text, lines) = changes::part(&yaml, &name).ok_or((404, "not_found", format!("the contract has no entity or section `{}`: ?outline=1 lists them", name), Some("part".to_string())))?;
                return Ok((200, json!({"version": version, "part": name, "lines": lines, "text": text})));
            }
            if arg("cases").is_some_and(|v| v == "0" || v == "false") {
                return Ok((200, json!({"version": version, "contract": yaml})));
            }
            Ok((200, json!({"version": version, "contract": yaml, "cases": changes::current_cases(&app.db)})))
        }
        ("GET", ["changes"]) => {
            need(actor, Scope::Build)?;
            let mut limit = 25;
            let mut offset = 0;
            let mut with_report = false;
            let query = full.split_once('?').map(|x| x.1).unwrap_or("");
            for pair in query.split('&').filter(|p| !p.is_empty()) {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let num = |name: &str| pct(v).parse::<i64>().ok().filter(|n| *n >= 0).ok_or((400, "bad_request", format!("{} must be a number", name), Some(name.to_string())));
                match pct(k).as_str() {
                    "limit" => limit = num("limit")?.clamp(1, 200),
                    "offset" => offset = num("offset")?,
                    "report" => with_report = match pct(v).as_str() {
                        "1" => true,
                        "0" => false,
                        _ => return Err((400, "bad_request", "report must be 0 or 1".into(), Some("report".into()))),
                    },
                    other => return Err((400, "unknown_filter", format!("the changes list takes limit, offset and report, not `{}`", other), Some(other.to_string()))),
                }
            }
            Ok((200, changes::change_for(changes::list(&app.db, limit, offset, with_report)?, actor.all_data)))
        }
        ("POST", ["changes", "validate"]) => {
            need(actor, Scope::Build)?;
            let b = parse_body(body)?;
            Ok((200, changes::validate_request(&app.db, &app.contract, &b, actor)?))
        }
        ("POST", ["changes"]) => {
            need(actor, Scope::Build)?;
            if setup {
                return Err((409, "no_workspace", "choose a template or an empty workspace first".to_string(), None));
            }
            let b = parse_body(body)?;
            let surface = CTX.with(|c| c.borrow().1.clone());
            let chg = changes::propose_request(&app.db, &app.contract, &b, actor, &surface)?;
            Ok((201, chg))
        }
        ("GET", ["changes", id]) => {
            need(actor, Scope::Build)?;
            let q = full.split_once('?').map(|x| x.1).unwrap_or("");
            let with_contract = !q.split('&').find_map(|kv| kv.strip_prefix("contract=")).map(pct).is_some_and(|v| v == "0" || v == "false");
            Ok((200, changes::change_for(changes::get_with_contract(&app.db, id, with_contract)?, actor.all_data)))
        }
        ("POST", ["changes", id, "approve"]) => {
            need(actor, Scope::Owner)?;
            let (chg, new) = changes::approve_with_report(&app.db, &app.contract_path, id, &actor.name, body)?;
            app.contract = new; // hot swap: live for the next request, no restart
            Ok((200, changes::change_for(chg, actor.all_data)))
        }
        ("POST", ["changes", id, "reject"]) => {
            need(actor, Scope::Owner)?;
            let note = serde_json::from_str::<Value>(body).ok().and_then(|b| b.get("note").and_then(|n| n.as_str()).map(|s| s.to_string())).unwrap_or_default();
            Ok((200, changes::change_for(changes::reject(&app.db, id, &actor.name, &note)?, actor.all_data)))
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

/// Built-in images, cached by browsers for a day. When one changes, bump the
/// `?v=` on its URL in ui/index.html so browsers fetch the new one at once.
pub fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/assets/icon.png" | "/favicon.ico" => Some(("image/png", include_bytes!("../../../ui/assets/icon.png"))),
        // the installed app's icons (pwa.rs)
        "/assets/icon-512.png" => Some(("image/png", include_bytes!("../../../ui/assets/icon-512.png"))),
        "/assets/icon-maskable-512.png" => Some(("image/png", include_bytes!("../../../ui/assets/icon-maskable-512.png"))),
        "/assets/apple-touch-icon.png" | "/apple-touch-icon.png" => Some(("image/png", include_bytes!("../../../ui/assets/apple-touch-icon.png"))),
        // a notification's badge (sw.js): one colour on a see-through ground, as Android draws
        // a badge from its transparency only (a solid tile shows as a white square)
        "/assets/badge.png" => Some(("image/png", include_bytes!("../../../ui/assets/badge.png"))),
        "/assets/template-crm.jpg" =>Some(("image/jpeg", include_bytes!("../../../ui/assets/template-crm.jpg"))),
        "/assets/template-empty.jpg" => Some(("image/jpeg", include_bytes!("../../../ui/assets/template-empty.jpg"))),
        "/assets/template-wms.jpg" => Some(("image/jpeg", include_bytes!("../../../ui/assets/template-wms.jpg"))),
        // pdf.js (vendor/pdfjs), loaded by the screen's PDF viewer only when a PDF is opened;
        // the version is in the path, so a new one is fetched at once
        "/assets/pdfjs-5.7.284/pdf.min.mjs" => Some(("text/javascript", include_bytes!("../../../vendor/pdfjs/pdf.min.mjs"))),
        "/assets/pdfjs-5.7.284/pdf.worker.min.mjs" => Some(("text/javascript", include_bytes!("../../../vendor/pdfjs/pdf.worker.min.mjs"))),
        _ => None,
    }
}

pub fn err_json(code: &str, msg: &str) -> String {
    json!({"error": {"code": code, "message": msg, "field": null}}).to_string()
}


#[cfg(test)]
mod field_type_tests {
    use super::*;

    #[test]
    fn email_phone_and_url_values() {
        assert!(is_email("aisha@acme.com.my") && is_email("a.b+c@x.io"));
        assert!(!is_email("aisha") && !is_email("a@b") && !is_email("a @b.com") && !is_email("@b.com") && !is_email("a@b.c"));
        assert!(is_phone("+60 12-345 6789") && is_phone("(03) 2141 8888") && is_phone("0123456789"));
        assert!(!is_phone("12345") && !is_phone("call me") && !is_phone("+60 12 345 6789 ext 2"));
        assert!(is_url("https://acme.com.my") && is_url("http://example.com/path?q=1"));
        assert!(!is_url("acme.com") && !is_url("https://") && !is_url("https://no spaces.com") && !is_url("ftp://acme.com"));
    }

    #[test]
    fn typed_fields_refuse_bad_values_with_their_label() {
        let edef = json!({"fields": {"email": {"type": "email", "label": "Email"}, "phone": {"type": "phone"}, "site": {"type": "url"}}});
        let bad = |k: &str, v: &str| validate(&edef, json!({ k: v }).as_object().unwrap(), None).unwrap_err();
        let e = bad("email", "not-an-email");
        assert_eq!((e.0, e.1), (422, "invalid_email"));
        assert!(e.2.starts_with("Email must be an email address"));
        assert_eq!(bad("phone", "abc").1, "invalid_phone");
        assert_eq!(bad("site", "acme.com").1, "invalid_url");
        let ok = json!({"email": "a@acme.com", "phone": "+60 12-345 6789", "site": "https://acme.com"});
        assert!(validate(&edef, ok.as_object().unwrap(), None).is_ok());
    }

    #[test]
    fn computed_values_are_needed_before_paging_only_when_the_query_looks_at_them() {
        let edef = json!({"fields": {"title": {"type": "text"}, "amount": {"type": "money"}},
            "computed": {"weighted": {"type": "money", "expr": "amount * 2"}, "total": {"type": "money", "rollup": {"entity": "Line", "via": "deal", "op": "sum", "field": "x"}}}});
        assert!(!needs_computed(&edef, "limit=50&offset=100"));
        assert!(!needs_computed(&edef, "title=ERP&sort=-amount"));
        assert!(!needs_computed(&edef, "q="));
        assert!(needs_computed(&edef, "q=erp"));
        assert!(needs_computed(&edef, "sort=-weighted"));
        assert!(needs_computed(&edef, "sort=total"));
        assert!(needs_computed(&edef, "weighted=10"));
        assert!(!needs_computed(&json!({"fields": {"title": {"type": "text"}}}), "q=erp"));
    }

    #[test]
    fn search_matches_any_value_ignoring_case_and_counts_before_paging() {
        let edef = json!({"fields": {"title": {"type": "text"}, "amount": {"type": "money"}}});
        let items = vec![json!({"id": "a1", "title": "ERP rollout", "amount": 120000}), json!({"id": "b2", "title": "CRM pilot", "amount": 5000}), json!({"id": "c3", "title": "erp support", "amount": 800})];
        let (page, next, total) = query_page(&edef, "q=ERP&limit=1", items.clone()).unwrap();
        assert_eq!((page.len(), next, total), (1, Some(1), 2));
        assert_eq!(query_page(&edef, "q=5000", items.clone()).unwrap().2, 1);
        assert_eq!(query_page(&edef, "q=", items.clone()).unwrap().2, 3);
        assert_eq!(query_page(&edef, "q=nothing", items).unwrap().2, 0);
    }

    #[test]
    fn format_is_allowed_only_on_text_fields() {
        let stored = |f: Value| json!({"entities": {"Runbook": {"fields": {"name": {"type": "text"}, "body": f}}}});
        let computed = |f: Value| json!({"entities": {"Runbook": {"fields": {"name": {"type": "text"}}, "computed": {"body": f}}}});
        for format in ["html", "markdown"] {
            assert!(check_contract(&stored(json!({"type": "text", "format": format}))).is_empty());
            assert!(check_contract(&computed(json!({"type": "text", "format": format, "expr": "name"}))).is_empty());
            let msg = format!("Runbook.body: format `{format}` is only allowed on text fields");
            assert_eq!(check_contract(&stored(json!({"type": "number", "format": format}))), vec![msg.clone()]);
            assert_eq!(check_contract(&computed(json!({"type": "money", "format": format, "expr": "1"}))), vec![msg]);
        }
        assert_eq!(check_contract(&stored(json!({"type": "text", "format": "plain"}))),
            vec!["Runbook.body: format must be `html` or `markdown`"]);
    }

    #[test]
    fn file_fields_are_checked_in_the_contract_and_not_sortable() {
        let with = |f: Value| json!({"entities": {"Deal": {"fields": {"title": {"type": "text"}, "quote": f}}}});
        assert!(check_contract(&with(json!({"type": "file", "accept": ["pdf"], "max_mb": 2, "multiple": true}))).is_empty());
        assert!(check_contract(&with(json!({"type": "file"}))).is_empty());
        let e = check_contract(&with(json!({"type": "file", "accept": "pdf", "max_mb": 0, "unique": true})));
        assert_eq!(e.len(), 3, "{:?}", e);
        assert!(e.iter().all(|m| m.starts_with("Deal.quote:")));
        let edef = json!({"fields": {"title": {"type": "text"}, "quote": {"type": "file"}}});
        assert_eq!(apply_query(&edef, "sort=quote", vec![]).unwrap_err().1, "unknown_sort");
        let e = apply_query(&edef, "quote=x", vec![]).unwrap_err();
        assert_eq!(e.1, "unknown_filter");
        assert!(e.2.contains("file field"));
    }

    #[test]
    fn crm_template_uses_the_typed_fields_and_has_a_version() {
        let c: Value = serde_yaml::from_str(&template_text("crm").unwrap()).unwrap();
        assert!(check_contract(&c).is_empty(), "{:?}", check_contract(&c));
        assert_eq!(c["entities"]["Contact"]["fields"]["email"]["type"], "email");
        assert_eq!(c["entities"]["Company"]["fields"]["website"]["type"], "url");
        assert_eq!(template_list()["items"][0]["version"], "1.1.0");
    }
}

#[cfg(test)]
mod list_query_tests {
    use super::*;

    fn deals() -> (Value, Vec<Value>) {
        let edef = json!({"fields": {"title": {"type": "text"}, "amount": {"type": "money"}, "stage": {"type": "enum"}}});
        let items = vec![
            json!({"id": "a", "title": "Beta", "amount": 500, "stage": "Lead"}),
            json!({"id": "b", "title": "alpha", "amount": 1200, "stage": "Won"}),
            json!({"id": "c", "title": "Gamma", "stage": "Lead"}),
            json!({"id": "d", "title": "Delta", "amount": 90, "stage": "Lead"}),
        ];
        (edef, items)
    }
    fn ids(v: &[Value]) -> Vec<&str> {
        v.iter().map(|r| r["id"].as_str().unwrap()).collect()
    }

    #[test]
    fn sorts_numbers_by_value_with_missing_values_last() {
        let (edef, items) = deals();
        let (asc, _) = apply_query(&edef, "sort=amount", items.clone()).unwrap();
        assert_eq!(ids(&asc), ["d", "a", "b", "c"]);
        let (desc, _) = apply_query(&edef, "sort=-amount", items).unwrap();
        assert_eq!(ids(&desc), ["b", "a", "d", "c"]);
    }

    #[test]
    fn pages_with_limit_and_offset_and_says_where_the_next_page_starts() {
        let (edef, items) = deals();
        let (p1, next) = apply_query(&edef, "stage=Lead&sort=title&limit=2", items.clone()).unwrap();
        assert_eq!((ids(&p1), next), (vec!["a", "d"], Some(2)));
        let (p2, next) = apply_query(&edef, "stage=Lead&sort=title&limit=2&offset=2", items.clone()).unwrap();
        assert_eq!((ids(&p2), next), (vec!["c"], None));
        let (all, next) = apply_query(&edef, "", items).unwrap();
        assert_eq!((all.len(), next), (4, None));
    }

    #[test]
    fn refuses_unknown_sort_fields_and_bad_numbers() {
        let (edef, items) = deals();
        assert_eq!(apply_query(&edef, "sort=nope", items.clone()).unwrap_err().1, "unknown_sort");
        assert_eq!(apply_query(&edef, "offset=x", items).unwrap_err().1, "bad_request");
    }

    #[test]
    fn indexed_fields_come_from_the_contract() {
        let edef = json!({
            "fields": {"name": {"type": "text", "searchable": true}, "co": {"type": "ref", "entity": "Company"},
                       "code": {"type": "text", "unique": true}, "note": {"type": "text"}, "region": {"type": "text", "index": true}, "stage": {"type": "enum"}},
            "lifecycle": {"field": "stage"}
        });
        let mut f = indexed_fields(&edef);
        f.sort();
        assert_eq!(f, ["co", "code", "name", "region", "stage"]);
    }

    #[test]
    fn datetimes_are_kept_in_utc_and_bad_ones_refused() {
        let edef = json!({"fields": {"opened_at": {"type": "datetime", "label": "Opened"}}});
        let ok = |v: &str| validate(&edef, json!({ "opened_at": v }).as_object().unwrap(), None).map(|m| m["opened_at"].clone());
        assert_eq!(ok("2026-11-29T09:30:00+08:00").unwrap(), json!("2026-11-29T01:30:00Z"));
        assert_eq!(ok("2026-11-29T01:30:00.250Z").unwrap(), json!("2026-11-29T01:30:00Z"));
        for bad in ["2026-11-29", "2026-11-29T09:30:00", "yesterday", "2026-02-30T00:00:00Z"] {
            let e = ok(bad).unwrap_err();
            assert_eq!((e.0, e.1), (422, "invalid_datetime"), "{bad}");
            assert!(e.2.starts_with("Opened must be a date and time"));
        }
        assert!(validate(&edef, json!({"opened_at": null}).as_object().unwrap(), None).is_ok(), "empty is allowed");
        // a filter written with an offset finds the UTC value
        let items = vec![json!({"id": "a", "opened_at": "2026-11-29T01:30:00Z"}), json!({"id": "b", "opened_at": "2026-11-30T01:30:00Z"})];
        let (page, _) = apply_query(&edef, "opened_at=2026-11-29T09%3A30%3A00%2B08%3A00", items.clone()).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0]["id"], "a");
        let (page, _) = apply_query(&edef, "sort=-opened_at", items).unwrap();
        assert_eq!(page[0]["id"], "b");
        assert!(FIELD_TYPES.contains(&"datetime") && TEXT_LIKE.contains(&"datetime"));
    }

    #[test]
    fn the_time_zone_is_a_checked_fixed_offset() {
        let with = |tz: Value| json!({"app": {"timezone": tz}, "entities": {"Task": {"fields": {"due": {"type": "date"}}}}});
        assert_eq!(timezone_offset(&json!({"entities": {}})), Ok(0));
        assert_eq!(timezone_offset(&with(json!("+08:00"))), Ok(480));
        assert_eq!(timezone_offset(&with(json!("-05:30"))), Ok(-330));
        assert!(check_contract(&with(json!("+08:00"))).is_empty());
        for bad in [json!("Asia/Kuala_Lumpur"), json!("8"), json!("+08"), json!(8)] {
            let errs = check_contract(&with(bad.clone()));
            assert!(errs.iter().any(|e| e.starts_with("app.timezone:")), "{bad}: {errs:?}");
        }
    }

    #[test]
    fn contracts_with_date_rules_load_and_wrong_argument_counts_are_refused() {
        let yaml = |expr: &str| format!("app: {{timezone: \"+08:00\"}}\nentities:\n  Task:\n    fields:\n      status: {{type: text}}\n      due: {{type: date}}\n      opened_at: {{type: datetime}}\n    computed:\n      flag: {{type: bool, expr: \"{}\"}}\n", expr);
        for good in ["status != 'Done' && due < today()", "hours_between(opened_at, now()) > 8", "if(days_between(due, today()) > 3, true, false)", "date(add_days(due, 1), 'Do MMM') != ''"] {
            assert!(changes::parse_and_check(&yaml(good)).is_ok(), "{good}");
        }
        let errs = changes::parse_and_check(&yaml("if(due < today(), true)")).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("if() takes 3 arguments, not 2")), "{errs:?}");
        let errs = changes::parse_and_check(&yaml("today(due)")).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("today() takes 0 arguments")), "{errs:?}");
    }

    #[test]
    fn each_request_gives_the_rules_the_clock_in_the_workspace_zone() {
        set_clock(&json!({"app": {"timezone": "+08:00"}}));
        let c = keelson_engine::clock().unwrap();
        assert_eq!(c.offset_min, 480);
        assert!((c.now_ms - unix_millis() as i64).abs() < 60_000);
        set_clock(&json!({}));
        assert_eq!(keelson_engine::clock().unwrap().offset_min, 0);
    }
}

#[cfg(test)]
mod currency_tests {
    use super::*;

    #[test]
    fn money_currency_is_checked_for_stored_and_computed_fields() {
        for section in ["fields", "computed"] {
            let mut c = json!({"entities":{"Deal":{"fields":{"currency":{"type":"enum","values":["MYR","SGD"]}}}}});
            c["entities"]["Deal"][section]["estimated_value"] = json!({"type":"money","currency":"currency"});
            assert!(check_contract(&c).is_empty());
            c["entities"]["Deal"]["fields"]["currency"]["type"] = json!("text");
            assert!(check_contract(&c).is_empty());
            c["entities"]["Deal"][section]["estimated_value"]["currency"] = json!("curr");
            assert!(check_contract(&c).iter().any(|e| e.starts_with("Deal.estimated_value: currency `curr` is not a field of Deal")));
            c["entities"]["Deal"][section]["estimated_value"]["currency"] = json!("MYR");
            assert!(check_contract(&c).is_empty());
            c["entities"]["Deal"][section]["estimated_value"]["currency"] = json!("currency");
            c["entities"]["Deal"]["fields"]["currency"]["type"] = json!("number");
            assert!(check_contract(&c).iter().any(|s| s.contains("must be enum or text")));
            c["entities"]["Deal"][section]["estimated_value"]["type"] = json!("number");
            assert!(check_contract(&c).iter().any(|s| s.contains("only allowed on money")));
            c["entities"]["Deal"][section]["estimated_value"] = json!({"type":"money","currency":42});
            assert!(check_contract(&c).iter().any(|s| s.contains("must name an enum or text")));
        }
    }
}
