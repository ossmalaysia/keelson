//! `keelson import --verify --from <source> --map map.yaml` (docs/migrate.md):
//! the source, read again through the map, against what Keelson holds. Per
//! entity: counts, ids both ways, and every mapped field of a sample of rows
//! (`--all`: every row), files by size and checksum; then the map's own
//! `verify:` totals. PASS or FAIL, as markdown or JSON; exit code 1 on FAIL.
use crate::dec::Dec;
use crate::import_cli::Args;
use crate::map::{self, Check, Kind, Made, Plan};
use crate::migrate_cli::{fail, prepare, Prepared, Stop};
use crate::source::{Source, Val};
use keelson_core::import::{self, Item, Options};
use keelson_core::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Rows compared per entity when neither --all nor --sample is given.
const DEFAULT_SAMPLE: usize = 200;
/// Differences listed per entity or check; the rest are counted.
const MAX_LISTED: usize = 20;

pub fn main(args: &Args, rest: &[String]) -> i32 {
    match run(args, rest) {
        Ok(report) => {
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            } else {
                print!("{}", markdown(&report));
            }
            if report["result"] == "PASS" {
                0
            } else {
                1
            }
        }
        Err(s) => fail(args.json, s),
    }
}

struct Stored {
    data: Value,
    version: i64,
    created: String,
    updated: String,
}

pub(crate) fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => Dec::of_json(a) == Dec::of_json(b),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

pub(crate) fn shown(v: &Value) -> String {
    match v {
        Value::Null => "(none)".to_string(),
        Value::String(s) => format!("`{}`", s),
        other => format!("`{}`", other),
    }
}

/// Which of `n` rows (sorted by id) to compare: all, or `k` spread evenly.
fn sample(n: usize, k: Option<usize>) -> Vec<usize> {
    match k {
        None => (0..n).collect(),
        Some(k) if k >= n => (0..n).collect(),
        Some(0) => vec![],
        Some(k) => (0..k).map(|i| i * n / k).collect(),
    }
}

/// The verify report, as `--json` prints it.
pub fn run(args: &Args, rest: &[String]) -> Result<Value, Stop> {
    let (p, mut src) = prepare(args, rest)?;
    let result = compare(args, &p, &mut src);
    src.close();
    result
}

