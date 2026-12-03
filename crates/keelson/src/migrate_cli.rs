//! `keelson import --from <source> --map map.yaml` (docs/migrate.md): rows of
//! another system become records through a map, then load through the same
//! code as a JSON Lines import (one transaction, all or nothing, numbering
//! series raised, one audit entry per record). `--verify` compares the
//! source with what Keelson holds.
use crate::import_cli::Args;
use crate::map::{self, MapFile, Plan};
use crate::source::Source;
use keelson_core::import::{self, Input, Options, Report};
use keelson_core::App;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Everything needed for an import or a verify: the workspace, the map, the
/// source, and the records made from it.
pub struct Prepared {
    pub app: App,
    pub map: MapFile,
    pub plan: Plan,
    pub made: map::Made,
    /// `--also` records of their own (not merge lines).
    pub also: Vec<Input>,
    /// Records of the map that `--also` merge lines changed: (entity, id) ->
    /// the fields (and `created_at` / `updated_at` / `version`) whose value
    /// now comes from a merge line rather than the source.
    pub patched: BTreeMap<(String, String), BTreeSet<String>>,
    /// How many merge lines were applied.
    pub merged: usize,
    pub files_dir: Option<PathBuf>,
    pub source_kind: &'static str,
}

/// A `--also` line with `"merge": true`: fields for the record the map makes
/// with the same entity and id.
struct Patch {
    at: String,
    entity: String,
    id: String,
    /// The line without `merge` / `override`.
    record: Value,
    /// Fields (and record keys) whose mapped value the line may replace.
    overrides: BTreeSet<String>,
}

const RECORD_KEYS: [&str; 3] = ["created_at", "updated_at", "version"];

/// Reads one `--also` line: a record of its own, or a merge line.
fn read_also_line(mut i: Input, errors: &mut Vec<String>) -> Option<Result<Patch, Input>> {
    let (merge, over) = match i.record.as_object_mut() {
        Some(o) => (o.remove("merge"), o.remove("override")),
        None => return Some(Err(i)), // not an object: the import says so
    };
    match merge {
        None | Some(Value::Bool(false)) => {
            if over.is_some() {
                errors.push(format!("{}: `override` goes with \"merge\": true", i.at));
                return None;
            }
            Some(Err(i))
        }
        Some(Value::Bool(true)) => {
            let (Some(entity), Some(id)) = (i.record["entity"].as_str().map(String::from), i.record["id"].as_str().map(String::from)) else {
                errors.push(format!("{}: a merge line names the record it adds to: give `entity` and `id`", i.at));
                return None;
            };
            let overrides: BTreeSet<String> = match over {
                None | Some(Value::Null) => BTreeSet::new(),
                Some(Value::Array(a)) if a.iter().all(|x| x.is_string()) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                Some(other) => {
                    errors.push(format!("{}: `override` lists the fields whose mapped value the line replaces, such as [\"status\"], not {}", i.at, other));
                    return None;
                }
            };
            for f in &overrides {
                let sets = i.record.get("data").and_then(|d| d.get(f)).is_some() || ((RECORD_KEYS.contains(&f.as_str()) || f == "documents") && i.record.get(f).is_some());
                if !sets {
                    errors.push(format!("{}: `override` names `{}`, which the line does not set", i.at, f));
                }
            }
            Some(Ok(Patch { at: i.at, entity, id, record: i.record, overrides }))
        }
        Some(other) => {
            errors.push(format!("{}: `merge` must be true or false, not {}", i.at, other));
            None
        }
    }
}

