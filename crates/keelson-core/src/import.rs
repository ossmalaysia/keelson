//! Loading records that already exist somewhere else (`keelson import`): a
//! move from another system, where each record keeps its id, its timestamps,
//! its state and its numbers. See docs/import.md.
//!
//! The input is JSON Lines, one record per line:
//!
//! ```json
//! {"entity":"Quotation","id":"...","created_at":"...","updated_at":"...","version":3,"data":{...}}
//! ```
//!
//! Unlike a normal write, an import runs no rules: no lifecycle check, no
//! `set:` of a move, no automations, no invariants, and numbered fields are
//! written as given. What it does check is the shape of the data: the entity
//! and every field exist in the contract, and each value has the field's type.
//! Field `unique` (numbered fields included) still holds, so a number cannot
//! end up twice. Everything is written in one transaction: either the whole
//! file is loaded or nothing is. Afterwards each numbering series is raised to
//! the highest imported number in it, so the next record carries on from there.
//!
//! A line with `"merge": true` changes a record that is already there: only
//! the fields it gives are set (the rest stay as they are), its version goes
//! up by one, `created_at` is kept and `updated_at` is the one given or now.
//! It is how changes made elsewhere are brought into records that were
//! imported before and may have been worked on since (a top-up).
use crate::db::Db as Connection;
use crate::files::{self, FileStore};
use crate::{check_unique, ctx, is_email, is_iso_date, is_phone, is_url, label, lookups, new_id, now, numbering, params, META};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

/// How an import behaves.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Unknown fields (and records of unknown entities) are dropped with a
    /// warning instead of failing the import.
    pub lenient: bool,
    /// A record whose id already exists is replaced (upsert by id) instead of
    /// failing the import.
    pub replace: bool,
    /// Check everything and report what would happen, then write nothing.
    pub dry_run: bool,
    /// Report `ref` values that point at no record (they are kept as given).
    pub check_refs: bool,
}

/// What an import did (or, on a dry run, would do).
#[derive(Debug, Default)]
pub struct Report {
    /// New records, per entity.
    pub created: BTreeMap<String, usize>,
    /// Records that replaced one with the same id (`replace`), per entity.
    pub replaced: BTreeMap<String, usize>,
    /// Files copied into the file store.
    pub files: usize,
    /// Numbering series raised: (entity, field, series, last number now given).
    pub sequences: Vec<(String, String, String, i64)>,
    /// Things dropped or worth knowing; none of them stopped the import.
    pub warnings: Vec<String>,
    /// `ref` values that point at no record (only with `check_refs`).
    pub dangling: Vec<String>,
    /// Kept document versions added (`documents`), per entity.
    pub documents: BTreeMap<String, usize>,
    /// Records changed by a merge line (`"merge": true`), per entity.
    pub merged: BTreeMap<String, usize>,
}

impl Report {
    pub fn records(&self) -> usize {
        self.created.values().sum::<usize>() + self.replaced.values().sum::<usize>() + self.merged.values().sum::<usize>()
    }
}

/// A file to copy in: where it is (relative to the files folder), and what to call it.
#[derive(Debug, Clone)]
pub struct FileSpec {
    pub path: String,
    pub name: String,
    pub mime: String,
}

/// One record to import, checked against the contract and normalised as it
/// will be stored (timestamps and datetimes in UTC).
#[derive(Debug)]
pub struct Item {
    /// Where the record came from, for messages: `line 3`, `Customer row 7`.
    pub at: String,
    pub ent: String,
    pub id: String,
    pub created: String,
    pub updated: String,
    pub version: i64,
    pub data: Map<String, Value>,
    /// (field, files, multiple)
    pub files: Vec<(String, Vec<FileSpec>, bool)>,
    /// Documents already issued in the old system, kept as final (`documents`).
    pub docs: Vec<DocSpec>,
    /// A merge line: only the fields in `data` are set on a record that exists.
    pub merge: bool,
}

/// One kept version of a document to bring in with a record:
/// `"documents": {"quotation": {"final": true, "file": "q/1.pdf"}}`.
#[derive(Debug, Clone)]
pub struct DocSpec {
    pub doc: String,
    pub from: DocFrom,
    pub version: Option<i64>,
    pub kept_at: Option<String>,
    pub kept_by: Option<String>,
    pub filename: Option<String>,
    pub data: Option<Value>,
    pub hidden: Option<Value>,
    pub assets: Option<Value>,
    pub template: Option<crate::documents::TemplateRef>,
}

/// Where a kept document's bytes come from.
#[derive(Debug, Clone, PartialEq)]
pub enum DocFrom {
    /// Nothing archived: drawn from the record at import, then kept.
    Render,
    /// A PDF (or HTML) file under the files folder.
    File(String),
    /// The file a `file` field of the same line holds.
    Field(String),
    /// What `keelson export` writes: the HTML and/or the PDF of the version.
    Parts { html: Option<String>, pdf: Option<String> },
}

/// A kept document's HTML and PDF, either or both.
type HtmlPdf = (Option<Vec<u8>>, Option<Vec<u8>>);

const DOC_KEYS: [&str; 13] = ["final", "file", "field", "html", "pdf", "version", "kept_at", "kept_by", "filename", "data", "hidden", "assets", "template"];

/// A record to import, as a JSON object in the import format, and where it
/// came from (used in messages).
pub struct Input {
    pub at: String,
    pub record: Value,
}

