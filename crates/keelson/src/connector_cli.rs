//! `keelson connector`:
//! - `ingest <Entity> <file.json>`: applies a file of changes to an entity
//!   filled by a connector, as that connector would (keelson_core::connectors).
//!   For tests, and for loading items from another system. The saved position
//!   of the connector is not touched. It takes the entity's sync lock, so it is
//!   refused while a sync of that entity runs (a server's loop or "sync now").
//! - `status`: every connector entity's status, as REST gives it (no secrets).
//! - `sync <Entity>`: one run now, here, with the saved settings.
//! - `connect <Entity> [--admin] [--mailbox <address>]...`: sign in with
//!   Microsoft (prints the code and the address, waits), then saves the
//!   mailboxes given, or lists the choices.
//! - `disconnect <Entity>`: forgets the sign-in.
//! - `reread <Entity> [--since <date>]`: marks the entity's items (first seen
//!   on or after the date) to be read again by the next syncs; not failures.
use keelson_core::connectors;
use serde_json::Value;
use std::path::Path;

pub const USAGE: &str = "usage: keelson connector ingest <Entity> <changes.json> [--contract contract.yaml] [--db keelson.db | --database-url postgres://...]
       keelson connector status [--contract contract.yaml] [--db keelson.db]
       keelson connector sync <Entity> [--contract contract.yaml] [--db keelson.db]
       keelson connector connect <Entity> [--admin] [--mailbox <address>]... [--contract contract.yaml] [--db keelson.db]
       keelson connector disconnect <Entity> [--contract contract.yaml] [--db keelson.db]
       keelson connector reread <Entity> [--since <YYYY-MM-DD>] [--contract contract.yaml] [--db keelson.db]";

/// Options that take a value.
const WITH_VALUE: [&str; 5] = ["--contract", "--db", "--database-url", "--mailbox", "--since"];

pub fn main(rest: &[String]) -> i32 {
    match run(rest) {
        Ok(out) => {
            println!("{}", out);
            0
        }
        Err(e) => {
            eprintln!("{}", e);
            1
        }
    }
}