/// Applies merge lines to the records the map made. A merge line may add a
/// field the map leaves empty, or repeat the mapped value (compared as Keelson
/// stores it: `1020` and `1020.0`, `+08:00` and `Z` are the same); a different
/// value is an error unless the line lists the field under `override`.
/// Returns, per changed record, the fields whose value came from a merge line.
fn apply_patches(contract: &Value, made: &mut map::Made, patches: Vec<Patch>, errors: &mut Vec<String>) -> BTreeMap<(String, String), BTreeSet<String>> {
    let mut patched: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let index: HashMap<(String, String), usize> = made
        .records
        .iter()
        .enumerate()
        .filter_map(|(n, r)| Some(((r.line["entity"].as_str()?.to_string(), r.line["id"].as_str()?.to_string()), n)))
        .collect();
    let mut quiet = vec![];
    for p in patches {
        let key = (p.entity.clone(), p.id.clone());
        let Some(&n) = index.get(&key) else {
            errors.push(format!("{}: merge: the map makes no {} `{}` to add to (a merge line adds fields to a record the map makes; without \"merge\" the line is a record of its own)", p.at, p.entity, p.id));
            continue;
        };
        let rec = &mut made.records[n];
        // both sides as Keelson would store them, to tell a real conflict from a different spelling
        let Ok(Some(mine)) = import::check_record(contract, &rec.at, &rec.line, &Options::default(), &mut quiet) else { continue };
        // its `documents` are checked with the record they join (`field` may name a file the map fills)
        let mut fields_only = p.record.clone();
        if let Some(o) = fields_only.as_object_mut() {
            o.remove("documents");
        }
        let theirs = match import::check_record(contract, &p.at, &fields_only, &Options::default(), &mut quiet) {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(e) => {
                errors.extend(e);
                continue;
            }
        };
        let before = errors.len();
        let conflict = |what: &str, mapped: &Value, given: &Value| format!("{}: merge: {} `{}`.{}: the map gives {}, this line {}; to replace the mapped value, list it: \"override\": [\"{}\"]", p.at, p.entity, p.id, what, crate::verify::shown(mapped), crate::verify::shown(given), what);
        let mut sets: Vec<(bool, String, Value)> = vec![]; // (record key?, name, value)
        for k in RECORD_KEYS {
            let Some(given) = p.record.get(k).filter(|v| !v.is_null()) else { continue };
            let mapped = rec.line.get(k).filter(|v| !v.is_null()).cloned();
            let equal = match k {
                "created_at" => mine.created == theirs.created,
                "updated_at" => mine.updated == theirs.updated,
                _ => mine.version == theirs.version,
            };
            match mapped {
                Some(_) if equal => {}
                Some(m) if !p.overrides.contains(k) => errors.push(conflict(k, &m, given)),
                _ => sets.push((true, k.to_string(), given.clone())),
            }
        }
        let is_file = |f: &str| contract.pointer(&format!("/entities/{}/fields/{}/type", p.entity, f)).and_then(|t| t.as_str()) == Some("file");
        for (k, given) in p.record.get("data").and_then(|d| d.as_object()).into_iter().flatten() {
            let mapped = rec.line["data"].get(k).filter(|v| !v.is_null()).cloned();
            let equal = if is_file(k) { mapped.as_ref() == Some(given) } else { crate::verify::same(mine.data.get(k).unwrap_or(&Value::Null), theirs.data.get(k).unwrap_or(&Value::Null)) };
            match mapped {
                Some(_) if equal => {}
                Some(m) if !p.overrides.contains(k) => errors.push(conflict(k, &m, given)),
                None if given.is_null() => {}
                _ => sets.push((false, k.clone(), given.clone())),
            }
        }
        // documents the custom step marks as issued: each one the map does not already keep
        let mut docs: Vec<(String, Value)> = vec![];
        for (d, v) in p.record.get("documents").and_then(|d| d.as_object()).into_iter().flatten() {
            match rec.line.get("documents").and_then(|m| m.get(d)) {
                Some(m) if m == v => {}
                Some(_) if !p.overrides.contains("documents") => errors.push(format!(
                    "{}: merge: {} `{}`: the map already keeps document {}, differently; to replace it, list it: \"override\": [\"documents\"]",
                    p.at, p.entity, p.id, d
                )),
                _ => docs.push((d.clone(), v.clone())),
            }
        }
        if errors.len() > before {
            continue;
        }
        for (d, v) in docs {
            if !rec.line.get("documents").map(|m| m.is_object()).unwrap_or(false) {
                rec.line["documents"] = json!({});
            }
            rec.line["documents"][&d] = v;
            patched.entry(key.clone()).or_default().insert("documents".to_string());
        }
        let fields = patched.entry(key).or_default();
        for (top, k, v) in sets {
            if top {
                rec.line[&k] = v;
            } else {
                rec.line["data"][&k] = v;
            }
            fields.insert(k);
        }
        rec.at = format!("{} + {}", rec.at, p.at);
    }
    patched.retain(|_, f| !f.is_empty());
    patched
}