/// At most this many errors are listed; the rest are counted.
const MAX_ERRORS: usize = 100;

const TOP_KEYS: [&str; 8] = ["entity", "id", "created_at", "updated_at", "version", "data", "documents", "merge"];

/// Import `text` (JSON Lines) into the database. `read_file` gives the bytes
/// of a file named in a `file` field (a path relative to the files folder;
/// the caller decides where that is). Returns what was done, or every problem
/// found, in which case nothing was written.
pub fn run(db: &Connection, contract: &Value, store: Option<&dyn FileStore>, read_file: &dyn Fn(&str) -> Result<Vec<u8>, String>, text: &str, opts: &Options) -> Result<Report, Vec<String>> {
    let (inputs, errors) = parse_lines(text);
    run_inputs(db, contract, store, read_file, inputs, errors, opts)
}

/// The lines of a JSON Lines text as records (empty lines skipped), and the
/// lines that are not JSON.
pub fn parse_lines(text: &str) -> (Vec<Input>, Vec<String>) {
    let mut inputs = vec![];
    let mut errors = vec![];
    for (i, raw) in text.lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let at = format!("line {}", i + 1);
        match serde_json::from_str::<Value>(raw) {
            Ok(v) => inputs.push(Input { at, record: v }),
            Err(e) => errors.push(format!("{}: not valid JSON: {}", at, e)),
        }
    }
    (inputs, errors)
}

