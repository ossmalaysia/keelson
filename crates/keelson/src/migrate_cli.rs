//! `keelson import --from <source> --map map.yaml` (docs/migrate.md): rows of
//! another system become records through a map, then load through the same
//! code as a JSON Lines import (one transaction, all or nothing, numbering
//! series raised, one audit entry per record). `--verify` compares the
//! source with what Keelson holds.
use crate::import_cli::{read_under, Args};
use crate::map::{self, MapFile, Plan};
use crate::source::Source;
use keelson_core::import::{self, Input, Options, Report};
use keelson_core::App;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Everything needed for an import or a verify: the workspace, the map, the
/// source, and the records made from it.
pub struct Prepared {
    pub app: App,
    pub map: MapFile,
    pub plan: Plan,
    pub made: map::Made,
    pub also: Vec<Input>,
    pub files_dir: Option<PathBuf>,
    pub source_kind: &'static str,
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
    let mut errors = vec![];
    let mut also_ids: HashMap<String, HashSet<String>> = HashMap::new();
    for f in &args.also {
        match std::fs::read_to_string(f) {
            Ok(t) => {
                let (inputs, errs) = import::parse_lines(&t);
                errors.extend(errs.into_iter().map(|e| format!("{} {}", f, e)));
                for mut i in inputs {
                    if let (Some(e), Some(id)) = (i.record["entity"].as_str(), i.record["id"].as_str()) {
                        also_ids.entry(e.to_string()).or_default().insert(id.to_string());
                    }
                    i.at = format!("{} {}", f, i.at);
                    also.push(i);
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
    let made = map::make(&m, &app.contract, &mut src, &plan, &also_ids, &existing, files_dir.as_deref());
    let source_kind = src.kind();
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
    Ok((Prepared { app, map: m, plan, made, also, files_dir, source_kind }, src))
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
    let read_file = |rel: &str| -> Result<Vec<u8>, String> { read_under(p.files_dir.as_deref(), rel) };
    let opts = Options { lenient: false, replace: args.opts_replace, dry_run: args.opts_dry_run, check_refs: args.opts_check_refs };
    let mut inputs: Vec<Input> = p.made.records.iter().map(|r| Input { at: r.at.clone(), record: r.line.clone() }).collect();
    let n_also = p.also.len();
    inputs.extend(p.also);
    let mut warnings = p.plan.warnings.clone();
    warnings.extend(p.made.warnings.clone());
    match import::run_inputs(&p.app.db, &p.app.contract, p.app.files.as_deref(), &read_file, inputs, vec![], &opts) {
        Ok(report) => {
            warnings.extend(report.warnings.clone());
            Ok(summary(&report, &p.made, n_also, &p.plan, &warnings, args.opts_dry_run, p.source_kind))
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
    for s in v["sequences"].as_array().into_iter().flatten() {
        println!("  numbering {}.{} {}: next is {}", s["entity"].as_str().unwrap_or(""), s["field"].as_str().unwrap_or(""), s["series"].as_str().unwrap_or(""), s["next"]);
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