/// Problems that stop the command before anything is written.
pub struct Stop {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

fn stop(errors: Vec<String>) -> Stop {
    Stop { errors, warnings: vec![] }
}

/// Reads the map and the `--also` files, opens the workspace and the source,
/// checks the map, reads the rows and makes the records. Nothing is written.
pub fn prepare(args: &Args, rest: &[String]) -> Result<(Prepared, Source), Stop> {
    let (Some(from), Some(map_path)) = (args.from.as_deref(), args.map.as_deref()) else {
        return Err(stop(vec!["give both --from <source> and --map map.yaml".to_string()]));
    };
    if args.input.is_some() {
        return Err(stop(vec!["with --from, records come from the source; add a JSON Lines file with --also".to_string()]));
    }
    let text = std::fs::read_to_string(map_path).map_err(|e| stop(vec![format!("cannot read {}: {}", map_path, e)]))?;
    let m = map::parse(&text).map_err(stop)?;
    let contract_path = crate::opt(rest, "--contract", "contract.yaml");
    if !Path::new(&contract_path).exists() {
        return Err(stop(vec![format!("no contract at {}", contract_path)]));
    }
    let db_path = crate::database_target(rest, "keelson.db");
    let app = crate::open_app(&contract_path, &db_path).map_err(|e| stop(vec![e]))?;
    let files_dir = args.files_dir.clone().map(PathBuf::from);
    // records a custom step produced, loaded in the same transaction
    let mut also = vec![];
    let mut patches = vec![];
    let mut errors = vec![];
    let mut also_ids: HashMap<String, HashSet<String>> = HashMap::new();
    for f in &args.also {
        match std::fs::read_to_string(f) {
            Ok(t) => {
                let (inputs, errs) = import::parse_lines(&t);
                errors.extend(errs.into_iter().map(|e| format!("{} {}", f, e)));
                for mut i in inputs {
                    i.at = format!("{} {}", f, i.at);
                    match read_also_line(i, &mut errors) {
                        Some(Ok(patch)) => patches.push(patch),
                        Some(Err(i)) => {
                            if let (Some(e), Some(id)) = (i.record["entity"].as_str(), i.record["id"].as_str()) {
                                also_ids.entry(e.to_string()).or_default().insert(id.to_string());
                            }
                            also.push(i);
                        }
                        None => {}
                    }
                }
            }
            Err(e) => errors.push(format!("cannot read {}: {}", f, e)),
        }
    }
    if !errors.is_empty() {
        return Err(stop(errors));
    }
    let mut src = Source::open(from).map_err(|e| stop(vec![e]))?;
    let also_entities: HashSet<String> = also_ids.keys().cloned().collect();
    let plan = match map::check(&m, &app.contract, &mut src, &also_entities, files_dir.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            src.close();
            return Err(stop(e));
        }
    };
    let db = &app.db;
    let existing = |ent: &str| -> HashSet<String> {
        let mut out = HashSet::new();
        if let Ok(mut st) = db.prepare(&format!("SELECT id FROM \"{}\"", ent)) {
            if let Ok(rows) = st.query_map(keelson_core::params![], |r| r.get::<_, String>(0)) {
                out.extend(rows.flatten());
            }
        }
        out
    };
    let mut made = map::make(&m, &app.contract, &mut src, &plan, &also_ids, &existing, files_dir.as_deref(), None);
    let source_kind = src.kind();
    let merged = patches.len();
    let mut patched = BTreeMap::new();
    if made.errors.is_empty() {
        let mut errors = vec![];
        // a record of its own with the id of a mapped one: two records, which the import refuses
        let made_ids: HashSet<(&str, &str)> = made.records.iter().filter_map(|r| Some((r.line["entity"].as_str()?, r.line["id"].as_str()?))).collect();
        for i in &also {
            if let (Some(e), Some(id)) = (i.record["entity"].as_str(), i.record["id"].as_str()) {
                if made_ids.contains(&(e, id)) {
                    errors.push(format!("{}: {} `{}` is a record the map makes too; to add fields to it (or change them), write the line with \"merge\": true", i.at, e, id));
                }
            }
        }
        patched = apply_patches(&app.contract, &mut made, patches, &mut errors);
        made.errors = errors;
    }
    if !made.errors.is_empty() {
        let mut warnings = plan.warnings.clone();
        warnings.extend(made.warnings.clone());
        src.close();
        let mut errors = made.errors;
        if errors.len() > 100 {
            let more = errors.len() - 100;
            errors.truncate(100);
            errors.push(format!("... and {} more", more));
        }
        return Err(Stop { errors, warnings });
    }
    Ok((Prepared { app, map: m, plan, made, also, patched, merged, files_dir, source_kind }, src))
}

pub fn main(args: &Args, rest: &[String]) -> i32 {
    if args.verify {
        return crate::verify::main(args, rest);
    }
    match run_import(args, rest) {
        Ok(out) => {
            if args.json {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                print_summary(&out);
            }
            0
        }
        Err(s) => fail(args.json, s),
    }
}