/// Import records that are already JSON values (one per [`Input`]): the same
/// checks, the same single transaction and the same report as [`run`].
/// `errors` are problems the caller already found; with any, nothing is written.
pub fn run_inputs(db: &Connection, contract: &Value, store: Option<&dyn FileStore>, read_file: &dyn Fn(&str) -> Result<Vec<u8>, String>, inputs: Vec<Input>, mut errors: Vec<String>, opts: &Options) -> Result<Report, Vec<String>> {
    if contract.get("entities").and_then(|e| e.as_object()).is_none() {
        return Err(vec!["there is no contract with entities to import into".to_string()]);
    }
    if !db.transactional() {
        return Err(vec!["this database cannot undo a failed import, so importing into it is not supported".to_string()]);
    }
    // what is worked out (a document drawn at import, `today()`) is in the app's time zone
    if keelson_engine::clock().is_none() {
        crate::set_clock(contract);
    }
    let mut report = Report::default();
    let mut items: Vec<Item> = vec![];
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for input in inputs {
        match check_record(contract, &input.at, &input.record, opts, &mut report.warnings) {
            Ok(Some(item)) => {
                // a connector entity's records come from its connector alone (connectors.rs)
                if let Some(c) = contract.pointer(&format!("/entities/{}", item.ent)).and_then(crate::connectors::source_of) {
                    errors.push(format!("{}: {} records come from the connector `{}`; they cannot be imported", item.at, item.ent, c));
                    continue;
                }
                if !seen.insert((item.ent.clone(), item.id.clone())) {
                    errors.push(format!("{}: {} `{}` appears more than once in the import", item.at, item.ent, item.id));
                    continue;
                }
                items.push(item);
            }
            Ok(None) => {}
            Err(mut e) => errors.append(&mut e),
        }
    }
    if items.iter().any(|it| !it.files.is_empty()) && store.is_none() {
        errors.push("the file holds file fields, but this server has no file storage set up".to_string());
    }
    if !errors.is_empty() {
        return Err(cap(errors));
    }

    // Bytes put in the store, removed again if the import does not commit.
    let mut stored: Vec<String> = vec![];
    let done = db.transaction(|| -> Result<(), Abort> {
        let as_errors = |e: crate::ApiErr| Abort::Errors(vec![e.2]);
        crate::documents::lock_template_writes(db, contract).map_err(as_errors)?;
        let loader = crate::lookups::Loader::new(db, contract);
        let before = crate::documents::templates_before_write(&loader, None).map_err(as_errors)?;
        let mut errors: Vec<String> = vec![];
        let mut finals: Vec<Map<String, Value>> = Vec::with_capacity(items.len());
        let (actor, _) = ctx();
        for it in &items {
            let at = |msg: String| format!("{}: {}", it.at, msg);
            let existing: Option<(i64, String)> = db
                .query_row(&format!("SELECT version, data FROM \"{}\" WHERE id = ?1", it.ent), params![it.id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map(Some)
                .or_else(|e| if e.no_rows { Ok(None) } else { Err(e) })
                .map_err(sql)?;
            if it.merge && existing.is_none() {
                errors.push(at(format!("merge: there is no {} `{}` to change (a merge line changes a record that is there; without \"merge\" the line adds it)", it.ent, it.id)));
                finals.push(Map::new());
                continue;
            }
            if existing.is_some() && !opts.replace && !it.merge {
                errors.push(at(format!("{} `{}` already exists (use --replace to overwrite it, or \"merge\": true to change only the fields given)", it.ent, it.id)));
                finals.push(Map::new());
                continue;
            }
            let mut data = if it.merge {
                // the record as it is, with the given fields set over it
                let mut d: Map<String, Value> = existing.as_ref().and_then(|(_, d)| serde_json::from_str(d).ok()).unwrap_or_default();
                for (k, v) in &it.data {
                    d.insert(k.clone(), v.clone());
                }
                d
            } else {
                it.data.clone()
            };
            if it.merge {
                // only the file fields the line gives (new files, or null to empty them) let go of what they held
                let is_file = |f: &str| contract.pointer(&format!("/entities/{}/fields/{}/type", it.ent, f)).and_then(|t| t.as_str()) == Some("file");
                let emptied = it.data.iter().filter(|(k, v)| v.is_null() && is_file(k)).map(|(k, _)| k);
                for field in it.files.iter().map(|(f, _, _)| f).chain(emptied) {
                    files::detach_field(db, &it.ent, &it.id, field);
                }
            } else if existing.is_some() {
                // the files of the record being replaced are let go; the import brings its own
                files::detach_record(db, &it.ent, &it.id);
            }
            for (field, specs, multiple) in &it.files {
                let mut metas = vec![];
                for spec in specs {
                    let bytes = match read_file(&spec.path) {
                        Ok(b) => b,
                        Err(e) => {
                            errors.push(at(format!("{}: cannot read file `{}`: {}", field, spec.path, e)));
                            continue;
                        }
                    };
                    let sha: String = Sha256::digest(&bytes).iter().map(|b| format!("{:02x}", b)).collect();
                    // a replaced record that brings back the very file it had (same field, name and
                    // content) keeps it, so importing the same export twice stores nothing twice
                    let kept: Option<String> = if existing.is_some() && !opts.dry_run {
                        db.query_row(
                            "SELECT id FROM _files WHERE entity = ?1 AND record_id = ?2 AND field = ?3 AND name = ?4 AND sha256 = ?5 AND detached_at IS NOT NULL ORDER BY created_at DESC, id LIMIT 1",
                            params![it.ent, it.id, field, spec.name, sha],
                            |r| r.get(0),
                        )
                        .ok()
                    } else {
                        None
                    };
                    let fid = if let Some(fid) = kept {
                        db.execute("UPDATE _files SET detached_at = NULL, mime = ?1 WHERE id = ?2", params![spec.mime, fid]).map_err(sql)?;
                        fid
                    } else {
                        let fid = new_id();
                        if !opts.dry_run {
                            if let Some(s) = store {
                                s.put(&fid, &bytes).map_err(|e| Abort::Errors(vec![at(format!("{}: could not store file `{}`: {}", field, spec.path, e))]))?;
                                stored.push(fid.clone());
                            }
                        }
                        db.execute(
                            "INSERT INTO _files (id, name, mime, size, sha256, uploaded_by, created_at, entity, record_id, field) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                            params![fid, spec.name, spec.mime, bytes.len(), sha, actor, it.created, it.ent, it.id, field],
                        )
                        .map_err(sql)?;
                        fid
                    };
                    metas.push(json!({"id": fid, "name": spec.name, "mime": spec.mime, "size": bytes.len()}));
                    report.files += 1;
                }
                let v = if *multiple { Value::Array(metas) } else { metas.into_iter().next().unwrap_or(Value::Null) };
                data.insert(field.clone(), v);
            }
            let body = Value::Object(data.clone()).to_string();
            if let (true, Some((version, _))) = (it.merge, &existing) {
                db.execute(&format!("UPDATE \"{}\" SET data = ?1, version = ?2, updated_at = ?3 WHERE id = ?4", it.ent), params![body, version + 1, it.updated, it.id]).map_err(sql)?;
                *report.merged.entry(it.ent.clone()).or_default() += 1;
            } else if existing.is_some() {
                db.execute(
                    &format!("UPDATE \"{}\" SET data = ?1, version = ?2, created_at = ?3, updated_at = ?4 WHERE id = ?5", it.ent),
                    params![body, it.version, it.created, it.updated, it.id],
                )
                .map_err(sql)?;
                *report.replaced.entry(it.ent.clone()).or_default() += 1;
            } else {
                db.execute(
                    &format!("INSERT INTO \"{}\" (id, data, version, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)", it.ent),
                    params![it.id, body, it.version, it.created, it.updated],
                )
                .map_err(sql)?;
                *report.created.entry(it.ent.clone()).or_default() += 1;
            }
            let (actor, surface) = ctx();
            let action = if it.merge {
                let mut set: Vec<&str> = it.data.keys().map(|k| k.as_str()).chain(it.files.iter().map(|(f, _, _)| f.as_str())).collect();
                set.sort_unstable();
                set.dedup();
                if set.is_empty() {
                    "import merge".to_string()
                } else {
                    format!("import merge: {}", set.join(", "))
                }
            } else {
                "import".to_string()
            };
            db.execute(
                "INSERT INTO _audit (entity, record_id, action, at, actor, surface) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![it.ent, it.id, action, now(), actor, surface],
            )
            .map_err(sql)?;
            finals.push(data);
        }
        if !errors.is_empty() {
            return Err(Abort::Errors(errors));
        }
        // with every record in: no unique value (a number above all) twice
        for (it, data) in items.iter().zip(&finals) {
            let edef = &contract["entities"][&it.ent];
            if let Err(e) = check_unique(db, &it.ent, edef, data, Some(&it.id)) {
                errors.push(format!("{}: {} `{}`: {}", it.at, it.ent, it.id, e.2));
            }
        }
        if !errors.is_empty() {
            return Err(Abort::Errors(errors));
        }
        // Check and render against the totals over the imported rows.
        let loaded: std::collections::BTreeSet<&str> = items.iter().map(|it| it.ent.as_str()).collect();
        crate::stored_rollups::rebuild_over(db, contract, &loaded.into_iter().collect::<Vec<_>>()).map_err(sql)?;
        let loader = crate::lookups::Loader::new(db, contract);
        crate::documents::check_template_write(&loader, &before, None, |ent, id| seen.contains(&(ent.into(), id.into()))).map_err(as_errors)?;
        // documents already issued in the old system: kept now, with every record (and line) in
        let errors = keep_documents(db, contract, store, read_file, &items, opts, &mut report, &mut stored);
        if !errors.is_empty() {
            return Err(Abort::Errors(errors));
        }
        raise_series(db, contract, &items, &finals, &mut report).map_err(sql)?;
        if opts.check_refs {
            report.dangling = dangling(db, contract, &items, &finals);
        }
        if opts.dry_run {
            return Err(Abort::DryRun);
        }
        Ok(())
    });
    let outcome = match done {
        Err(e) => Err(vec![format!("database: {}", e)]),
        Ok(Ok(())) | Ok(Err(Abort::DryRun)) => Ok(()),
        Ok(Err(Abort::Errors(e))) => Err(cap(e)),
    };
    match outcome {
        Ok(()) => Ok(report),
        Err(e) => {
            if let Some(s) = store {
                for id in &stored {
                    let _ = s.delete(id);
                }
            }
            Err(e)
        }
    }
}

/// Why the import's transaction is undone.
enum Abort {
    Errors(Vec<String>),
    /// Nothing wrong: a dry run, which never keeps what it wrote.
    DryRun,
}

fn sql(e: crate::db::DbErr) -> Abort {
    Abort::Errors(vec![format!("database: {}", e)])
}

fn cap(mut errors: Vec<String>) -> Vec<String> {
    if errors.len() > MAX_ERRORS {
        let more = errors.len() - MAX_ERRORS;
        errors.truncate(MAX_ERRORS);
        errors.push(format!("... and {} more", more));
    }
    errors
}

/// One record: checked and normalised, `None` for a record skipped
/// (`lenient`), or what is wrong with it. `at` says where it came from.
pub fn check_record(contract: &Value, at_: &str, raw: &Value, opts: &Options, warnings: &mut Vec<String>) -> Result<Option<Item>, Vec<String>> {
    let at = |msg: String| format!("{}: {}", at_, msg);
    let obj = match raw {
        Value::Object(o) => o,
        _ => return Err(vec![at("must be a JSON object".to_string())]),
    };
    let mut errs = vec![];
    for k in obj.keys().filter(|k| !TOP_KEYS.contains(&k.as_str())) {
        if opts.lenient {
            warnings.push(at(format!("`{}` is not part of a record line; ignored", k)));
        } else {
            errs.push(at(format!("`{}` is not part of a record line (use {})", k, TOP_KEYS.join(", "))));
        }
    }
    let ent = match obj.get("entity").and_then(|e| e.as_str()) {
        Some(e) => e.to_string(),
        None => return Err(vec![at("`entity` is missing".to_string())]),
    };
    let Some(edef) = contract.get("entities").and_then(|e| e.get(&ent)) else {
        if opts.lenient {
            warnings.push(at(format!("unknown entity `{}`; record skipped", ent)));
            return Ok(None);
        }
        return Err(vec![at(format!("unknown entity `{}`", ent))]);
    };
    let id = match obj.get("id") {
        None | Some(Value::Null) => new_id(),
        Some(Value::String(s)) if valid_id(s) => s.clone(),
        Some(v) => {
            errs.push(at(format!("`id` must be text of 1 to 128 characters with no spaces, not {}", v)));
            String::new()
        }
    };
    let merge = match obj.get("merge") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(v) => {
            errs.push(at(format!("`merge` must be true or false, not {}", v)));
            false
        }
    };
    if merge {
        if obj.get("id").map(|v| v.is_null()).unwrap_or(true) {
            errs.push(at("a merge line names the record it changes: give its `id`".to_string()));
        }
        for k in ["created_at", "version"] {
            if obj.get(k).map(|v| !v.is_null()).unwrap_or(false) {
                errs.push(at(format!("a merge line keeps the record's `{}`; leave it out", k)));
            }
        }
    }
    let now = now();
    let mut stamp = |k: &str| match obj.get(k) {
        None | Some(Value::Null) => now.clone(),
        Some(Value::String(s)) => timestamp(s).unwrap_or_else(|| {
            errs.push(at(format!("`{}` must be a date and time with a time zone, such as 2026-03-01T09:30:00Z, not `{}`", k, s)));
            String::new()
        }),
        Some(v) => {
            errs.push(at(format!("`{}` must be text, not {}", k, v)));
            String::new()
        }
    };
    let created = stamp("created_at");
    let updated = stamp("updated_at");
    let version = match obj.get("version") {
        None | Some(Value::Null) => 1,
        Some(v) => match v.as_i64().filter(|n| *n >= 1) {
            Some(n) => n,
            None => {
                errs.push(at(format!("`version` must be a whole number of 1 or more, not {}", v)));
                1
            }
        },
    };
    let input = match obj.get("data") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(v) => {
            errs.push(at(format!("`data` must be an object, not {}", v)));
            Map::new()
        }
    };
    let empty = Map::new();
    let fields = edef.get("fields").and_then(|f| f.as_object()).unwrap_or(&empty);
    let mut data = Map::new();
    let mut file_specs = vec![];
    for (k, v) in input {
        if META.contains(&k.as_str()) {
            continue;
        }
        let Some(fdef) = fields.get(&k) else {
            if edef.get("computed").and_then(|c| c.get(&k)).is_some() {
                warnings.push(at(format!("{}.{} is computed, so the value given is ignored", ent, k)));
            } else if opts.lenient {
                warnings.push(at(format!("unknown field {}.{}; dropped", ent, k)));
            } else {
                errs.push(at(format!("unknown field {}.{}", ent, k)));
            }
            continue;
        };
        if v.is_null() {
            data.insert(k, v);
            continue;
        }
        if fdef.get("type").and_then(|t| t.as_str()) == Some("file") {
            let multiple = fdef.get("multiple").and_then(|m| m.as_bool()).unwrap_or(false);
            match file_value(fdef, &v, multiple) {
                Ok(specs) => {
                    for s in &specs {
                        if !files::accepted(fdef.get("accept"), &s.name, &s.mime) {
                            warnings.push(at(format!("{}.{}: {} is not a type the field accepts; imported anyway", ent, k, s.name)));
                        }
                    }
                    file_specs.push((k, specs, multiple));
                }
                Err(e) => errs.push(at(format!("{}.{}: {}", ent, k, e))),
            }
            continue;
        }
        match check_value(&k, fdef, v) {
            Ok(v) => {
                data.insert(k, v);
            }
            Err(e) => errs.push(at(format!("{}.{}: {}", ent, k, e))),
        }
    }
    // the lifecycle field: as given; when not given, where every record starts (a merge line keeps it)
    if let Some(lc) = edef.get("lifecycle").filter(|l| l.is_object()) {
        let lf = lc.get("field").and_then(|f| f.as_str()).unwrap_or("");
        if !lf.is_empty() && !data.contains_key(lf) && !merge {
            if let Some(init) = lc.get("initial").filter(|v| !v.is_null()) {
                data.insert(lf.to_string(), init.clone());
            }
        }
        if let (Some(states), Some(v)) = (lc.get("states").and_then(|s| s.as_array()), data.get(lf).filter(|v| !v.is_null())) {
            if !states.contains(v) {
                errs.push(at(format!("{}.{}: {} is not a state of the lifecycle", ent, lf, v)));
            }
        }
    }
    let docs = match obj.get("documents") {
        None | Some(Value::Null) => vec![],
        Some(d) => doc_specs(&ent, edef, d, &file_specs, opts, &mut |m| warnings.push(at(m)), &mut |m| errs.push(at(m))),
    };
    if !errs.is_empty() {
        return Err(errs);
    }
    Ok(Some(Item { at: at_.to_string(), ent, id, created, updated, version, data, files: file_specs, docs, merge }))
}