fn compare(args: &Args, p: &Prepared, src: &mut Source) -> Result<Value, Stop> {
    let contract = &p.app.contract;
    let db = &p.app.db;
    // what the source says each record should be, normalised as an import stores it
    let mut warnings = vec![];
    let mut errors = vec![];
    let mut expected: BTreeMap<String, Vec<(Item, Value)>> = BTreeMap::new();
    let lines = p.made.records.iter().map(|r| (r.at.clone(), r.line.clone())).chain(p.also.iter().map(|i| (i.at.clone(), i.record.clone())));
    for (at, line) in lines {
        match import::check_record(contract, &at, &line, &Options::default(), &mut warnings) {
            Ok(Some(item)) => expected.entry(item.ent.clone()).or_default().push((item, line)),
            Ok(None) => {}
            Err(e) => errors.extend(e),
        }
    }
    if !errors.is_empty() {
        return Err(Stop { errors, warnings });
    }
    let k = if args.all { None } else { Some(args.sample.unwrap_or(DEFAULT_SAMPLE)) };
    let mut stored_all: HashMap<String, HashMap<String, Stored>> = HashMap::new();
    let mut ents = serde_json::Map::new();
    let mut pass = true;
    let mut entity_names: Vec<String> = p.made.rows.keys().cloned().collect();
    for e in expected.keys() {
        if !entity_names.contains(e) {
            entity_names.push(e.clone());
        }
    }
    entity_names.sort();
    for ent in &entity_names {
        let stored = read_stored(db, ent).map_err(|e| Stop { errors: vec![e], warnings: vec![] })?;
        let fields: Vec<(String, Value)> = contract.pointer(&format!("/entities/{}/fields", ent)).and_then(|f| f.as_object()).map(|f| f.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
        let mut items: Vec<&(Item, Value)> = expected.get(ent).map(|v| v.iter().collect()).unwrap_or_default();
        items.sort_by(|a, b| a.0.id.cmp(&b.0.id));
        let missing: Vec<String> = items.iter().filter(|(it, _)| !stored.contains_key(&it.id)).map(|(it, _)| it.id.clone()).collect();
        let mut extra: Vec<String> = stored.keys().filter(|id| !items.iter().any(|(it, _)| &it.id == *id)).cloned().collect();
        extra.sort();
        let mut diffs: Vec<String> = vec![];
        let picked = sample(items.len(), k);
        let mut compared = 0;
        for i in &picked {
            let (it, line) = items[*i];
            let Some(st) = stored.get(&it.id) else { continue };
            compared += 1;
            let at = format!("{} `{}`", ent, it.id);
            for (k, want, have) in [("created_at", &it.created, &st.created), ("updated_at", &it.updated, &st.updated)] {
                if line.get(k).map(|v| !v.is_null()).unwrap_or(false) && want != have {
                    diffs.push(format!("{}.{}: source `{}`, Keelson `{}`", at, k, want, have));
                }
            }
            if line.get("version").map(|v| !v.is_null()).unwrap_or(false) && it.version != st.version {
                diffs.push(format!("{}.version: source {}, Keelson {}", at, it.version, st.version));
            }
            // every stored field: one the source leaves empty must be empty in Keelson too
            for (f, fdef) in &fields {
                if fdef.get("type").and_then(|t| t.as_str()) == Some("file") {
                    continue;
                }
                let want = it.data.get(f).unwrap_or(&Value::Null);
                let have = st.data.get(f).unwrap_or(&Value::Null);
                if !same(want, have) {
                    diffs.push(format!("{}.{}: source {}, Keelson {}", at, f, shown(want), shown(have)));
                }
            }
            let read = |rel: &str| p.made.read_file(p.files_dir.as_deref(), rel);
            for (f, fdef) in &fields {
                if fdef.get("type").and_then(|t| t.as_str()) == Some("file") {
                    compare_files(db, &read, &at, f, &it.files, st.data.get(f), &mut diffs);
                }
            }
            compare_documents(db, &read, &at, ent, it, &mut diffs);
        }
        // records a custom step gave (--also), and fields merge lines gave: checked against the source where the map says how
        let custom = match custom_step(p, src, ent, &stored, &mut diffs) {
            Ok(c) => c,
            Err(e) => return Err(Stop { errors: vec![e], warnings }),
        };
        let ok = missing.is_empty() && extra.is_empty() && diffs.is_empty();
        pass &= ok;
        let n_diffs = diffs.len();
        ents.insert(
            ent.clone(),
            json!({
                "result": if ok { "PASS" } else { "FAIL" },
                "source": items.len(),
                "keelson": stored.len(),
                "missing_in_keelson": listed(&missing),
                "not_in_source": listed(&extra),
                "compared": compared,
                "differences": n_diffs,
                "listed": listed(&diffs),
                "custom_step": custom,
            }),
        );
        stored_all.insert(ent.clone(), stored);
    }
    // the map's own totals
    let mut checks = vec![];
    for c in &p.map.verify {
        if !stored_all.contains_key(&c.entity) {
            let st = read_stored(db, &c.entity).map_err(|e| Stop { errors: vec![e], warnings: vec![] })?;
            stored_all.insert(c.entity.clone(), st);
        }
        let stored = &stored_all[&c.entity];
        let keelson = totals(c, stored.values().map(|s| &s.data));
        let source = match &c.source_sql {
            Some(q) => source_totals(c, src, q).map_err(|e| Stop { errors: vec![format!("verify `{}`: source_sql: {}", c.name, e)], warnings: vec![] })?,
            None => {
                let datas: Vec<Value> = expected.get(&c.entity).into_iter().flatten().map(|(it, _)| Value::Object(it.data.clone())).collect();
                totals(c, datas.iter())
            }
        };
        let (diffs, only_source, only_keelson) = compare_totals(c, &source, &keelson);
        let ok = diffs.is_empty();
        pass &= ok;
        let one = |m: &BTreeMap<String, Dec>| if c.by.is_none() { json!(m.get("").copied().unwrap_or(Dec::ZERO).text()) } else { json!(m.len()) };
        checks.push(json!({
            "name": c.name,
            "result": if ok { "PASS" } else { "FAIL" },
            "source": one(&source),
            "keelson": one(&keelson),
            "groups": if c.by.is_some() { json!(source.len().max(keelson.len())) } else { Value::Null },
            "groups_missing_in_keelson": if c.by.is_some() { listed(&only_source) } else { Value::Null },
            "groups_not_in_source": if c.by.is_some() { listed(&only_keelson) } else { Value::Null },
            "differences": diffs.len(),
            "listed": listed(&diffs),
        }));
    }
    Ok(json!({
        "ok": pass,
        "result": if pass { "PASS" } else { "FAIL" },
        "source": p.source_kind,
        "compared": if args.all { "all".to_string() } else { format!("sample of up to {} rows per entity", k.unwrap_or(0)) },
        "entities": ents,
        "checks": checks,
        "warnings": warnings,
    }))
}

/// A file field: the source's files (`specs`) against what Keelson holds
/// (`have`), by count, name, size and SHA-256.
fn compare_files(db: &keelson_core::db::Db, read: &dyn Fn(&str) -> Result<Vec<u8>, String>, at: &str, f: &str, files: &[(String, Vec<import::FileSpec>, bool)], have: Option<&Value>, diffs: &mut Vec<String>) {
    let no_files = vec![];
    let specs = files.iter().find(|(name, _, _)| name == f).map(|(_, s, _)| s).unwrap_or(&no_files);
    let have: Vec<&Value> = match have {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(Value::Null) | None => vec![],
        Some(v) => vec![v],
    };
    if have.len() != specs.len() {
        diffs.push(format!("{}.{}: source has {} file(s), Keelson {}", at, f, specs.len(), have.len()));
        return;
    }
    for (spec, meta) in specs.iter().zip(have) {
        let bytes = match read(&spec.path) {
            Ok(b) => b,
            Err(e) => {
                diffs.push(format!("{}.{}: cannot read source file `{}`: {}", at, f, spec.path, e));
                continue;
            }
        };
        let sha: String = Sha256::digest(&bytes).iter().map(|b| format!("{:02x}", b)).collect();
        let fid = meta["id"].as_str().unwrap_or("");
        let kept: Option<String> = db.query_row("SELECT sha256 FROM _files WHERE id = ?1", params![fid], |r| r.get(0)).ok();
        if meta["name"].as_str() != Some(spec.name.as_str()) {
            diffs.push(format!("{}.{}: file name: source `{}`, Keelson {}", at, f, spec.name, shown(&meta["name"])));
        }
        if kept.as_deref() != Some(sha.as_str()) || meta["size"].as_u64() != Some(bytes.len() as u64) {
            diffs.push(format!("{}.{}: the file `{}` in Keelson is not the source's (size or checksum differ)", at, f, spec.path));
        }
    }
}

/// Documents already issued in the source (`documents`): Keelson keeps an
/// imported version of each, holding the source's file (by SHA-256) when one
/// was given, and keeps no imported version the source does not give.
fn compare_documents(db: &keelson_core::db::Db, read: &dyn Fn(&str) -> Result<Vec<u8>, String>, at: &str, ent: &str, it: &Item, diffs: &mut Vec<String>) {
    let mut kept: Vec<(String, String)> = vec![];
    if let Ok(mut st) = db.prepare("SELECT doc, sha256 FROM _documents WHERE entity = ?1 AND record_id = ?2 AND origin = 'import'") {
        if let Ok(rows) = st.query_map(params![ent, it.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            kept.extend(rows.flatten());
        }
    }
    for d in &it.docs {
        let mine: Vec<&String> = kept.iter().filter(|(n, _)| *n == d.doc).map(|(_, s)| s).collect();
        if mine.is_empty() {
            diffs.push(format!("{}: document {}: issued in the source, but Keelson keeps no imported version", at, d.doc));
            continue;
        }
        let path = match &d.from {
            import::DocFrom::Render => continue,
            import::DocFrom::File(p) => p.clone(),
            import::DocFrom::Field(f) => match it.files.iter().find(|(n, _, _)| n == f).and_then(|(_, s, _)| s.first()) {
                Some(spec) => spec.path.clone(),
                None => continue,
            },
            import::DocFrom::Parts { html, pdf } => match html.clone().or_else(|| pdf.clone()) {
                Some(p) => p,
                None => continue,
            },
        };
        match read(&path) {
            Ok(bytes) => {
                let sha: String = Sha256::digest(&bytes).iter().map(|b| format!("{:02x}", b)).collect();
                if !mine.contains(&&sha) {
                    diffs.push(format!("{}: document {}: the kept version is not the source's file `{}` (checksum differs)", at, d.doc, path));
                }
            }
            Err(e) => diffs.push(format!("{}: document {}: cannot read source file `{}`: {}", at, d.doc, path, e)),
        }
    }
    let mut extra: Vec<&String> = kept.iter().map(|(n, _)| n).filter(|n| !it.docs.iter().any(|d| &d.doc == *n)).collect();
    extra.dedup();
    for n in extra {
        diffs.push(format!("{}: document {}: Keelson keeps an imported version, but the source does not give it as issued", at, n));
    }
}

/// What a custom step gave one entity, and how much of it the source vouches
/// for. A record of its own (`--also`) for an entity the map reads is looked
/// up among the source rows the map's `where:` leaves out; when it has one,
/// every field the map defines is compared with that row through the map
/// (differences fail the entity, like any other). Fields the map does not
/// define, fields merge lines gave, and records with no source row are counted
/// as "from the custom step, not checked against the source". `null` when the
/// entity has nothing from a custom step.
fn custom_step(p: &Prepared, src: &mut Source, ent: &str, stored: &HashMap<String, Stored>, diffs: &mut Vec<String>) -> Result<Value, String> {
    let contract = &p.app.contract;
    let db = &p.app.db;
    let plain: Vec<&import::Input> = p.also.iter().filter(|i| i.record["entity"].as_str() == Some(ent)).collect();
    let merged: Vec<&BTreeSet<String>> = p.patched.iter().filter(|((e, _), _)| e == ent).map(|(_, f)| f).collect();
    if plain.is_empty() && merged.is_empty() {
        return Ok(Value::Null);
    }
    let mut fields: BTreeMap<String, usize> = BTreeMap::new();
    for f in merged.iter().copied().flatten() {
        *fields.entry(f.clone()).or_default() += 1;
    }
    let em = p.map.entities.iter().find(|e| e.entity == ent && !e.skip);
    // what the map defines for this entity
    let mut defined: BTreeSet<String> = BTreeSet::new();
    if let Some(em) = em {
        defined.extend(em.fields.iter().map(|(f, _)| f.clone()));
        for (k, c) in [("created_at", &em.created), ("updated_at", &em.updated), ("version", &em.version)] {
            if c.is_some() {
                defined.insert(k.to_string());
            }
        }
    }
    // the source rows of these records, among those the map's where: leaves out
    let ids: HashSet<String> = plain.iter().filter_map(|i| i.record["id"].as_str().map(String::from)).collect();
    let mut shadow = Made::default();
    if let (Some(em), Some(unfiltered), Some((_, idcols))) = (em, p.plan.unfiltered.get(ent), p.plan.queries.get(ent)) {
        if !ids.is_empty() {
            let mut plan = Plan::default();
            plan.queries.insert(ent.to_string(), (unfiltered.clone(), idcols.clone()));
            // the rows `by:` looks records up in
            for (_, fm) in &em.fields {
                if let Kind::Ref { entity, by: Some(_), .. } = &fm.kind {
                    if let Some(q) = p.plan.queries.get(entity) {
                        plan.queries.entry(entity.clone()).or_insert_with(|| q.clone());
                    }
                }
            }
            let mut also_ids: HashMap<String, HashSet<String>> = HashMap::new();
            for i in &p.also {
                if let (Some(e), Some(id)) = (i.record["entity"].as_str(), i.record["id"].as_str()) {
                    also_ids.entry(e.to_string()).or_default().insert(id.to_string());
                }
            }
            let existing = |e: &str| -> HashSet<String> { read_stored(db, e).map(|s| s.into_keys().collect()).unwrap_or_default() };
            let only = HashMap::from([(ent.to_string(), ids.clone())]);
            shadow = map::make(&p.map, contract, src, &plan, &also_ids, &existing, p.files_dir.as_deref(), Some(&only));
            for e in &shadow.errors {
                diffs.push(format!("the source row of an --also record: {}", e));
            }
        }
    }
    let rows: HashMap<&str, &map::Record> = shadow.records.iter().filter_map(|r| Some((r.line["id"].as_str()?, r))).collect();
    let read = |rel: &str| shadow.read_file(p.files_dir.as_deref(), rel);
    let mut checked = 0;
    let mut without: Vec<String> = vec![];
    for i in &plain {
        let id = i.record["id"].as_str().unwrap_or("").to_string();
        let given: Vec<String> = i.record.get("data").and_then(|d| d.as_object()).into_iter().flatten().filter(|(_, v)| !v.is_null()).map(|(k, _)| k.clone()).chain(["created_at", "updated_at", "version"].iter().filter(|k| i.record.get(**k).map(|v| !v.is_null()).unwrap_or(false)).map(|k| k.to_string())).collect();
        let (Some(em), Some(row)) = (em, rows.get(id.as_str())) else {
            without.push(id);
            for k in given {
                *fields.entry(k).or_default() += 1;
            }
            continue;
        };
        checked += 1;
        for k in given.into_iter().filter(|k| !defined.contains(k)) {
            *fields.entry(k).or_default() += 1;
        }
        let Some(st) = stored.get(&id) else { continue }; // reported as missing in Keelson
        let item = match import::check_record(contract, &row.at, &row.line, &Options::default(), &mut vec![]) {
            Ok(Some(item)) => item,
            Ok(None) => continue,
            Err(e) => {
                diffs.extend(e);
                continue;
            }
        };
        // a field the source row leaves empty and the custom step fills is the custom step's,
        // as with a merge line; a value the source has must be the one Keelson holds
        let at = format!("{} `{}` (from --also, against its source row)", ent, id);
        let gave = |k: &str| i.record.get(k).map(|v| !v.is_null()).unwrap_or(false);
        let own = |k: &str, fields: &mut BTreeMap<String, usize>| *fields.entry(k.to_string()).or_default() += 1;
        for (k, want, have) in [("created_at", &item.created, &st.created), ("updated_at", &item.updated, &st.updated)] {
            if !defined.contains(k) {
                continue;
            }
            if row.line.get(k).map(|v| !v.is_null()).unwrap_or(false) {
                if want != have {
                    diffs.push(format!("{}.{}: source `{}`, Keelson `{}`", at, k, want, have));
                }
            } else if gave(k) {
                own(k, &mut fields);
            }
        }
        if defined.contains("version") {
            if row.line.get("version").map(|v| !v.is_null()).unwrap_or(false) {
                if item.version != st.version {
                    diffs.push(format!("{}.version: source {}, Keelson {}", at, item.version, st.version));
                }
            } else if gave("version") {
                own("version", &mut fields);
            }
        }
        for (f, _) in &em.fields {
            let have = st.data.get(f).unwrap_or(&Value::Null);
            let empty = |v: &Value| v.is_null() || v.as_array().map(|a| a.is_empty()).unwrap_or(false);
            if contract.pointer(&format!("/entities/{}/fields/{}/type", ent, f)).and_then(|t| t.as_str()) == Some("file") {
                if item.files.iter().all(|(name, specs, _)| name != f || specs.is_empty()) && !empty(have) {
                    own(f, &mut fields);
                } else {
                    compare_files(db, &read, &at, f, &item.files, st.data.get(f), diffs);
                }
                continue;
            }
            let want = item.data.get(f).unwrap_or(&Value::Null);
            if want.is_null() && !have.is_null() {
                own(f, &mut fields);
            } else if !same(want, have) {
                diffs.push(format!("{}.{}: source {}, Keelson {}", at, f, shown(want), shown(have)));
            }
        }
    }
    without.sort();
    Ok(json!({
        "mapped": em.is_some(),
        "records": plain.len(),
        "checked_against_source": checked,
        "without_source_row": listed(&without),
        "merged_records": merged.len(),
        "fields_not_checked": fields.values().sum::<usize>(),
        "fields": fields,
    }))
}

fn listed(v: &[String]) -> Value {
    let mut out: Vec<Value> = v.iter().take(MAX_LISTED).map(|s| json!(s)).collect();
    if v.len() > MAX_LISTED {
        out.push(json!(format!("... and {} more", v.len() - MAX_LISTED)));
    }
    Value::Array(out)
}

fn read_stored(db: &keelson_core::db::Db, ent: &str) -> Result<HashMap<String, Stored>, String> {
    let mut st = db.prepare(&format!("SELECT id, data, version, created_at, updated_at FROM \"{}\"", ent)).map_err(|e| format!("{}: {}", ent, e))?;
    let rows = st
        .query_map(params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)))
        .map_err(|e| format!("{}: {}", ent, e))?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, data, version, created, updated) = row.map_err(|e| format!("{}: {}", ent, e))?;
        out.insert(id, Stored { data: serde_json::from_str(&data).unwrap_or(Value::Null), version, created, updated });
    }
    Ok(out)
}

