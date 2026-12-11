//! `keelson export` (docs/migrate.md): every record of the chosen entities
//! as JSON Lines in exactly the format `keelson import` reads, and their
//! files under `<out>/files`, so an export imports again unchanged: into a
//! new database, onto another server, or back after a rehearsal.
use keelson_core::{files, params, App};
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::Path;

pub const USAGE: &str = "usage: keelson export --out <new folder> [--entities A,B] [--contract contract.yaml] [--db keelson.db | --database-url postgres://...] [--json]";

pub fn main(rest: &[String]) -> i32 {
    let mut out = None;
    let mut entities: Option<Vec<String>> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--json" => as_json = true,
            "--out" | "--entities" | "--contract" | "--db" | "--database-url" => {
                let Some(v) = rest.get(i + 1) else {
                    eprintln!("error: {} needs a value\n{}", rest[i], USAGE);
                    return 2;
                };
                match rest[i].as_str() {
                    "--out" => out = Some(v.clone()),
                    "--entities" => entities = Some(v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()),
                    _ => {}
                }
                i += 1;
            }
            other => {
                eprintln!("error: unexpected {}\n{}", other, USAGE);
                return 2;
            }
        }
        i += 1;
    }
    let Some(out) = out else {
        eprintln!("{}", USAGE);
        return 2;
    };
    let contract_path = crate::opt(rest, "--contract", "contract.yaml");
    if !Path::new(&contract_path).exists() {
        eprintln!("error: no contract at {}", contract_path);
        return 1;
    }
    let app = match crate::open_app(&contract_path, &crate::database_target(rest, "keelson.db")) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    match run(&app, entities.as_deref(), Path::new(&out)) {
        Ok(report) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            } else {
                for (e, n) in report["entities"].as_object().into_iter().flatten() {
                    println!("  {:<24} {}", e, n);
                }
                for w in report["warnings"].as_array().into_iter().flatten() {
                    eprintln!("warning: {}", w.as_str().unwrap_or(""));
                }
                println!("exported {} records, {} files ({} kept document versions) to {}", report["records"], report["files"], report["documents"], out);
                println!("import it with: keelson import {} --files-dir {}", report["records_file"].as_str().unwrap_or(""), report["files_dir"].as_str().unwrap_or(""));
            }
            0
        }
        Err(e) => {
            if as_json {
                println!("{}", json!({"ok": false, "errors": [e]}));
            } else {
                eprintln!("error: {}", e);
            }
            1
        }
    }
}

/// A file name that is safe as the last part of a path inside the files folder.
fn path_name(name: &str) -> String {
    let n: String = files::clean_name(name).chars().map(|c| if matches!(c, ':' | '\\' | '/') { '_' } else { c }).collect();
    if n == ".." || n == "." {
        "file".to_string()
    } else {
        n
    }
}