/// The `documents` of a line: `{"<document>": {...}}` or, for several kept
/// versions (what an export writes), `{"<document>": [{...}, ...]}`, oldest
/// first. Each names at most one source: `file` (a PDF or HTML file under the
/// files folder), `field` (the file a `file` field of this line holds), or
/// `html` and/or `pdf` (an export's version); with none, the document is drawn
/// from the record at import. `"final": false` keeps nothing.
fn doc_specs(ent: &str, edef: &Value, v: &Value, files: &[(String, Vec<FileSpec>, bool)], opts: &Options, warn: &mut dyn FnMut(String), err: &mut dyn FnMut(String)) -> Vec<DocSpec> {
    let mut out = vec![];
    let Some(m) = v.as_object() else {
        err(format!("`documents` must be an object such as {{\"quotation\": {{\"final\": true, \"file\": \"q/1.pdf\"}}}}, not {}", v));
        return out;
    };
    let docs = crate::documents::defs(edef);
    for (name, entry) in m {
        let at = format!("documents.{}", name);
        let Some(ddef) = docs.get(name) else {
            let msg = format!("{}: {} has no document `{}`{}", at, ent, name, if docs.is_empty() { String::new() } else { format!(" (it has: {})", docs.keys().cloned().collect::<Vec<_>>().join(", ")) });
            if opts.lenient {
                warn(format!("{}; ignored", msg));
            } else {
                err(msg);
            }
            continue;
        };
        if ddef.get("freeze_on").is_none() {
            err(format!("{}: `{}` has no `freeze_on`, so it is never kept; it is always drawn from the record as it is", at, name));
            continue;
        }
        let list: Vec<&Value> = match entry {
            Value::Array(a) => a.iter().collect(),
            one => vec![one],
        };
        for (i, e) in list.into_iter().enumerate() {
            let at = if matches!(entry, Value::Array(_)) { format!("{}[{}]", at, i) } else { at.clone() };
            let Some(o) = e.as_object() else {
                err(format!("{}: must be an object such as {{\"final\": true, \"file\": \"q/1.pdf\"}}, not {}", at, e));
                continue;
            };
            for k in o.keys().filter(|k| !DOC_KEYS.contains(&k.as_str())) {
                err(format!("{}: `{}` is not part of a kept document (use {})", at, k, DOC_KEYS.join(", ")));
            }
            match o.get("final") {
                None | Some(Value::Bool(true)) => {}
                Some(Value::Bool(false)) => continue,
                Some(other) => {
                    err(format!("{}.final: must be true or false, not {}", at, other));
                    continue;
                }
            }
            let text = |k: &str, err: &mut dyn FnMut(String)| -> Option<String> {
                match o.get(k) {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(other) => {
                        err(format!("{}.{}: must be text, not {}", at, k, other));
                        None
                    }
                }
            };
            let path = |k: &str, err: &mut dyn FnMut(String)| -> Option<String> {
                let p = text(k, err)?;
                if !safe_path(&p) {
                    err(format!("{}.{}: `{}` must be a path inside the files folder: relative, with no `..`", at, k, p));
                    return None;
                }
                Some(p)
            };
            let (file, field, html, pdf) = (path("file", err), text("field", err), path("html", err), path("pdf", err));
            let from = match (file, field, html.is_some() || pdf.is_some()) {
                (None, None, false) => DocFrom::Render,
                (Some(f), None, false) => DocFrom::File(f),
                (None, Some(f), false) => {
                    let is_file = edef.pointer(&format!("/fields/{}/type", f)).and_then(|t| t.as_str()) == Some("file");
                    if !is_file {
                        err(format!("{}.field: `{}` is not a file field of {}", at, f, ent));
                        continue;
                    }
                    match files.iter().find(|(n, _, _)| *n == f).map(|(_, s, _)| s.len()) {
                        Some(1) => {}
                        Some(n) if n > 1 => {
                            err(format!("{}.field: {} holds {} files; name the one to keep with `file`", at, f, n));
                            continue;
                        }
                        _ => {
                            err(format!("{}.field: this line gives no file in {} (leave `field` out to draw the document from the record)", at, f));
                            continue;
                        }
                    }
                    DocFrom::Field(f)
                }
                (None, None, true) => DocFrom::Parts { html, pdf },
                _ => {
                    err(format!("{}: give one of `file`, `field`, or `html`/`pdf` (none: the document is drawn from the record)", at));
                    continue;
                }
            };
            let version = match o.get("version") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_i64().filter(|n| *n >= 1) {
                    Some(n) => Some(n),
                    None => {
                        err(format!("{}.version: must be a whole number of 1 or more, not {}", at, v));
                        None
                    }
                },
            };
            let kept_at = match text("kept_at", err) {
                Some(s) => match timestamp(&s) {
                    Some(t) => Some(t),
                    None => {
                        err(format!("{}.kept_at: must be a date and time with a time zone, such as 2026-03-01T09:30:00Z, not `{}`", at, s));
                        None
                    }
                },
                None => None,
            };
            let obj_of = |k: &str, err: &mut dyn FnMut(String)| -> Option<Value> {
                match o.get(k) {
                    None | Some(Value::Null) => None,
                    Some(v @ Value::Object(_)) => Some(v.clone()),
                    Some(other) => {
                        err(format!("{}.{}: must be an object, not {}", at, k, other));
                        None
                    }
                }
            };
            let (data, hidden, assets) = (obj_of("data", err), obj_of("hidden", err), obj_of("assets", err));
            if hidden.is_some() && data.is_none() {
                err(format!("{}.hidden: goes with `data` (what the kept copy shows and what it leaves out are kept together)", at));
            }
            let template = o.get("template").and_then(|v| {
                if !matches!(from, DocFrom::Render) {
                    if let Some(t) = crate::documents::TemplateRef::from_json(v) {
                        return Some(t);
                    }
                }
                err(format!("{}.template: give entity, id and a positive version of the template for archived bytes", at));
                None
            });
            out.push(DocSpec { doc: name.clone(), from, version, kept_at, kept_by: text("kept_by", err), filename: text("filename", err).map(|f| files::clean_name(&f)), data, hidden, assets, template });
        }
    }
    out
}