fn group_key(v: &Value) -> String {
    match v {
        Value::Null => "(empty)".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A check's total per group (one group, keyed "", without `by`).
fn totals<'a>(c: &Check, records: impl Iterator<Item = &'a Value>) -> BTreeMap<String, Dec> {
    let mut out: BTreeMap<String, Dec> = BTreeMap::new();
    for data in records {
        let key = c.by.as_deref().map(|b| group_key(data.get(b).unwrap_or(&Value::Null))).unwrap_or_default();
        let add = match &c.sum {
            Some(f) => Dec::of_json(data.get(f).unwrap_or(&Value::Null)).unwrap_or(Dec::ZERO),
            None => Dec { units: 1, scale: 0 },
        };
        let e = out.entry(key).or_insert(Dec::ZERO);
        *e = e.add(add).unwrap_or(*e);
    }
    out
}

/// The differences between a check's totals on both sides, and the groups
/// found on only one side (source only, Keelson only). A group must be on
/// both sides with the same total: one that is missing on a side is a
/// difference even when its total is 0, so a group with no rows (or a value
/// held differently) cannot pass by summing to nothing.
fn compare_totals(c: &Check, source: &BTreeMap<String, Dec>, keelson: &BTreeMap<String, Dec>) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut diffs = vec![];
    let (mut only_source, mut only_keelson) = (vec![], vec![]);
    let keys: std::collections::BTreeSet<&String> = source.keys().chain(keelson.keys()).collect();
    for key in keys {
        let shown = if c.by.is_some() { format!("`{}`", key) } else { "total".to_string() };
        // (the key of a one-total check is "", on whichever side has rows)
        match (source.get(key), keelson.get(key)) {
            (Some(s), Some(k)) if s != k => diffs.push(format!("{}: source {}, Keelson {}", shown, s.text(), k.text())),
            (Some(_), Some(_)) => {}
            (Some(s), None) if c.by.is_some() => {
                diffs.push(format!("{}: only in the source (total {}); Keelson has no such group", shown, s.text()));
                only_source.push(key.clone());
            }
            (None, Some(k)) if c.by.is_some() => {
                diffs.push(format!("{}: only in Keelson (total {}); the source has no such group", shown, k.text()));
                only_keelson.push(key.clone());
            }
            // without `by` there is one total; an empty side is 0
            (s, k) => {
                let (s, k) = (s.copied().unwrap_or(Dec::ZERO), k.copied().unwrap_or(Dec::ZERO));
                if s != k {
                    diffs.push(format!("{}: source {}, Keelson {}", shown, s.text(), k.text()));
                }
            }
        }
    }
    (diffs, only_source, only_keelson)
}