/// Writes `<out>/records.jsonl` and `<out>/files/`. Returns what was written.
pub fn run(app: &App, only: Option<&[String]>, out: &Path) -> Result<Value, String> {
    let ents = app.contract.get("entities").and_then(|e| e.as_object()).ok_or("there is no contract with entities to export")?;
    let names: Vec<String> = match only {
        Some(list) => {
            for e in list {
                if !ents.contains_key(e) {
                    return Err(format!("the contract has no entity `{}` (it has: {})", e, ents.keys().cloned().collect::<Vec<_>>().join(", ")));
                }
            }
            list.to_vec()
        }
        None => ents.keys().cloned().collect(),
    };
    let records_file = out.join("records.jsonl");
    if records_file.exists() {
        return Err(format!("{} already exists; choose a new folder", records_file.display()));
    }
    let files_dir = out.join("files");
    std::fs::create_dir_all(&files_dir).map_err(|e| format!("cannot create {}: {}", files_dir.display(), e))?;
    // written under another name and renamed when complete, so a failed export leaves nothing to import by mistake
    let partial = out.join("records.jsonl.partial");
    let result = write_all(app, &names, ents, &partial, &files_dir);
    match result {
        Ok(mut report) => {
            std::fs::rename(&partial, &records_file).map_err(|e| format!("cannot write {}: {}", records_file.display(), e))?;
            report["records_file"] = json!(records_file.to_string_lossy());
            Ok(report)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}

fn write_all(app: &App, names: &[String], ents: &Map<String, Value>, partial: &Path, files_dir: &Path) -> Result<Value, String> {
    let mut w = std::io::BufWriter::new(std::fs::File::create(partial).map_err(|e| format!("cannot write {}: {}", partial.display(), e))?);
    let mut counts = Map::new();
    let (mut n_records, mut n_files, mut n_documents) = (0usize, 0usize, 0usize);
    let mut warnings: Vec<String> = vec![];
    for ent in names {
        let edef = &ents[ent];
        let fields = edef.get("fields").and_then(|f| f.as_object()).cloned().unwrap_or_default();
        let mut st = app.db.prepare(&format!("SELECT id, data, version, created_at, updated_at FROM \"{}\" ORDER BY created_at, id", ent)).map_err(|e| format!("{}: {}", ent, e))?;
        let rows = st
            .query_map(params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)))
            .map_err(|e| format!("{}: {}", ent, e))?;
        let mut n = 0;
        let mut dropped: Map<String, Value> = Map::new();
        for row in rows {
            let (id, data, version, created, updated) = row.map_err(|e| format!("{}: {}", ent, e))?;
            let stored: Map<String, Value> = serde_json::from_str(&data).unwrap_or_default();
            let mut out_data = Map::new();
            for (k, v) in stored {
                let Some(fdef) = fields.get(&k) else {
                    // computed values and fields the contract no longer has: import would refuse them
                    if edef.pointer(&format!("/computed/{}", k)).is_none() {
                        dropped.insert(k, Value::Null);
                    }
                    continue;
                };
                if fdef.get("type").and_then(|t| t.as_str()) == Some("file") && !v.is_null() {
                    let metas: Vec<&Value> = match &v {
                        Value::Array(a) => a.iter().collect(),
                        one => vec![one],
                    };
                    let mut specs = vec![];
                    for m in metas {
                        let fid = m["id"].as_str().unwrap_or("");
                        let name = m["name"].as_str().unwrap_or("file");
                        let store = app.files.as_deref().ok_or("this server has no file storage, so its files cannot be exported")?;
                        let bytes = store.read(fid).map_err(|e| format!("{} `{}`.{}: file {} ({}): {}", ent, id, k, fid, name, e))?;
                        let rel = format!("{}/{}", fid, path_name(name));
                        let dest = files_dir.join(&rel);
                        std::fs::create_dir_all(dest.parent().unwrap_or(files_dir)).map_err(|e| e.to_string())?;
                        std::fs::write(&dest, &bytes).map_err(|e| format!("cannot write {}: {}", dest.display(), e))?;
                        n_files += 1;
                        specs.push(json!({"file": rel, "name": name, "content_type": m["mime"].as_str().unwrap_or("application/octet-stream")}));
                    }
                    let value = if matches!(v, Value::Array(_)) { Value::Array(specs) } else { specs.into_iter().next().unwrap_or(Value::Null) };
                    out_data.insert(k, value);
                } else {
                    out_data.insert(k, v);
                }
            }
            let mut line = json!({"entity": ent, "id": id, "created_at": created, "updated_at": updated, "version": version, "data": out_data});
            // kept versions of its documents, byte for byte (never drawn again)
            let kept = keelson_core::documents::export(&app.db, app.files.as_deref(), &app.contract, ent, &id)?;
            if !kept.is_empty() {
                let mut docs = Map::new();
                for k in kept {
                    let base = format!("documents/{}/{}/{}-v{}", path_name(ent), path_name(&id), path_name(&k.doc), k.version);
                    let mut write = |bytes: &[u8], ext: &str| -> Result<String, String> {
                        let rel = format!("{}.{}", base, ext);
                        let dest = files_dir.join(&rel);
                        std::fs::create_dir_all(dest.parent().unwrap_or(files_dir)).map_err(|e| e.to_string())?;
                        std::fs::write(&dest, bytes).map_err(|e| format!("cannot write {}: {}", dest.display(), e))?;
                        n_files += 1;
                        Ok(rel)
                    };
                    let mut v = json!({"version": k.version, "kept_at": k.kept_at, "kept_by": k.kept_by, "filename": k.filename, "data": k.data, "hidden": k.hidden, "assets": k.assets});
                    if let Some(template) = &k.template {
                        v["template"] = template.to_json();
                    }
                    if let Some(h) = &k.html {
                        v["html"] = json!(write(h, "html")?);
                    }
                    if let Some(p) = &k.pdf {
                        v["pdf"] = json!(write(p, "pdf")?);
                    }
                    n_documents += 1;
                    if let Some(list) = docs.entry(k.doc.clone()).or_insert_with(|| json!([])).as_array_mut() {
                        list.push(v);
                    }
                }
                line["documents"] = Value::Object(docs);
            }
            writeln!(w, "{}", line).map_err(|e| e.to_string())?;
            n += 1;
        }
        if !dropped.is_empty() {
            warnings.push(format!("{}: values of fields the contract does not have were left out: {}", ent, dropped.keys().cloned().collect::<Vec<_>>().join(", ")));
        }
        n_records += n;
        counts.insert(ent.clone(), json!(n));
    }
    w.flush().map_err(|e| e.to_string())?;
    Ok(json!({
        "ok": true,
        "records": n_records,
        "files": n_files,
        "documents": n_documents,
        "entities": counts,
        "files_dir": files_dir.to_string_lossy(),
        "warnings": warnings,
    }))
}