/// A kept document's bytes from a file: a PDF (by its first bytes) or HTML
/// (by its name), as (html, pdf).
fn doc_bytes(path: &str, bytes: Vec<u8>) -> Result<HtmlPdf, String> {
    if bytes.starts_with(b"%PDF-") {
        return Ok((None, Some(bytes)));
    }
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        if std::str::from_utf8(&bytes).is_err() {
            return Err(format!("`{}` is not UTF-8 text", path));
        }
        return Ok((Some(bytes), None));
    }
    Err(format!("`{}` is neither a PDF nor an .html file", path))
}

/// Keeps the documents the import's records bring (`documents`), once every
/// record is in, so a document drawn now sees its lines.
#[allow(clippy::too_many_arguments)]
fn keep_documents(db: &Connection, contract: &Value, store: Option<&dyn FileStore>, read_file: &dyn Fn(&str) -> Result<Vec<u8>, String>, items: &[Item], opts: &Options, report: &mut Report, stored: &mut Vec<String>) -> Vec<String> {
    let mut errors = vec![];
    let (actor, _) = ctx();
    for it in items {
        for d in &it.docs {
            let at = |m: String| format!("{}: {} `{}` document {}: {}", it.at, it.ent, it.id, d.doc, m);
            let read = |p: &str| read_file(p).map_err(|e| format!("cannot read `{}`: {}", p, e));
            let bytes = match &d.from {
                DocFrom::Render => Ok((None, None)),
                DocFrom::File(p) => read(p).and_then(|b| doc_bytes(p, b)),
                DocFrom::Field(f) => match it.files.iter().find(|(n, _, _)| n == f).and_then(|(_, s, _)| s.first()) {
                    Some(spec) => read(&spec.path).and_then(|b| doc_bytes(&spec.name, b)),
                    None => Err(format!("{} holds no file", f)),
                },
                DocFrom::Parts { html, pdf } => (|| {
                    let h = match html {
                        Some(p) => Some(read(p)?),
                        None => None,
                    };
                    if let Some(b) = &h {
                        if std::str::from_utf8(b).is_err() {
                            return Err(format!("`{}` is not UTF-8 text", html.as_deref().unwrap_or("")));
                        }
                    }
                    let p = match pdf {
                        Some(p) => Some(read(p)?),
                        None => None,
                    };
                    Ok((h, p))
                })(),
            };
            let (html, pdf) = match bytes {
                Ok(b) => b,
                Err(e) => {
                    errors.push(at(e));
                    continue;
                }
            };
            let k = crate::documents::Import {
                doc: d.doc.clone(),
                version: d.version,
                html,
                pdf,
                kept_at: d.kept_at.clone().unwrap_or_else(|| it.updated.clone()),
                kept_by: d.kept_by.clone().unwrap_or_else(|| actor.clone()),
                filename: d.filename.clone(),
                data: d.data.clone(),
                hidden: d.hidden.clone(),
                assets: d.assets.clone(),
                template: d.template.clone(),
            };
            match crate::documents::keep_import(db, contract, store, &it.ent, &it.id, k, opts.dry_run, stored) {
                Ok(crate::documents::Imported::Added(_)) => *report.documents.entry(it.ent.clone()).or_default() += 1,
                Ok(crate::documents::Imported::Already(v)) => report.warnings.push(at(format!("version {} is kept already; nothing added", v))),
                Err(e) => errors.push(at(e)),
            }
        }
    }
    errors
}

fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= 128 && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A record timestamp as Keelson writes them: UTC with milliseconds
/// (`2026-03-01T01:30:00.250Z`), from any ISO 8601 time with a zone.
fn timestamp(s: &str) -> Option<String> {
    let utc = keelson_expr::normalize_datetime(s)?; // YYYY-MM-DDTHH:MM:SSZ
    let base = utc.strip_suffix('Z')?;
    // the fraction does not depend on the zone, so it is carried over as given
    let t = s.find('T').or_else(|| s.find(' ')).unwrap_or(0);
    let frac: String = s[t..].split_once('.').map(|(_, f)| f.chars().take_while(|c| c.is_ascii_digit()).take(3).collect()).unwrap_or_default();
    Some(format!("{}.{:0<3}Z", base, frac))
}

/// A value of a field that is not a file, checked against the field's type.
/// Datetimes come back in UTC, as Keelson stores them.
fn check_value(name: &str, fdef: &Value, val: Value) -> Result<Value, String> {
    let ty = fdef.get("type").and_then(|t| t.as_str()).unwrap_or("text");
    let what = label(name, fdef);
    let ok = match ty {
        "text" | "ref" | "user" => val.is_string(),
        "number" | "money" => val.is_number(),
        "bool" => val.is_boolean(),
        "date" => val.as_str().map(is_iso_date).unwrap_or(false),
        "email" => val.as_str().map(|s| is_email(s.trim())).unwrap_or(false),
        "phone" => val.as_str().map(|s| is_phone(s.trim())).unwrap_or(false),
        "url" => val.as_str().map(|s| is_url(s.trim())).unwrap_or(false),
        "enum" => fdef.get("values").and_then(|v| v.as_array()).map(|a| a.contains(&val)).unwrap_or(false),
        "datetime" => {
            return val.as_str().and_then(keelson_expr::normalize_datetime).map(Value::String).ok_or_else(|| format!("{} must be a date and time with a time zone, not {}", what, val));
        }
        _ => true,
    };
    if ok {
        return Ok(val);
    }
    let expected = match ty {
        "text" => "text".to_string(),
        "ref" => "the id of a record, as text".to_string(),
        "user" => "a user name, as text".to_string(),
        "number" | "money" => "a number".to_string(),
        "bool" => "true or false".to_string(),
        "date" => "a date written as YYYY-MM-DD".to_string(),
        "email" => "an email address".to_string(),
        "phone" => "a phone number".to_string(),
        "url" => "a web address starting with http:// or https://".to_string(),
        "enum" => {
            let allowed: Vec<String> = fdef.get("values").and_then(|v| v.as_array()).map(|a| a.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect()).unwrap_or_default();
            format!("one of: {}", allowed.join(", "))
        }
        other => other.to_string(),
    };
    Err(format!("{} must be {}, not {}", what, expected, val))
}

