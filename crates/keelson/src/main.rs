use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

type ApiErr = (u16, &'static str, String, Option<String>);

fn now() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{}.{:03}", d.as_secs(), d.subsec_millis())
}

fn new_id() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{:x}{:x}", d.as_nanos(), std::process::id())
}

fn load_contract(path: &str) -> Result<Value, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {}", path, e))?;
    serde_yaml::from_str::<Value>(&s).map_err(|e| format!("YAML parse error: {}", e))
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
    let mut ddl = String::from("CREATE TABLE IF NOT EXISTS _audit (entity TEXT, record_id TEXT, action TEXT, at TEXT);");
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
                            if t.is_none() {
                                errs.push(format!("{}.{}: missing `type`", name, fname));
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
                return Err((422, "required", format!("field `{}` is required", k), Some(k.clone())));
            }
            continue;
        }
        match fdef.get("type").and_then(|t| t.as_str()).unwrap_or("text") {
            "enum" => {
                let ok = fdef.get("values").and_then(|v| v.as_array()).map(|a| a.contains(&val)).unwrap_or(false);
                if !ok {
                    return Err((422, "invalid_enum", format!("field `{}` must be one of the allowed values", k), Some(k.clone())));
                }
            }
            "number" | "money" => {
                if !val.is_number() {
                    return Err((422, "invalid_number", format!("field `{}` must be numeric", k), Some(k.clone())));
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

fn audit(db: &Connection, ent: &str, id: &str, action: &str) {
    let _ = db.execute(
        "INSERT INTO _audit (entity, record_id, action, at) VALUES (?1, ?2, ?3, ?4)",
        params![ent, id, action, now()],
    );
}

fn dberr(e: rusqlite::Error) -> ApiErr {
    (400, "db_error", e.to_string(), None)
}

fn parse_body(body: &str) -> Result<Map<String, Value>, ApiErr> {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err((400, "bad_request", "body must be a JSON object".to_string(), None)),
    }
}

/// Engine rules on every write: lifecycle transition, computed fields, invariants.
fn rules(edef: &Value, old: Option<&Value>, data: Map<String, Value>) -> Result<Map<String, Value>, ApiErr> {
    let mut rec = Value::Object(data);
    let mut v = keelson_engine::check_transition(edef, old, &rec);
    keelson_engine::apply_computed(edef, &mut rec);
    v.extend(keelson_engine::check_invariants(edef, &rec));
    if let Some(x) = v.into_iter().next() {
        let code = match x.code.as_str() {
            "transition_not_allowed" => "transition_not_allowed",
            "guard_failed" => "guard_failed",
            "invariant_failed" => "invariant_failed",
            _ => "rule_violation",
        };
        return Err((422, code, x.message, x.field));
    }
    match rec {
        Value::Object(m) => Ok(m),
        _ => unreachable!(),
    }
}

fn handle(db: &Connection, contract: &Value, method: &str, path: &str, body: &str) -> Result<(u16, Value), ApiErr> {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if parts.len() < 3 || parts[0] != "api" || parts[1] != "v1" {
        return Err((404, "not_found", "no such route".to_string(), None));
    }
    match (method, parts[2], parts.len()) {
        ("GET", "meta", 3) => return Ok((200, contract.clone())),
        ("GET", "audit", 3) => {
            let mut st = db.prepare("SELECT entity, record_id, action, at FROM _audit ORDER BY rowid").map_err(dberr)?;
            let items: Vec<Value> = st
                .query_map([], |r| {
                    Ok(json!({"entity": r.get::<_, String>(0)?, "id": r.get::<_, String>(1)?, "action": r.get::<_, String>(2)?, "at": r.get::<_, String>(3)?}))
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
            return Ok((200, keelson_engine::explain(edef, &rec)));
        }
        (_, "records", 4) | (_, "records", 5) => {}
        _ => return Err((404, "not_found", "no such route".to_string(), None)),
    }
    let ent = parts[3];
    let edef = contract
        .get("entities")
        .and_then(|e| e.get(ent))
        .ok_or((404, "unknown_entity", format!("unknown entity `{}`", ent), None))?;
    if parts.len() == 4 {
        match method {
            "GET" => {
                let mut st = db
                    .prepare(&format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" ORDER BY created_at, rowid", ent))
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
                Ok((200, json!({ "items": items })))
            }
            "POST" => {
                let data = rules(edef, None, validate(edef, &parse_body(body)?, None)?)?;
                let id = new_id();
                let t = now();
                db.execute(
                    &format!("INSERT INTO \"{}\" (id, data, version, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)", ent),
                    params![id, Value::Object(data).to_string(), t],
                )
                .map_err(dberr)?;
                audit(db, ent, &id, "create");
                Ok((201, get_one(db, ent, &id)?))
            }
            _ => Err((400, "bad_request", "method not allowed".to_string(), None)),
        }
    } else {
        let id = parts[4];
        let cur = get_one(db, ent, id)?;
        match method {
            "GET" => Ok((200, cur)),
            "PATCH" | "PUT" => {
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
                let old = Value::Object(base.clone());
                let data = rules(edef, Some(&old), validate(edef, &parse_body(body)?, Some(base))?)?;
                db.execute(
                    &format!("UPDATE \"{}\" SET data = ?1, version = version + 1, updated_at = ?2 WHERE id = ?3", ent),
                    params![Value::Object(data).to_string(), now(), id],
                )
                .map_err(dberr)?;
                audit(db, ent, id, "update");
                Ok((200, get_one(db, ent, id)?))
            }
            "DELETE" => {
                db.execute(&format!("DELETE FROM \"{}\" WHERE id = ?1", ent), params![id]).map_err(dberr)?;
                audit(db, ent, id, "delete");
                Ok((200, json!({"deleted": true, "id": id})))
            }
            _ => Err((400, "bad_request", "method not allowed".to_string(), None)),
        }
    }
}

fn serve(contract_path: &str, db_path: &str, port: u16) -> i32 {
    // No contract file yet = setup mode: the UI shows the template gallery.
    let mut contract = if std::path::Path::new(contract_path).exists() {
        match load_contract(contract_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {}", e);
                return 1;
            }
        }
    } else {
        Value::Null
    };
    let errs = if contract.is_null() { vec![] } else { check_contract(&contract) };
    if !errs.is_empty() {
        for e in errs {
            eprintln!("error: {}", e);
        }
        return 1;
    }
    let db = match Connection::open(db_path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: cannot open db: {}", e);
            return 1;
        }
    };
    if let Err(e) = ensure_tables(&db, &contract) {
        eprintln!("error: {}", e);
        return 1;
    }
    let server = match tiny_http::Server::http(("0.0.0.0", port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot bind port {}: {}", port, e);
            return 1;
        }
    };
    if contract.is_null() {
        println!("keelson: no contract at {} - open http://localhost:{} to choose a template or start empty", contract_path, port);
    } else {
        println!("keelson serving {} on http://localhost:{}", contract_path, port);
    }
    for mut req in server.incoming_requests() {
        let method = req.method().as_str().to_string();
        let url = req.url().to_string();
        let path = url.split('?').next().unwrap_or("/").to_string();
        let mut body = String::new();
        let _ = req.as_reader().read_to_string(&mut body);
        let (code, ctype, out) = if method == "GET" && (path == "/" || path == "/index.html") {
            let html = std::fs::read_to_string("ui/index.html").unwrap_or_else(|_| include_str!("../../../ui/index.html").to_string());
            (200, "text/html; charset=utf-8", html)
        } else if method == "GET" && path == "/api/v1/templates" {
            (200, "application/json", template_list().to_string())
        } else if method == "GET" && path == "/api/v1/meta" && contract.is_null() {
            (200, "application/json", json!({"setup": true, "entities": {}}).to_string())
        } else if method == "POST" && path == "/api/v1/workspace" {
            let r = if contract.is_null() {
                create_workspace(&db, contract_path, &body)
            } else {
                Err((409, "workspace_exists", "this workspace already has a contract".to_string(), None))
            };
            match r {
                Ok(c) => {
                    contract = c;
                    (201, "application/json", contract.to_string())
                }
                Err((c, code, msg, field)) => (c, "application/json", json!({"error": {"code": code, "message": msg, "field": field}}).to_string()),
            }
        } else {
            match handle(&db, &contract, &method, &path, &body) {
                Ok((c, v)) => (c, "application/json", v.to_string()),
                Err((c, code, msg, field)) => (
                    c,
                    "application/json",
                    json!({"error": {"code": code, "message": msg, "field": field}}).to_string(),
                ),
            }
        };
        let resp = tiny_http::Response::from_string(out)
            .with_status_code(code)
            .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], ctype.as_bytes()).unwrap());
        let _ = req.respond(resp);
    }
    0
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
            match load_contract(&p) {
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
                Ok(c) => {
                    let errs = check_contract(&c);
                    if errs.is_empty() {
                        println!("OK {}", p);
                        0
                    } else {
                        for e in errs {
                            eprintln!("error: {}", e);
                        }
                        1
                    }
                }
            }
        }
        Some("serve") => {
            let port = opt(rest, "--port", "8080").parse().unwrap_or(8080);
            serve(&opt(rest, "--contract", "contract.yaml"), &opt(rest, "--db", "keelson.db"), port)
        }
        _ => {
            eprintln!("usage: keelson templates | init --template <crm|empty|...> [dir] | validate [contract.yaml] | serve [--contract contract.yaml] [--db keelson.db] [--port 8080]");
            2
        }
    };
    std::process::exit(code);
}