/// `source_sql`: one row with the total, or (with `by`) rows of the group's
/// value as Keelson holds it and its total.
fn source_totals(c: &Check, src: &mut Source, q: &str) -> Result<BTreeMap<String, Dec>, String> {
    let rows = src.query(q)?;
    let mut out = BTreeMap::new();
    let num = |v: &Val| -> Result<Dec, String> {
        match v {
            Val::Null => Ok(Dec::ZERO),
            Val::Int(i) => Ok(Dec { units: *i as i128, scale: 0 }),
            Val::Float(f) => Dec::of_f64(*f).ok_or_else(|| format!("{} is not a number", f)),
            other => other.text().and_then(|t| Dec::parse(&t)).ok_or_else(|| format!("{:?} is not a number", other.text())),
        }
    };
    for row in &rows.rows {
        if c.by.is_some() {
            if row.len() < 2 {
                return Err("with `by`, the query returns two columns: the group (as Keelson holds it) and its total".to_string());
            }
            let key = match &row[0] {
                Val::Null => "(empty)".to_string(),
                v => v.text().unwrap_or_default(),
            };
            let e = out.entry(key).or_insert(Dec::ZERO);
            *e = e.add(num(&row[1])?).unwrap_or(*e);
        } else {
            out.insert(String::new(), num(row.first().unwrap_or(&Val::Null))?);
        }
    }
    Ok(out)
}