/// `{"file": "<path>", "name": ..., "content_type": ...}`, or a list of them
/// for a field that holds several files.
fn file_value(fdef: &Value, v: &Value, multiple: bool) -> Result<Vec<FileSpec>, String> {
    let _ = fdef;
    let one = |x: &Value| -> Result<FileSpec, String> {
        let path = x.get("file").and_then(|f| f.as_str()).ok_or_else(|| format!("a file is written as {{\"file\": \"<path under --files-dir>\", \"name\": ..., \"content_type\": ...}}, not {}", x))?;
        if !safe_path(path) {
            return Err(format!("`{}` must be a path inside the files folder: relative, with no `..`", path));
        }
        let name = files::clean_name(x.get("name").and_then(|n| n.as_str()).unwrap_or(path));
        let mime = match x.get("content_type").and_then(|n| n.as_str()) {
            Some(m) => files::clean_mime(m),
            None => guess_mime(&name).to_string(),
        };
        Ok(FileSpec { path: path.to_string(), name, mime })
    };
    match v {
        Value::Array(a) if multiple => a.iter().map(one).collect(),
        Value::Array(_) => Err("this field holds one file, not a list".to_string()),
        x => one(x).map(|s| vec![s]),
    }
}

/// A path that stays inside the folder it is read from.
pub fn safe_path(p: &str) -> bool {
    !p.is_empty()
        && !p.starts_with('/')
        && !p.starts_with('\\')
        && !p.contains(':')
        && !p.contains('\0')
        && p.split(['/', '\\']).all(|seg| seg != "..")
}