/// Does the work and returns what to print: the report, as JSON.
pub fn run(rest: &[String]) -> Result<String, String> {
    let action = rest.first().map(String::as_str).unwrap_or("");
    if !matches!(action, "ingest" | "status" | "sync" | "connect" | "disconnect" | "reread") {
        return Err(USAGE.into());
    }
    let mut plain: Vec<&str> = vec![];
    let mut i = 1;
    while i < rest.len() {
        let s = rest[i].as_str();
        if WITH_VALUE.contains(&s) {
            if i + 1 == rest.len() {
                return Err(format!("{} needs a value", s));
            }
            i += 1;
        } else if s == "--admin" && action == "connect" {
        } else if s.starts_with('-') {
            return Err(format!("unknown option {}\n{}", s, USAGE));
        } else {
            plain.push(s);
        }
        i += 1;
    }
    if action == "status" {
        if !plain.is_empty() {
            return Err(USAGE.into());
        }
        let (m, contract) = crate::connector_server::local(rest)?;
        return Ok(serde_json::to_string_pretty(&m.status(&contract)).unwrap_or_default());
    }
    if action == "reread" {
        let [entity] = plain[..] else { return Err(USAGE.into()) };
        let (m, contract) = crate::connector_server::local(rest)?;
        connector_entity(&contract, entity)?;
        let since = rest.windows(2).find(|w| w[0] == "--since").map(|w| w[1].clone());
        let out = m.reread(entity, &serde_json::json!({"since": since})).map_err(|e| format!("error: {}", e.2))?;
        return Ok(serde_json::to_string_pretty(&out).unwrap_or_default());
    }
    if action == "disconnect" {
        let [entity] = plain[..] else { return Err(USAGE.into()) };
        let (m, contract) = crate::connector_server::local(rest)?;
        connector_entity(&contract, entity)?;
        m.disconnect(entity).map_err(|e| format!("error: {}", e.2))?;
        return Ok(format!("{} is disconnected: the saved sign-in is forgotten; its records are kept.", entity));
    }
    if action == "connect" {
        let [entity] = plain[..] else { return Err(USAGE.into()) };
        let (m, contract) = crate::connector_server::local(rest)?;
        connector_entity(&contract, entity)?;
        let mailboxes: Vec<&str> = rest.windows(2).filter(|w| w[0] == "--mailbox").map(|w| w[1].as_str()).collect();
        let admin = rest.iter().any(|a| a == "--admin");
        let sends = connectors::sending::connector_of(&contract["entities"][entity]) == Some(crate::connector_m365::NAME);
        let start = m.connect(entity, admin, sends).map_err(|e| format!("error: {}", e.2))?;
        eprintln!("To sign in, open {} and enter the code {}", start["verification_uri"].as_str().unwrap_or(""), start["user_code"].as_str().unwrap_or(""));
        let state = loop {
            let st = m.connect_state(entity);
            if st["state"] != "waiting" {
                break st;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        };
        if state["state"] == "failed" || state["state"] == "not_connected" {
            return Err(format!("error: {}", state["message"].as_str().unwrap_or("the sign-in did not finish")));
        }
        let mut out = format!("Connected as {} <{}>.", state["account"]["name"].as_str().unwrap_or(""), state["account"]["address"].as_str().unwrap_or(""));
        if !mailboxes.is_empty() {
            let saved = m.update(entity, &serde_json::json!({"mailboxes": mailboxes})).map_err(|e| format!("error: {}", e.2))?;
            for mb in saved["settings"]["mailboxes"].as_array().into_iter().flatten() {
                out.push_str(&format!("\nReading {} ({} mailbox).", mb["address"].as_str().unwrap_or(""), mb["kind"].as_str().unwrap_or("")));
            }
        } else {
            let choices = m.mailboxes(entity, None).map_err(|e| format!("error: {}", e.2))?;
            out.push_str("\nChoose with --mailbox <address> (repeatable). This account can choose:");
            for c in choices["choices"].as_array().into_iter().flatten() {
                let note = if c["needs_admin"] == true { " (a group: needs an administrator's sign-in, --admin)" } else { "" };
                out.push_str(&format!("\n  {} ({}){}", c["address"].as_str().unwrap_or(""), c["kind"].as_str().unwrap_or(""), note));
            }
            out.push_str(&format!("\n{}", choices["shared_hint"].as_str().unwrap_or("")));
        }
        return Ok(out);
    }
    if action == "sync" {
        let [entity] = plain[..] else { return Err(USAGE.into()) };
        let (m, _) = crate::connector_server::local(rest)?;
        let out = m.run(entity).map_err(|e| format!("error: {}", e.2))?;
        return Ok(serde_json::to_string_pretty(&out).unwrap_or_default());
    }
    let [entity, file] = plain[..] else { return Err(USAGE.into()) };
    let text = std::fs::read_to_string(file).map_err(|e| format!("cannot read {}: {}", file, e))?;
    let mut value: Value = serde_json::from_str(&text).map_err(|e| format!("{} is not valid JSON: {}", file, e))?;
    read_files(&mut value, Path::new(file).parent().unwrap_or(Path::new(".")))?;
    let changes = connectors::parse_changes(&value)?;
    let (contract_path, db) = (crate::opt(rest, "--contract", "contract.yaml"), crate::database_target(rest, "keelson.db"));
    // never beside a sync of the same entity
    let _guard = crate::connector_server::Manager::new(&contract_path, &db).guard(entity).map_err(|e| format!("error: {}", e.2))?;
    let app = crate::open_app(&contract_path, &db)?;
    let report = connectors::apply(&app, entity, &changes).map_err(|e| format!("error: {}", e.2))?;
    let out = serde_json::to_string_pretty(&report.to_json()).unwrap_or_default();
    if report.failed.is_empty() {
        Ok(out)
    } else {
        Err(format!("{}\nerror: {} change(s) failed; they are recorded and tried again when ingested again", out, report.failed.len()))
    }
}

fn connector_entity(contract: &Value, entity: &str) -> Result<(), String> {
    if keelson_core::connectors::service::entities(contract).iter().any(|(e, _)| e == entity) {
        Ok(())
    } else {
        Err(format!("error: {} is not an entity filled by a connector", entity))
    }
}

/// A file in a file fact may be named by `path` (relative to the changes
/// file's folder) instead of `data`: its bytes are read and put in `data`.
fn read_files(v: &mut Value, dir: &Path) -> Result<(), String> {
    let changes = match v {
        Value::Array(a) => a,
        Value::Object(o) => match o.get_mut("changes").and_then(|c| c.as_array_mut()) {
            Some(a) => a,
            None => return Ok(()),
        },
        _ => return Ok(()),
    };
    for facts in changes.iter_mut().filter_map(|c| c.get_mut("facts")).filter_map(|f| f.as_object_mut()) {
        for fact in facts.values_mut() {
            match fact {
                Value::Array(list) => list.iter_mut().try_for_each(|f| read_file(f, dir))?,
                f => read_file(f, dir)?,
            }
        }
    }
    Ok(())
}

fn read_file(f: &mut Value, dir: &Path) -> Result<(), String> {
    let Value::Object(o) = f else { return Ok(()) };
    let Some(p) = o.get("path").and_then(|p| p.as_str()).map(String::from).filter(|_| !o.contains_key("data")) else { return Ok(()) };
    if !keelson_core::import::safe_path(&p) {
        return Err(format!("file `{}`: the path must stay inside the changes file's folder", p));
    }
    let bytes = std::fs::read(dir.join(&p)).map_err(|e| format!("cannot read file `{}`: {}", p, e))?;
    o.remove("path");
    o.entry("name").or_insert_with(|| Value::String(Path::new(&p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    o.insert("data".into(), Value::String(keelson_core::assets::base64(&bytes)));
    Ok(())
}