/// `import --from --map`: what was imported (or would be, on a dry run), as
/// the JSON `--json` prints.
pub fn run_import(args: &Args, rest: &[String]) -> Result<Value, Stop> {
    if args.opts_lenient {
        return Err(stop(vec!["--lenient is for JSON Lines files; with a map, every field is named, so there is nothing to drop".to_string()]));
    }
    if args.all || args.sample.is_some() {
        return Err(stop(vec!["--all and --sample go with --verify".to_string()]));
    }
    let (p, src) = prepare(args, rest)?;
    src.close();
    let read_file = |rel: &str| -> Result<Vec<u8>, String> { p.made.read_file(p.files_dir.as_deref(), rel) };
    let opts = Options { lenient: false, replace: args.opts_replace, dry_run: args.opts_dry_run, check_refs: args.opts_check_refs };
    let mut inputs: Vec<Input> = p.made.records.iter().map(|r| Input { at: r.at.clone(), record: r.line.clone() }).collect();
    let n_also = p.also.len();
    inputs.extend(p.also);
    let mut warnings = p.plan.warnings.clone();
    warnings.extend(p.made.warnings.clone());
    match import::run_inputs(&p.app.db, &p.app.contract, p.app.files.as_deref(), &read_file, inputs, vec![], &opts) {
        Ok(report) => {
            warnings.extend(report.warnings.clone());
            let mut out = summary(&report, &p.made, n_also, &p.plan, &warnings, args.opts_dry_run, p.source_kind);
            out["merged"] = json!(p.merged);
            out["merged_records"] = json!(p.patched.len());
            Ok(out)
        }
        Err(errs) => Err(Stop { errors: errs, warnings }),
    }
}

/// Prints what stopped the command (JSON on stdout with `--json`) and says
/// nothing was written. Exit code 1.
pub fn fail(as_json: bool, s: Stop) -> i32 {
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": false, "errors": s.errors, "warnings": s.warnings, "written": false})).unwrap_or_default());
    } else {
        for w in &s.warnings {
            eprintln!("warning: {}", w);
        }
        for e in &s.errors {
            eprintln!("error: {}", e);
        }
        eprintln!("nothing was written");
    }
    1
}

fn summary(r: &Report, made: &map::Made, n_also: usize, plan: &Plan, warnings: &[String], dry_run: bool, kind: &str) -> Value {
    let mut ents = serde_json::Map::new();
    let mut names: Vec<&String> = r.created.keys().chain(r.replaced.keys()).chain(made.rows.keys()).collect();
    names.sort();
    names.dedup();
    for e in names {
        ents.insert(
            e.clone(),
            json!({
                "source_rows": made.rows.get(e).copied().unwrap_or(0),
                "created": r.created.get(e).copied().unwrap_or(0),
                "replaced": r.replaced.get(e).copied().unwrap_or(0),
            }),
        );
    }
    let seqs: Vec<Value> = r.sequences.iter().map(|(e, f, s, n)| json!({"entity": e, "field": f, "series": s, "next": n + 1})).collect();
    json!({
        "ok": true,
        "dry_run": dry_run,
        "written": !dry_run,
        "source": kind,
        "records": r.records(),
        "from_also": n_also,
        "files": r.files,
        "documents": r.documents,
        "entities": ents,
        "sequences": seqs,
        "dangling_refs": r.dangling,
        "unused_tables": plan.unused_tables,
        "warnings": warnings,
    })
}

fn print_summary(v: &Value) {
    for w in v["warnings"].as_array().into_iter().flatten() {
        eprintln!("warning: {}", w.as_str().unwrap_or(""));
    }
    for (e, c) in v["entities"].as_object().into_iter().flatten() {
        let rp = c["replaced"].as_u64().unwrap_or(0);
        println!("  {:<24} {} rows read, {} new{}", e, c["source_rows"], c["created"], if rp > 0 { format!(", {} replaced", rp) } else { String::new() });
    }
    if v["from_also"].as_u64().unwrap_or(0) > 0 {
        println!("  ({} of the records came from --also)", v["from_also"]);
    }
    if v["merged"].as_u64().unwrap_or(0) > 0 {
        println!("  ({} --also merge lines added fields to {} records of the map)", v["merged"], v["merged_records"]);
    }
    for s in v["sequences"].as_array().into_iter().flatten() {
        println!("  numbering {}.{} {}: next is {}", s["entity"].as_str().unwrap_or(""), s["field"].as_str().unwrap_or(""), s["series"].as_str().unwrap_or(""), s["next"]);
    }
    for (e, n) in v["documents"].as_object().into_iter().flatten() {
        println!("  kept documents of {}: {}", e, n);
    }
    for d in v["dangling_refs"].as_array().into_iter().flatten() {
        println!("  dangling ref: {}", d.as_str().unwrap_or(""));
    }
    let unused: Vec<&str> = v["unused_tables"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
    if !unused.is_empty() {
        println!("  source tables the map does not read: {}", unused.join(", "));
    }
    let what = format!("{} records, {} files", v["records"], v["files"]);
    if v["dry_run"] == true {
        println!("dry run: {} would be imported from the {} source; nothing was written", what, v["source"].as_str().unwrap_or(""));
    } else {
        println!("imported {} from the {} source", what, v["source"].as_str().unwrap_or(""));
    }
}