/// The report as markdown, for a person (or to paste into a ticket).
pub fn markdown(r: &Value) -> String {
    let mut out = format!("# Verify: {}\n\nSource: {}. Rows compared field by field: {}.\n\n", r["result"].as_str().unwrap_or(""), r["source"].as_str().unwrap_or(""), r["compared"].as_str().unwrap_or(""));
    out.push_str("| entity | source | Keelson | missing in Keelson | not in source | compared | differences | result |\n|---|---|---|---|---|---|---|---|\n");
    let mut details = String::new();
    for (e, v) in r["entities"].as_object().into_iter().flatten() {
        let n = |k: &str| v[k].as_array().map(|a| a.len()).unwrap_or(0);
        out.push_str(&format!("| {} | {} | {} | {} | {} | {} | {} | {} |\n", e, v["source"], v["keelson"], n("missing_in_keelson"), n("not_in_source"), v["compared"], v["differences"], v["result"].as_str().unwrap_or("")));
        for (k, what) in [("missing_in_keelson", "missing in Keelson"), ("not_in_source", "in Keelson, not in the source"), ("listed", "differs")] {
            for x in v[k].as_array().into_iter().flatten() {
                details.push_str(&format!("- {} {}: {}\n", e, what, x.as_str().unwrap_or("")));
            }
        }
    }
    if let Some(checks) = r["checks"].as_array().filter(|c| !c.is_empty()) {
        out.push_str("\n| check | source | Keelson | result |\n|---|---|---|---|\n");
        for c in checks {
            let show = |v: &Value| if c["groups"].is_null() { v.as_str().unwrap_or("").to_string() } else { format!("{} groups", v) };
            out.push_str(&format!("| {} | {} | {} | {} |\n", c["name"].as_str().unwrap_or(""), show(&c["source"]), show(&c["keelson"]), c["result"].as_str().unwrap_or("")));
            for x in c["listed"].as_array().into_iter().flatten() {
                details.push_str(&format!("- {}: {}\n", c["name"].as_str().unwrap_or(""), x.as_str().unwrap_or("")));
            }
        }
    }
    if !details.is_empty() {
        out.push_str("\n## Differences\n\n");
        out.push_str(&details);
    }
    // what a custom step gave: counted, so nothing passes unseen
    let mut custom = String::new();
    for (e, v) in r["entities"].as_object().into_iter().flatten() {
        let c = &v["custom_step"];
        if c.is_null() {
            continue;
        }
        let fields: Vec<String> = c["fields"].as_object().into_iter().flatten().map(|(f, n)| format!("{} ({})", f, n)).collect();
        custom.push_str(&format!("- {}: {} field value(s) from the custom step, not checked against the source", e, c["fields_not_checked"]));
        if !fields.is_empty() {
            custom.push_str(&format!(": {}", fields.join(", ")));
        }
        custom.push('\n');
        if c["merged_records"].as_u64().unwrap_or(0) > 0 {
            custom.push_str(&format!("  - {} record(s) of the map with fields from merge lines\n", c["merged_records"]));
        }
        if c["records"].as_u64().unwrap_or(0) > 0 {
            custom.push_str(&format!("  - {} record(s) of their own; {} compared with their source row (fields the map defines)\n", c["records"], c["checked_against_source"]));
            let without: Vec<&str> = c["without_source_row"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            if !without.is_empty() {
                let what = if c["mapped"] == true { "with no source row the map can read" } else { "of an entity the map does not read" };
                custom.push_str(&format!("  - {}: {}\n", what, without.join(", ")));
            }
        }
    }
    if !custom.is_empty() {
        out.push_str("\n## From a custom step (--also)\n\n");
        out.push_str(&custom);
    }
    for w in r["warnings"].as_array().into_iter().flatten() {
        out.push_str(&format!("\nwarning: {}", w.as_str().unwrap_or("")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_is_spread_over_the_rows() {
        assert_eq!(sample(10, Some(3)), vec![0, 3, 6]);
        assert_eq!(sample(2, Some(5)), vec![0, 1]);
        assert_eq!(sample(4, None), vec![0, 1, 2, 3]);
        assert!(same(&json!(1020), &json!(1020.0)) && same(&json!(0.1), &json!(0.10)));
        assert!(!same(&json!("1"), &json!(1)));
    }

    #[test]
    fn a_group_on_one_side_only_fails_even_with_a_zero_total() {
        let d = |s: &str| Dec::parse(s).unwrap();
        let by = Check { entity: "Deal".into(), sum: Some("amount".into()), by: Some("stage".into()), source_sql: None, name: "x".into() };
        let source: BTreeMap<String, Dec> = [("OPEN".to_string(), d("10")), ("LOST".to_string(), d("0"))].into();
        let keelson: BTreeMap<String, Dec> = [("OPEN".to_string(), d("10.00")), ("lost".to_string(), d("0"))].into();
        let (diffs, only_s, only_k) = compare_totals(&by, &source, &keelson);
        assert_eq!((only_s, only_k), (vec!["LOST".to_string()], vec!["lost".to_string()]));
        assert_eq!(diffs, vec!["`LOST`: only in the source (total 0); Keelson has no such group", "`lost`: only in Keelson (total 0); the source has no such group"]);
        // both sides, same totals: nothing
        assert!(compare_totals(&by, &source, &source).0.is_empty());
        // one total (no `by`): an empty side is 0
        let one = Check { by: None, ..by };
        assert!(compare_totals(&one, &[(String::new(), d("0"))].into(), &BTreeMap::new()).0.is_empty());
        assert_eq!(compare_totals(&one, &[(String::new(), d("5"))].into(), &BTreeMap::new()).0, vec!["total: source 5, Keelson 0"]);
    }
}