fn guess_mime(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" => "text/plain",
        "csv" => "text/csv",
        _ => "application/octet-stream",
    }
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// Each numbering series goes up to the highest imported number in it, so
/// the next record gets the number after. Values that do not follow the
/// field's pattern are left alone, and a series is never lowered.
fn raise_series(db: &Connection, contract: &Value, items: &[Item], finals: &[Map<String, Value>], report: &mut Report) -> Result<(), crate::db::DbErr> {
    let loader = lookups::Loader::new(db, contract);
    let mut best: BTreeMap<(String, String, String), i64> = BTreeMap::new();
    for (it, data) in items.iter().zip(finals) {
        let edef = &contract["entities"][&it.ent];
        let Some(fields) = edef.get("fields").and_then(|f| f.as_object()) else { continue };
        let rec = Value::Object(data.clone());
        // a computed part (`{letter}`): the record worked out, once, only if a pattern needs it
        let worked = std::cell::OnceCell::new();
        for (fname, fdef) in fields.iter().filter(|(_, d)| numbering::is_numbered(d)) {
            let Some(value) = data.get(fname).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else { continue };
            let Some(pattern) = fdef.pointer("/numbering/pattern").and_then(|p| p.as_str()) else { continue };
            let part = |f: &str| -> Option<String> {
                if f.contains('.') {
                    let path: Vec<String> = f.split('.').map(String::from).collect();
                    text_of(&loader.value(edef, &rec, &path))
                } else if edef.pointer(&format!("/computed/{}", f)).is_some() {
                    let w = worked.get_or_init(|| {
                        let mut w = rec.clone();
                        crate::work_out(&loader, &it.ent, edef, Some(&it.id), &mut w);
                        w
                    });
                    w.get(f).and_then(text_of)
                } else {
                    data.get(f).and_then(text_of)
                }
            };
            if let Some((series, n)) = numbering::locate(pattern, value, &part) {
                let e = best.entry((it.ent.clone(), fname.clone(), series)).or_insert(0);
                *e = (*e).max(n);
            }
        }
    }
    for ((ent, field, series), n) in best {
        let last: Option<i64> = db
            .query_row("SELECT last FROM _sequences WHERE entity = ?1 AND field = ?2 AND series = ?3", params![ent, field, series], |r| r.get(0))
            .map(Some)
            .or_else(|e| if e.no_rows { Ok(None) } else { Err(e) })?;
        if last.map(|l| n > l).unwrap_or(true) {
            db.execute(
                "INSERT INTO _sequences (entity, field, series, last) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (entity, field, series) DO UPDATE SET last = ?4",
                params![ent, field, series, n],
            )?;
            report.sequences.push((ent, field, series, n));
        }
    }
    Ok(())
}

/// `ref` values of the imported records that point at no record.
fn dangling(db: &Connection, contract: &Value, items: &[Item], finals: &[Map<String, Value>]) -> Vec<String> {
    let mut out = vec![];
    let mut found: HashSet<(String, String)> = HashSet::new();
    for (it, data) in items.iter().zip(finals) {
        let edef = &contract["entities"][&it.ent];
        for (fname, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
            if fdef.get("type").and_then(|t| t.as_str()) != Some("ref") {
                continue;
            }
            let Some(target_id) = data.get(fname).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else { continue };
            let target = fdef.get("entity").and_then(|e| e.as_str()).unwrap_or("");
            let key = (target.to_string(), target_id.to_string());
            if found.contains(&key) {
                continue;
            }
            let there = db.query_row(&format!("SELECT 1 FROM \"{}\" WHERE id = ?1", target), params![target_id], |_| Ok(())).is_ok();
            if there {
                found.insert(key);
            } else {
                out.push(format!("{}: {} `{}`: {} = `{}` is not the id of any {}", it.at, it.ent, it.id, fname, target_id, target));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_kept_in_utc_with_milliseconds() {
        assert_eq!(timestamp("2026-03-01T09:30:00+08:00").as_deref(), Some("2026-03-01T01:30:00.000Z"));
        assert_eq!(timestamp("2026-03-01T01:30:00.25Z").as_deref(), Some("2026-03-01T01:30:00.250Z"));
        assert_eq!(timestamp("2026-03-01T01:30:00.123456+00:00").as_deref(), Some("2026-03-01T01:30:00.123Z"));
        assert_eq!(timestamp("2026-03-01"), None);
        assert_eq!(timestamp("yesterday"), None);
    }

    #[test]
    fn file_paths_stay_inside_the_folder() {
        assert!(safe_path("quotations/q1/v1/x.pdf"));
        assert!(!safe_path("../secret"));
        assert!(!safe_path("a/../../b"));
        assert!(!safe_path("/etc/passwd"));
        assert!(!safe_path("C:\\x"));
        assert!(!safe_path(""));
    }
}
