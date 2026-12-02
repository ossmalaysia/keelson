//! `keelson import --verify --from <source> --map map.yaml` (docs/migrate.md):
//! the source, read again through the map, against what Keelson holds. Per
//! entity: counts, ids both ways, and every mapped field of a sample of rows
//! (`--all`: every row), files by size and checksum; then the map's own
//! `verify:` totals. PASS or FAIL, as markdown or JSON; exit code 1 on FAIL.
use crate::dec::Dec;
use crate::import_cli::{read_under, Args};
use crate::map::Check;
use crate::migrate_cli::{fail, prepare, Stop};
use crate::source::{Source, Val};
use keelson_core::import::{self, Item, Options};
use keelson_core::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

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

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => Dec::of_json(a) == Dec::of_json(b),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

fn shown(v: &Value) -> String {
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

fn compare(args: &Args, p: &crate::migrate_cli::Prepared, src: &mut Source) -> Result<Value, Stop> {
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
            let no_files = vec![];
            for (f, fdef) in &fields {
                if fdef.get("type").and_then(|t| t.as_str()) != Some("file") {
                    continue;
                }
                let specs = it.files.iter().find(|(name, _, _)| name == f).map(|(_, s, _)| s).unwrap_or(&no_files);
                let have: Vec<&Value> = match st.data.get(f) {
                    Some(Value::Array(a)) => a.iter().collect(),
                    Some(Value::Null) | None => vec![],
                    Some(v) => vec![v],
                };
                if have.len() != specs.len() {
                    diffs.push(format!("{}.{}: source has {} file(s), Keelson {}", at, f, specs.len(), have.len()));
                    continue;
                }
                for (spec, meta) in specs.iter().zip(have) {
                    let bytes = match read_under(p.files_dir.as_deref(), &spec.path) {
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
        }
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
        let mut diffs = vec![];
        let keys: std::collections::BTreeSet<&String> = source.keys().chain(keelson.keys()).collect();
        for key in keys {
            let (s, k) = (source.get(key).copied().unwrap_or(Dec::ZERO), keelson.get(key).copied().unwrap_or(Dec::ZERO));
            if s != k {
                diffs.push(format!("{}: source {}, Keelson {}", if c.by.is_some() { key.as_str() } else { "total" }, s.text(), k.text()));
            }
        }
        let ok = diffs.is_empty();
        pass &= ok;
        let one = |m: &BTreeMap<String, Dec>| if c.by.is_none() { json!(m.get("").copied().unwrap_or(Dec::ZERO).text()) } else { json!(m.len()) };
        checks.push(json!({
            "name": c.name,
            "result": if ok { "PASS" } else { "FAIL" },
            "source": one(&source),
            "keelson": one(&keelson),
            "groups": if c.by.is_some() { json!(source.len().max(keelson.len())) } else { Value::Null },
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
}
