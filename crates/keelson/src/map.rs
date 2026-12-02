//! A map file (`map.yaml`, docs/migrate.md): which rows of the old system
//! become which Keelson records, field by field. It is read and checked
//! against the contract and the source before any row is read, then turns
//! source rows into records in the import format, so `keelson import --from`
//! loads them through exactly the path a JSON Lines import takes.
use crate::dec::Dec;
use crate::source::{Rows, Source, Val};
use serde_json::{json, Map as JMap, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct MapFile {
    /// Minutes east of UTC for source timestamps that carry no zone.
    pub timezone: Option<i32>,
    pub entities: Vec<EntityMap>,
    pub verify: Vec<Check>,
}

#[derive(Debug, Clone)]
pub struct EntityMap {
    pub entity: String,
    pub from: From,
    pub filter: Option<String>,
    /// Columns that hold the source key (several are joined with `:`). Empty:
    /// the table's primary key.
    pub id: Vec<String>,
    pub id_prefix: String,
    pub created: Option<String>,
    pub updated: Option<String>,
    pub version: Option<String>,
    pub fields: Vec<(String, FieldMap)>,
    pub drop: Vec<String>,
    pub skip: bool,
}

#[derive(Debug, Clone)]
pub enum From {
    Table(String),
    Sql(String),
}

#[derive(Debug, Clone)]
pub struct FieldMap {
    pub kind: Kind,
    pub path: Vec<String>,
    pub map: Option<Vec<(String, Value)>>,
    pub unmapped: Unmapped,
    pub default: Option<Value>,
    pub trim: bool,
    pub conv: Option<String>,
    pub join: Option<String>,
    pub missing: Missing,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Column(String),
    Value(Value),
    Template(Vec<Part>),
    Ref { entity: String, column: String, by: Option<String> },
    File { column: String, name: Option<String>, content_type: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Lit(String),
    Col(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Unmapped {
    Error,
    Keep,
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Missing {
    Error,
    Null,
    Keep,
}

/// A `verify:` check: a total (or count) worked out on both sides.
#[derive(Debug, Clone)]
pub struct Check {
    pub entity: String,
    pub sum: Option<String>,
    pub by: Option<String>,
    pub source_sql: Option<String>,
    pub name: String,
}

const CONVERSIONS: [&str; 4] = ["text", "epoch", "epoch_ms", "cents"];

// ---------------------------------------------------------------- reading

/// YAML to JSON with every map key as text (`1:` and `true:` included), so a
/// value map can list numbers and booleans of the source.
fn yaml_json(v: serde_yaml::Value) -> Value {
    match v {
        serde_yaml::Value::Null => Value::Null,
        serde_yaml::Value::Bool(b) => Value::Bool(b),
        serde_yaml::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                json!(i)
            } else if let Some(u) = n.as_u64() {
                json!(u)
            } else {
                json!(n.as_f64())
            }
        }
        serde_yaml::Value::String(s) => Value::String(s),
        serde_yaml::Value::Sequence(s) => Value::Array(s.into_iter().map(yaml_json).collect()),
        serde_yaml::Value::Mapping(m) => {
            let mut o = JMap::new();
            for (k, v) in m {
                let key = match yaml_json(k) {
                    Value::String(s) => s,
                    Value::Null => "null".to_string(),
                    other => other.to_string(),
                };
                o.insert(key, yaml_json(v));
            }
            Value::Object(o)
        }
        serde_yaml::Value::Tagged(t) => yaml_json(t.value),
    }
}

fn keys_only(o: &JMap<String, Value>, allowed: &[&str], at: &str, errs: &mut Vec<String>) {
    for k in o.keys() {
        if !allowed.contains(&k.as_str()) {
            errs.push(format!("{}: unknown key `{}` (allowed: {})", at, k, allowed.join(", ")));
        }
    }
}

fn text_list(v: Option<&Value>, at: &str, errs: &mut Vec<String>) -> Vec<String> {
    match v {
        None | Some(Value::Null) => vec![],
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| match x.as_str() {
                Some(s) => Some(s.to_string()),
                None => {
                    errs.push(format!("{}: {} is not a column name", at, x));
                    None
                }
            })
            .collect(),
        Some(other) => {
            errs.push(format!("{}: must be a column name or a list of them, not {}", at, other));
            vec![]
        }
    }
}

fn opt_text(o: &JMap<String, Value>, k: &str, at: &str, errs: &mut Vec<String>) -> Option<String> {
    match o.get(k) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => {
            errs.push(format!("{}.{}: must be text, not {}", at, k, other));
            None
        }
    }
}

/// `{first_name} {last_name}`; `{{` and `}}` are literal braces.
pub fn template_parts(s: &str) -> Result<Vec<Part>, String> {
    let mut parts = vec![];
    let mut lit = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                lit.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                lit.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(x) => name.push(x),
                        None => return Err(format!("`{}`: a `{{` is not closed", s)),
                    }
                }
                if name.trim().is_empty() {
                    return Err(format!("`{}`: `{{}}` names no column", s));
                }
                if !lit.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut lit)));
                }
                parts.push(Part::Col(name.trim().to_string()));
            }
            '}' => return Err(format!("`{}`: a `}}` with no `{{` (write `}}}}` for a brace)", s)),
            _ => lit.push(c),
        }
    }
    if !lit.is_empty() {
        parts.push(Part::Lit(lit));
    }
    Ok(parts)
}

fn field_map(v: &Value, at: &str, errs: &mut Vec<String>) -> Option<FieldMap> {
    let base = |kind| FieldMap { kind, path: vec![], map: None, unmapped: Unmapped::Error, default: None, trim: false, conv: None, join: None, missing: Missing::Error };
    let o = match v {
        Value::String(c) => return Some(base(Kind::Column(c.clone()))),
        Value::Object(o) => o,
        other => {
            errs.push(format!("{}: give a column name or a mapping such as {{ column: ... }}, not {}", at, other));
            return None;
        }
    };
    keys_only(o, &["column", "value", "template", "ref", "by", "file", "name", "content_type", "path", "map", "unmapped", "default", "trim", "as", "join", "missing"], at, errs);
    let kinds: Vec<&str> = ["column", "value", "template", "file"].into_iter().filter(|k| o.contains_key(*k)).collect();
    let n_before = errs.len();
    let kind = if let Some(target) = o.get("ref") {
        let Some(entity) = target.as_str() else {
            errs.push(format!("{}.ref: must name an entity", at));
            return None;
        };
        let Some(column) = opt_text(o, "column", at, errs) else {
            errs.push(format!("{}: a ref needs `column`: the column holding the other record's source key", at));
            return None;
        };
        if kinds.len() > 1 {
            errs.push(format!("{}: a ref takes `column` only, not also {}", at, kinds.join(", ")));
        }
        Kind::Ref { entity: entity.to_string(), column, by: opt_text(o, "by", at, errs) }
    } else {
        if kinds.len() != 1 {
            errs.push(format!("{}: give exactly one of column, value, template, file, ref", at));
            return None;
        }
        match kinds[0] {
            "column" => Kind::Column(opt_text(o, "column", at, errs)?),
            "value" => Kind::Value(o["value"].clone()),
            "template" => match opt_text(o, "template", at, errs).map(|t| template_parts(&t)) {
                Some(Ok(p)) => Kind::Template(p),
                Some(Err(e)) => {
                    errs.push(format!("{}.template: {}", at, e));
                    return None;
                }
                None => return None,
            },
            _ => Kind::File { column: opt_text(o, "file", at, errs)?, name: opt_text(o, "name", at, errs), content_type: opt_text(o, "content_type", at, errs) },
        }
    };
    if o.contains_key("by") && !matches!(kind, Kind::Ref { .. }) {
        errs.push(format!("{}.by: only a ref looks a record up by another column", at));
    }
    if (o.contains_key("name") || o.contains_key("content_type")) && !matches!(kind, Kind::File { .. }) {
        errs.push(format!("{}: `name` and `content_type` go with `file`", at));
    }
    let mut fm = base(kind);
    fm.path = match o.get("path") {
        None | Some(Value::Null) => vec![],
        Some(Value::String(p)) => p.split('.').map(String::from).collect(),
        Some(other) => {
            errs.push(format!("{}.path: must be text such as `terms.days`, not {}", at, other));
            vec![]
        }
    };
    if let Some(m) = o.get("map") {
        match m {
            Value::Object(m) => fm.map = Some(m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
            other => errs.push(format!("{}.map: must be pairs of `source value: Keelson value`, not {}", at, other)),
        }
    }
    // `null` written bare in YAML is a null, not the text "null"
    let policy = |k: &str, errs: &mut Vec<String>| if o.get(k) == Some(&Value::Null) { Some("null".to_string()) } else { opt_text(o, k, at, errs) };
    fm.unmapped = match policy("unmapped", errs).as_deref() {
        None | Some("error") => Unmapped::Error,
        Some("keep") => Unmapped::Keep,
        Some("null") => Unmapped::Null,
        Some(x) => {
            errs.push(format!("{}.unmapped: `{}` is not one of error, keep, null", at, x));
            Unmapped::Error
        }
    };
    if o.contains_key("unmapped") && fm.map.is_none() {
        errs.push(format!("{}.unmapped: goes with `map`", at));
    }
    fm.missing = match policy("missing", errs).as_deref() {
        None | Some("error") => Missing::Error,
        Some("null") => Missing::Null,
        Some("keep") if matches!(fm.kind, Kind::Ref { .. }) => Missing::Keep,
        Some(x) => {
            errs.push(format!("{}.missing: `{}` is not one of error, null{}", at, x, if matches!(fm.kind, Kind::Ref { .. }) { ", keep" } else { "" }));
            Missing::Error
        }
    };
    if o.contains_key("missing") && !matches!(fm.kind, Kind::Ref { .. } | Kind::File { .. }) {
        errs.push(format!("{}.missing: goes with `ref` or `file`", at));
    }
    fm.default = o.get("default").cloned();
    fm.trim = match o.get("trim") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(other) => {
            errs.push(format!("{}.trim: must be true or false, not {}", at, other));
            false
        }
    };
    fm.conv = opt_text(o, "as", at, errs);
    if let Some(c) = &fm.conv {
        if !CONVERSIONS.contains(&c.as_str()) {
            errs.push(format!("{}.as: `{}` is not one of {}", at, c, CONVERSIONS.join(", ")));
        }
    }
    fm.join = opt_text(o, "join", at, errs);
    if errs.len() > n_before {
        return None;
    }
    Some(fm)
}

/// Reads a map file. Every problem is listed, each with where it is.
pub fn parse(text: &str) -> Result<MapFile, Vec<String>> {
    let y: serde_yaml::Value = serde_yaml::from_str(text).map_err(|e| vec![format!("map: not valid YAML: {}", e)])?;
    let root = yaml_json(y);
    let Some(root) = root.as_object() else { return Err(vec!["map: must be a mapping with `entities:`".to_string()]) };
    let mut errs = vec![];
    keys_only(root, &["timezone", "entities", "verify"], "map", &mut errs);
    let timezone = match root.get("timezone") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match if s.eq_ignore_ascii_case("utc") { Some(0) } else { keelson_expr::parse_offset(s) } {
            Some(m) => Some(m),
            None => {
                errs.push(format!("map.timezone: `{}` must be an offset such as +08:00, -05:00 or UTC", s));
                None
            }
        },
        Some(other) => {
            errs.push(format!("map.timezone: must be text such as \"+08:00\", not {}", other));
            None
        }
    };
    let mut entities = vec![];
    match root.get("entities") {
        Some(Value::Object(ents)) => {
            for (name, ev) in ents {
                let at = format!("entities.{}", name);
                let Some(o) = ev.as_object() else {
                    errs.push(format!("{}: must be a mapping with `from:` or `sql:`", at));
                    continue;
                };
                keys_only(o, &["from", "sql", "where", "id", "id_prefix", "created_at", "updated_at", "version", "fields", "drop", "skip"], &at, &mut errs);
                let from = match (opt_text(o, "from", &at, &mut errs), opt_text(o, "sql", &at, &mut errs)) {
                    (Some(t), None) => Some(From::Table(t)),
                    (None, Some(q)) => Some(From::Sql(q)),
                    _ => {
                        errs.push(format!("{}: give either `from: <table>` or `sql: <SELECT ...>`", at));
                        None
                    }
                };
                let mut fields = vec![];
                match o.get("fields") {
                    None | Some(Value::Null) => {}
                    Some(Value::Object(f)) => {
                        for (fname, fv) in f {
                            if let Some(fm) = field_map(fv, &format!("{}.fields.{}", at, fname), &mut errs) {
                                fields.push((fname.clone(), fm));
                            }
                        }
                    }
                    Some(other) => errs.push(format!("{}.fields: must be a mapping of `field: column`, not {}", at, other)),
                }
                let skip = match o.get("skip") {
                    None | Some(Value::Null) | Some(Value::Bool(false)) => false,
                    Some(Value::Bool(true)) | Some(Value::String(_)) => true,
                    Some(other) => {
                        errs.push(format!("{}.skip: must be true, false or a reason, not {}", at, other));
                        false
                    }
                };
                let Some(from) = from else { continue };
                entities.push(EntityMap {
                    entity: name.clone(),
                    from,
                    filter: opt_text(o, "where", &at, &mut errs),
                    id: text_list(o.get("id"), &format!("{}.id", at), &mut errs),
                    id_prefix: opt_text(o, "id_prefix", &at, &mut errs).unwrap_or_default(),
                    created: opt_text(o, "created_at", &at, &mut errs),
                    updated: opt_text(o, "updated_at", &at, &mut errs),
                    version: opt_text(o, "version", &at, &mut errs),
                    fields,
                    drop: text_list(o.get("drop"), &format!("{}.drop", at), &mut errs),
                    skip,
                });
            }
        }
        _ => errs.push("map: `entities:` must map each Keelson entity to where its records come from".to_string()),
    }
    let mut verify = vec![];
    match root.get("verify") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) => {
            for (i, cv) in list.iter().enumerate() {
                let at = format!("verify[{}]", i);
                let Some(o) = cv.as_object() else {
                    errs.push(format!("{}: must be a mapping such as {{ entity: Invoice, sum: total }}", at));
                    continue;
                };
                keys_only(o, &["entity", "sum", "count", "by", "source_sql", "name"], &at, &mut errs);
                let Some(entity) = opt_text(o, "entity", &at, &mut errs) else {
                    errs.push(format!("{}: `entity` is missing", at));
                    continue;
                };
                let sum = opt_text(o, "sum", &at, &mut errs);
                let count = o.get("count") == Some(&Value::Bool(true));
                if sum.is_some() == count {
                    errs.push(format!("{}: give either `sum: <field>` or `count: true`", at));
                    continue;
                }
                let by = opt_text(o, "by", &at, &mut errs);
                let name = opt_text(o, "name", &at, &mut errs).unwrap_or_else(|| match (&sum, &by) {
                    (Some(f), Some(b)) => format!("{} sum of {} by {}", entity, f, b),
                    (Some(f), None) => format!("{} sum of {}", entity, f),
                    (None, Some(b)) => format!("{} count by {}", entity, b),
                    (None, None) => format!("{} count", entity),
                });
                verify.push(Check { entity, sum, by, source_sql: opt_text(o, "source_sql", &at, &mut errs), name });
            }
        }
        Some(other) => errs.push(format!("map.verify: must be a list of checks, not {}", other)),
    }
    if errs.is_empty() {
        Ok(MapFile { timezone, entities, verify })
    } else {
        Err(errs)
    }
}

// ---------------------------------------------------------------- checking

/// What a map was checked against, and what it found worth saying.
#[derive(Debug, Default)]
pub struct Plan {
    /// Per entity of the map: the query that reads its rows and the key columns.
    pub queries: BTreeMap<String, (String, Vec<String>)>,
    pub warnings: Vec<String>,
    /// Source tables no entity reads.
    pub unused_tables: Vec<String>,
}

fn field_type(edef: &Value, f: &str) -> String {
    edef.pointer(&format!("/fields/{}/type", f)).and_then(|t| t.as_str()).unwrap_or("text").to_string()
}

fn columns_of(fm: &FieldMap) -> Vec<String> {
    match &fm.kind {
        Kind::Column(c) => vec![c.clone()],
        Kind::Ref { column, .. } => vec![column.clone()],
        Kind::File { column, name, .. } => std::iter::once(column.clone()).chain(name.clone()).collect(),
        Kind::Template(parts) => parts.iter().filter_map(|p| if let Part::Col(c) = p { Some(c.clone()) } else { None }).collect(),
        Kind::Value(_) => vec![],
    }
}

/// Checks the map against the contract and the source's tables and columns,
/// before any row is read. Errors stop the import; warnings are reported.
pub fn check(m: &MapFile, contract: &Value, src: &mut Source, also_entities: &HashSet<String>, files_dir: Option<&Path>) -> Result<Plan, Vec<String>> {
    let mut errs = vec![];
    let mut plan = Plan::default();
    let schema = src.schema().map_err(|e| vec![format!("source: {}", e)])?;
    let tables: HashMap<String, &Value> = schema.iter().filter_map(|t| t["name"].as_str().map(|n| (n.to_string(), t))).collect();
    let mut used_tables: HashSet<String> = HashSet::new();
    let mapped: HashSet<&str> = m.entities.iter().map(|e| e.entity.as_str()).collect();
    for em in &m.entities {
        let at = format!("entities.{}", em.entity);
        let Some(edef) = contract.pointer(&format!("/entities/{}", em.entity)) else {
            errs.push(format!("{}: the contract has no entity `{}`", at, em.entity));
            continue;
        };
        if m.entities.iter().filter(|x| x.entity == em.entity).count() > 1 {
            errs.push(format!("{}: mapped more than once", at));
        }
        // the rows and their columns
        let (base, pk) = match &em.from {
            From::Table(t) => {
                let Some(tv) = tables.get(t) else {
                    errs.push(format!("{}.from: the source has no table `{}`", at, t));
                    continue;
                };
                used_tables.insert(t.clone());
                let pk: Vec<String> = tv["primary_key"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
                (src.table_sql(t), pk)
            }
            From::Sql(q) => (q.clone(), vec![]),
        };
        let sql = match &em.filter {
            Some(w) => format!("SELECT * FROM ({}) AS _rows WHERE {}", base.trim().trim_end_matches(';'), w),
            None => base.clone(),
        };
        let cols: Vec<String> = match src.columns(&sql) {
            Ok(c) => c.into_iter().map(|c| c.name).collect(),
            Err(e) => {
                errs.push(format!("{}: the source refused the query: {}", at, e));
                continue;
            }
        };
        let has = |c: &str| cols.iter().any(|x| x == c);
        let mut used: HashSet<String> = HashSet::new();
        let mut need = |c: &str, what: &str, errs: &mut Vec<String>| {
            used.insert(c.to_string());
            if !has(c) {
                errs.push(format!("{}.{}: the source has no column `{}` (it has: {})", at, what, c, cols.join(", ")));
            }
        };
        // the key: as given, else the table's primary key, else a column named `id` (CSV files have no keys)
        let id = if !em.id.is_empty() {
            em.id.clone()
        } else if !pk.is_empty() {
            pk
        } else if has("id") {
            vec!["id".to_string()]
        } else {
            vec![]
        };
        if id.is_empty() {
            errs.push(format!("{}: give `id:`, the column(s) holding each row's source key{}", at, if matches!(em.from, From::Table(_)) { " (the table has no primary key and no `id` column)" } else { "" }));
        }
        for c in &id {
            need(c, "id", &mut errs);
        }
        for (what, c) in [("created_at", &em.created), ("updated_at", &em.updated), ("version", &em.version)] {
            if let Some(c) = c {
                need(c, what, &mut errs);
            }
        }
        let fields = edef.get("fields").and_then(|f| f.as_object());
        let lifecycle = edef.get("lifecycle").filter(|l| l.is_object());
        for (fname, fm) in &em.fields {
            let fat = format!("fields.{}", fname);
            for c in columns_of(fm) {
                need(&c, &fat, &mut errs);
            }
            let Some(fdef) = fields.and_then(|f| f.get(fname)) else {
                if edef.pointer(&format!("/computed/{}", fname)).is_some() {
                    errs.push(format!("{}.{}: `{}` is computed by Keelson, so it is not imported (check it with verify instead)", at, fat, fname));
                } else {
                    errs.push(format!("{}.{}: entity {} has no field `{}`", at, fat, em.entity, fname));
                }
                continue;
            };
            let ty = field_type(edef, fname);
            match &fm.kind {
                Kind::Ref { entity, by, .. } => {
                    if ty != "ref" {
                        errs.push(format!("{}.{}: `ref` fills a ref field, and {}.{} is {}", at, fat, em.entity, fname, ty));
                    } else if fdef.get("entity").and_then(|e| e.as_str()) != Some(entity.as_str()) {
                        errs.push(format!("{}.{}: {}.{} points at {}, not {}", at, fat, em.entity, fname, fdef["entity"].as_str().unwrap_or("?"), entity));
                    }
                    if by.is_some() && !mapped.contains(entity.as_str()) {
                        errs.push(format!("{}.{}: `by` looks the {} up among the rows this map reads, but the map does not read {}", at, fat, entity, entity));
                    }
                    if !mapped.contains(entity.as_str()) && !also_entities.contains(entity) && fm.missing == Missing::Error {
                        plan.warnings.push(format!("{}.{}: the map does not read {}, so its ids are checked against the records already in Keelson", at, fat, entity));
                    }
                }
                Kind::File { .. } => {
                    if ty != "file" {
                        errs.push(format!("{}.{}: `file` fills a file field, and {}.{} is {}", at, fat, em.entity, fname, ty));
                    }
                    if files_dir.is_none() {
                        errs.push(format!("{}.{}: files are read from --files-dir; give it", at, fat));
                    }
                }
                _ if ty == "ref" => {
                    plan.warnings.push(format!("{}.{}: a ref field filled with `column` takes the value as the record id as it is; `ref: {}` applies that entity's id_prefix and checks the record exists", at, fat, fdef["entity"].as_str().unwrap_or("?")));
                }
                _ if ty == "file" => errs.push(format!("{}.{}: a file field is filled with `file: <column with the path>`", at, fat)),
                _ => {}
            }
            // constants and value maps must be values the field takes
            let mut allowed: Option<Vec<Value>> = fdef.get("values").and_then(|v| v.as_array()).cloned();
            if let Some(lc) = lifecycle.filter(|l| l.get("field").and_then(|f| f.as_str()) == Some(fname)) {
                allowed = lc.get("states").and_then(|s| s.as_array()).cloned().or(allowed);
            }
            if let Some(allowed) = &allowed {
                let mut outs: Vec<&Value> = fm.map.iter().flatten().map(|(_, v)| v).collect();
                if let Kind::Value(v) = &fm.kind {
                    outs.push(v);
                }
                outs.extend(fm.default.iter());
                for v in outs.into_iter().filter(|v| !v.is_null()) {
                    if !allowed.contains(v) {
                        let names: Vec<String> = allowed.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect();
                        errs.push(format!("{}.{}: {} is not one of {}", at, fat, v, names.join(", ")));
                    }
                }
            }
            if let Some(c) = &fm.conv {
                let ok = match c.as_str() {
                    "epoch" | "epoch_ms" => ty == "date" || ty == "datetime",
                    "cents" => ty == "number" || ty == "money",
                    _ => true,
                };
                if !ok {
                    errs.push(format!("{}.{}: `as: {}` does not fit a {} field", at, fat, c, ty));
                }
            }
        }
        for d in &em.drop {
            if !has(d) {
                errs.push(format!("{}.drop: the source has no column `{}`", at, d));
            }
            used.insert(d.clone());
        }
        // what the source has that nothing carries, and what the contract needs that nothing fills
        let unmapped: Vec<&String> = cols.iter().filter(|c| !used.contains(*c)).collect();
        if !unmapped.is_empty() {
            let list: Vec<&str> = unmapped.iter().map(|s| s.as_str()).collect();
            plan.warnings.push(format!("{}: source columns not carried: {} (map them, or list them under `drop:`)", at, list.join(", ")));
        }
        for (fname, fdef) in fields.into_iter().flatten() {
            if fdef.get("required") == Some(&Value::Bool(true)) && !em.fields.iter().any(|(f, _)| f == fname) {
                plan.warnings.push(format!("{}: {}.{} is required but not mapped; each record will need it on its next edit", at, em.entity, fname));
            }
        }
        if !em.skip {
            plan.queries.insert(em.entity.clone(), (sql, id));
        }
    }
    for c in &m.verify {
        let at = format!("verify `{}`", c.name);
        let Some(edef) = contract.pointer(&format!("/entities/{}", c.entity)) else {
            errs.push(format!("{}: the contract has no entity `{}`", at, c.entity));
            continue;
        };
        if let Some(f) = &c.sum {
            if !matches!(field_type(edef, f).as_str(), "number" | "money") || edef.pointer(&format!("/fields/{}", f)).is_none() {
                errs.push(format!("{}: {}.{} is not a stored number or money field", at, c.entity, f));
            }
            if c.source_sql.is_none() && !m.entities.iter().any(|e| e.entity == c.entity && e.fields.iter().any(|(n, fm)| n == f && matches!(fm.kind, Kind::Column(_)))) {
                errs.push(format!("{}: the map does not fill {}.{} from a column; give `source_sql:` to total it in the source", at, c.entity, f));
            }
        }
        if let Some(b) = &c.by {
            if edef.pointer(&format!("/fields/{}", b)).is_none() {
                errs.push(format!("{}: {} has no field `{}`", at, c.entity, b));
            }
        }
        if c.source_sql.is_none() && !mapped.contains(c.entity.as_str()) {
            errs.push(format!("{}: the map does not read {}; give `source_sql:`", at, c.entity));
        }
    }
    let mut unused: Vec<String> = tables.iter().filter(|(n, t)| !used_tables.contains(*n) && t["kind"] != "view").map(|(n, _)| n.clone()).collect();
    unused.sort();
    plan.unused_tables = unused;
    if errs.is_empty() {
        Ok(plan)
    } else {
        Err(errs)
    }
}

// ---------------------------------------------------------------- turning rows into records

/// The records a map makes, in the import format, with where each came from.
#[derive(Debug, Default)]
pub struct Made {
    pub records: Vec<crate::map::Record>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// Per entity: rows read from the source.
    pub rows: BTreeMap<String, usize>,
}

#[derive(Debug, Clone)]
pub struct Record {
    /// Where it came from, for messages: `Customer from customers `7``.
    pub at: String,
    /// The record as an import line: `{"entity", "id", "created_at", ..., "data"}`.
    pub line: Value,
}

/// Reads the rows of every entity (as `plan` says) and makes records of them.
/// Refs are resolved against the rows read, `extra_ids` (records from
/// `--also`) and `existing` (records already in Keelson, per entity).
pub fn make(m: &MapFile, contract: &Value, src: &mut Source, plan: &Plan, extra_ids: &HashMap<String, HashSet<String>>, existing: &dyn Fn(&str) -> HashSet<String>, files_dir: Option<&Path>) -> Made {
    let mut made = Made::default();
    let mut rows_of: BTreeMap<String, Rows> = BTreeMap::new();
    for em in m.entities.iter().filter(|e| !e.skip) {
        let Some((sql, _)) = plan.queries.get(&em.entity) else { continue };
        match src.query(sql) {
            Ok(r) => {
                made.rows.insert(em.entity.clone(), r.rows.len());
                rows_of.insert(em.entity.clone(), r);
            }
            Err(e) => made.errors.push(format!("{}: the source refused the query: {}", em.entity, e)),
        }
    }
    // source key -> id, per entity; and lookups by another column (`by`)
    let mut keys: HashMap<String, HashSet<String>> = HashMap::new();
    for em in m.entities.iter().filter(|e| !e.skip) {
        let (Some(rows), Some((_, idcols))) = (rows_of.get(&em.entity), plan.queries.get(&em.entity)) else { continue };
        let set = keys.entry(em.entity.clone()).or_default();
        for row in &rows.rows {
            if let Some(k) = key_of(rows, row, idcols) {
                set.insert(k);
            }
        }
    }
    let mut by_index: HashMap<(String, String), HashMap<String, Vec<String>>> = HashMap::new();
    for em in &m.entities {
        for (_, fm) in &em.fields {
            if let Kind::Ref { entity, by: Some(by), .. } = &fm.kind {
                let ix = (entity.clone(), by.clone());
                if by_index.contains_key(&ix) {
                    continue;
                }
                let mut index: HashMap<String, Vec<String>> = HashMap::new();
                if let (Some(rows), Some((_, idcols))) = (rows_of.get(entity), plan.queries.get(entity)) {
                    if let Some(bi) = rows.index(by) {
                        for row in &rows.rows {
                            if let (Some(v), Some(k)) = (row[bi].text(), key_of(rows, row, idcols)) {
                                index.entry(v).or_default().push(k);
                            }
                        }
                    } else {
                        made.errors.push(format!("{}: `by: {}`: the rows of {} have no column `{}`", em.entity, by, entity, by));
                    }
                }
                by_index.insert(ix, index);
            }
        }
    }
    let prefix_of: HashMap<&str, &str> = m.entities.iter().map(|e| (e.entity.as_str(), e.id_prefix.as_str())).collect();
    let mut existing_cache: HashMap<String, HashSet<String>> = HashMap::new();
    let mut unmapped_values: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for em in m.entities.iter().filter(|e| !e.skip) {
        let (Some(rows), Some((_, idcols))) = (rows_of.get(&em.entity), plan.queries.get(&em.entity)) else { continue };
        let edef = &contract["entities"][&em.entity];
        let table = match &em.from {
            From::Table(t) => t.clone(),
            From::Sql(_) => "sql".to_string(),
        };
        for (n, row) in rows.rows.iter().enumerate() {
            let Some(key) = key_of(rows, row, idcols) else {
                made.errors.push(format!("{} from {} row {}: the key ({}) is empty", em.entity, table, n + 1, idcols.join(", ")));
                continue;
            };
            let at = format!("{} from {} `{}`", em.entity, table, key);
            let id = format!("{}{}", em.id_prefix, key);
            let get = |c: &str| rows.index(c).map(|i| row[i].clone()).unwrap_or(Val::Null);
            let mut line = JMap::new();
            line.insert("entity".into(), json!(em.entity));
            line.insert("id".into(), json!(id));
            for (k, col) in [("created_at", &em.created), ("updated_at", &em.updated)] {
                if let Some(c) = col {
                    match get(c) {
                        Val::Null => {}
                        v => match timestamp(&v, m.timezone) {
                            Ok(t) => {
                                line.insert(k.into(), json!(t));
                            }
                            Err(e) => made.errors.push(format!("{}: {} (`{}`): {}", at, k, c, e)),
                        },
                    }
                }
            }
            if let Some(c) = &em.version {
                match get(c) {
                    Val::Null => {}
                    v => match v.text().and_then(|t| t.trim().parse::<i64>().ok()) {
                        Some(n) => {
                            line.insert("version".into(), json!(n));
                        }
                        None => made.errors.push(format!("{}: version (`{}`): {:?} is not a whole number", at, c, v.text())),
                    },
                }
            }
            let mut data = JMap::new();
            for (fname, fm) in &em.fields {
                let fdef = &edef["fields"][fname];
                let ty = field_type(edef, fname);
                let r = match &fm.kind {
                    Kind::Ref { entity, column, by } => {
                        let raw = extract(&get(column), fm).and_then(|v| apply_map(v, fm, &format!("{}.{}", em.entity, fname), &mut unmapped_values));
                        match raw {
                            Ok(Val::Null) => Ok(None),
                            Ok(v) => {
                                let src_key = v.text().unwrap_or_default();
                                let src_key = if fm.trim { src_key.trim().to_string() } else { src_key };
                                let keys_found: Vec<String> = match by {
                                    Some(b) => by_index.get(&(entity.clone(), b.clone())).and_then(|ix| ix.get(&src_key)).cloned().unwrap_or_default(),
                                    None => vec![src_key.clone()],
                                };
                                let prefix = prefix_of.get(entity.as_str()).copied().unwrap_or("");
                                if keys_found.len() > 1 {
                                    Err(format!("{} `{}` matches {} {} rows; `by` must pick one", by.as_deref().unwrap_or("key"), src_key, keys_found.len(), entity))
                                } else if let Some(k) = keys_found.first().filter(|k| {
                                    let target = format!("{}{}", prefix, k);
                                    keys.get(entity).map(|s| s.contains(*k)).unwrap_or(false)
                                        || extra_ids.get(entity).map(|s| s.contains(&target)).unwrap_or(false)
                                        || existing_cache.entry(entity.clone()).or_insert_with(|| existing(entity)).contains(&target)
                                }) {
                                    Ok(Some(json!(format!("{}{}", prefix, k))))
                                } else {
                                    match fm.missing {
                                        Missing::Null => {
                                            made.warnings.push(format!("{}: {} `{}` is not a {} record; {} left empty", at, column, src_key, entity, fname));
                                            Ok(None)
                                        }
                                        Missing::Keep => Ok(Some(json!(format!("{}{}", prefix, keys_found.first().unwrap_or(&src_key))))),
                                        Missing::Error => Err(format!("{} `{}` is not a {} record (missing: null leaves it empty, missing: keep keeps it)", column, src_key, entity)),
                                    }
                                }
                            }
                            Err(e) => Err(e),
                        }
                    }
                    Kind::File { column, name, content_type } => match extract(&get(column), fm) {
                        Ok(Val::Null) => Ok(None),
                        Ok(v) => {
                            let paths: Vec<String> = match &v {
                                Val::Json(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                                Val::Text(t) if t.trim_start().starts_with('[') => match serde_json::from_str::<Vec<String>>(t) {
                                    Ok(list) => list,
                                    Err(_) => vec![t.clone()],
                                },
                                other => vec![other.text().unwrap_or_default()],
                            };
                            let multiple = fdef.get("multiple") == Some(&Value::Bool(true));
                            let mut specs = vec![];
                            let mut err = None;
                            for p in paths {
                                let p = p.trim().trim_start_matches('/').to_string();
                                if let Some(dir) = files_dir {
                                    if !keelson_core::import::safe_path(&p) || !dir.join(&p).is_file() {
                                        if fm.missing == Missing::Null {
                                            made.warnings.push(format!("{}: {}: no file `{}` in --files-dir; left out", at, fname, p));
                                            continue;
                                        }
                                        err = Some(format!("no file `{}` in --files-dir (missing: null leaves it out)", p));
                                        break;
                                    }
                                }
                                let mut spec = json!({"file": p});
                                if let Some(nc) = name {
                                    if let Some(n) = get(nc).text() {
                                        spec["name"] = json!(n);
                                    }
                                }
                                if let Some(ct) = content_type {
                                    spec["content_type"] = json!(ct);
                                }
                                specs.push(spec);
                            }
                            match err {
                                Some(e) => Err(e),
                                None if specs.is_empty() => Ok(None),
                                None if multiple => Ok(Some(Value::Array(specs))),
                                None if specs.len() == 1 => Ok(specs.pop()),
                                None => Err(format!("{} holds one file, and the source gives {}", fname, specs.len())),
                            }
                        }
                        Err(e) => Err(e),
                    },
                    _ => {
                        let v = match &fm.kind {
                            Kind::Column(c) => extract(&get(c), fm),
                            Kind::Value(v) => Ok(json_val(v)),
                            Kind::Template(parts) => Ok(fill(parts, &get)),
                            _ => unreachable!(),
                        };
                        v.and_then(|v| apply_map(v, fm, &format!("{}.{}", em.entity, fname), &mut unmapped_values)).and_then(|v| convert(v, fm, &ty, m.timezone))
                    }
                };
                match r {
                    Ok(Some(v)) => {
                        data.insert(fname.clone(), v);
                    }
                    Ok(None) => {
                        if let Some(d) = &fm.default {
                            if !matches!(fm.kind, Kind::Value(_)) {
                                data.insert(fname.clone(), d.clone());
                            }
                        }
                    }
                    Err(e) => made.errors.push(format!("{}: {}: {}", at, fname, e)),
                }
            }
            line.insert("data".into(), Value::Object(data));
            made.records.push(Record { at, line: Value::Object(line) });
        }
    }
    // one message per field listing every value with no entry in its map
    for (field, vals) in unmapped_values {
        let list: Vec<String> = vals.into_iter().map(|v| format!("`{}`", v)).collect();
        made.errors.push(format!("{}: source values with no entry in its `map`: {} (add them, or set unmapped: keep / null)", field, list.join(", ")));
    }
    made
}

fn key_of(rows: &Rows, row: &[Val], idcols: &[String]) -> Option<String> {
    let mut parts = vec![];
    for c in idcols {
        let i = rows.index(c)?;
        let t = row[i].text()?;
        if t.is_empty() {
            return None;
        }
        parts.push(t);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(":"))
    }
}

fn json_val(v: &Value) -> Val {
    match v {
        Value::Null => Val::Null,
        Value::Bool(b) => Val::Bool(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Val::Int(i),
            None => Val::Dec(n.to_string()),
        },
        Value::String(s) => Val::Text(s.clone()),
        other => Val::Json(other.clone()),
    }
}

/// The column's value, after `path` (into json), `join` (a list into text)
/// and `trim`.
fn extract(v: &Val, fm: &FieldMap) -> Result<Val, String> {
    let mut v = v.clone();
    if !fm.path.is_empty() {
        let j = match &v {
            Val::Null => return Ok(Val::Null),
            Val::Json(j) => j.clone(),
            other => match serde_json::from_str::<Value>(&other.text().unwrap_or_default()) {
                Ok(j) => j,
                Err(_) => return Err(format!("`path` reads into JSON, and {:?} is not JSON", other.text().unwrap_or_default())),
            },
        };
        let mut cur = &j;
        for p in &fm.path {
            cur = match cur {
                Value::Object(o) => o.get(p).unwrap_or(&Value::Null),
                Value::Array(a) => p.parse::<usize>().ok().and_then(|i| a.get(i)).unwrap_or(&Value::Null),
                _ => &Value::Null,
            };
        }
        v = json_val(cur);
    }
    if let Some(sep) = &fm.join {
        v = match v {
            Val::Json(Value::Array(a)) => {
                let parts: Vec<String> = a.iter().filter(|x| !x.is_null()).map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect();
                if parts.is_empty() {
                    Val::Null
                } else {
                    Val::Text(parts.join(sep))
                }
            }
            other => other,
        };
    }
    if fm.trim {
        if let Val::Text(s) = &v {
            let t = s.trim();
            v = if t.is_empty() { Val::Null } else { Val::Text(t.to_string()) };
        }
    }
    Ok(v)
}

fn fill(parts: &[Part], get: &dyn Fn(&str) -> Val) -> Val {
    let mut out = String::new();
    let mut any = false;
    for p in parts {
        match p {
            Part::Lit(s) => out.push_str(s),
            Part::Col(c) => {
                let v = get(c);
                let t = match &v {
                    Val::Dec(d) => Dec::parse(d).map(|x| x.text()).or_else(|| v.text()),
                    _ => v.text(),
                };
                if let Some(t) = t {
                    any = true;
                    out.push_str(&t);
                }
            }
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if !any || out.is_empty() {
        Val::Null
    } else {
        Val::Text(out)
    }
}

/// A value map: `map: { active: ACTIVE }`. Values with no entry are
/// collected and reported together (or kept / emptied, as `unmapped` says).
fn apply_map(v: Val, fm: &FieldMap, field: &str, misses: &mut BTreeMap<String, BTreeSet<String>>) -> Result<Val, String> {
    let Some(map) = &fm.map else { return Ok(v) };
    let key = match &v {
        Val::Null => match map.iter().find(|(k, _)| k == "null") {
            Some((_, out)) => return Ok(json_val(out)),
            None => return Ok(Val::Null),
        },
        other => other.text().unwrap_or_default(),
    };
    if let Some((_, out)) = map.iter().find(|(k, _)| *k == key) {
        return Ok(json_val(out));
    }
    match fm.unmapped {
        Unmapped::Keep => Ok(v),
        Unmapped::Null => Ok(Val::Null),
        Unmapped::Error => {
            misses.entry(field.to_string()).or_default().insert(key);
            Ok(Val::Null)
        }
    }
}

/// A source value as the field's type. `None`: no value (left out).
pub fn convert(v: Val, fm: &FieldMap, ty: &str, tz: Option<i32>) -> Result<Option<Value>, String> {
    if v.is_null() {
        return Ok(None);
    }
    let conv = fm.conv.as_deref();
    let shown = || format!("{:?}", v.text().unwrap_or_default());
    match ty {
        "number" | "money" => {
            let d = match &v {
                Val::Int(i) => Dec { units: *i as i128, scale: 0 },
                Val::Float(f) => Dec::of_f64(*f).ok_or_else(|| format!("{} is not a number", f))?,
                Val::Dec(s) | Val::Text(s) => Dec::parse(s).ok_or_else(|| format!("{} is not a number (write it as 1234.50: no thousands separators or currency)", shown()))?,
                Val::Json(j) => Dec::of_json(j).ok_or_else(|| format!("{} is not a number", j))?,
                _ => return Err(format!("{} is not a number", shown())),
            };
            let d = if conv == Some("cents") { d.shift(2) } else { d };
            d.to_json().map(Some)
        }
        "bool" => match &v {
            Val::Bool(b) => Ok(Some(json!(b))),
            Val::Int(0) => Ok(Some(json!(false))),
            Val::Int(1) => Ok(Some(json!(true))),
            other => match other.text().unwrap_or_default().trim().to_lowercase().as_str() {
                "true" | "t" | "yes" | "y" | "1" => Ok(Some(json!(true))),
                "false" | "f" | "no" | "n" | "0" => Ok(Some(json!(false))),
                _ => Err(format!("{} is not true or false", shown())),
            },
        },
        "date" => {
            if matches!(conv, Some("epoch" | "epoch_ms")) {
                let t = epoch(&v, conv == Some("epoch_ms"))?;
                return Ok(Some(json!(local_date(&t, tz)?)));
            }
            match &v {
                Val::At(s) => Ok(Some(json!(local_date(s, tz)?))),
                other => {
                    let s = other.text().unwrap_or_default();
                    let s = s.trim();
                    let day = s.get(..10).unwrap_or(s);
                    if s.len() > 10 && has_zone(s) {
                        return Ok(Some(json!(local_date(&iso(s, tz)?, tz)?)));
                    }
                    if keelson_core::is_iso_date(day) {
                        Ok(Some(json!(day)))
                    } else {
                        Err(format!("{} is not a date written as YYYY-MM-DD", shown()))
                    }
                }
            }
        }
        "datetime" => {
            let t = if matches!(conv, Some("epoch" | "epoch_ms")) { epoch(&v, conv == Some("epoch_ms"))? } else { timestamp(&v, tz)? };
            keelson_expr::normalize_datetime(&t).map(|s| Some(json!(s))).ok_or_else(|| format!("{} is not a date and time", shown()))
        }
        _ => {
            // text-like: text, enum, email, phone, url, user, ref
            let s = match &v {
                Val::Json(j) if conv != Some("text") => match j {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                },
                Val::Bytes(b) => String::from_utf8(b.clone()).map_err(|_| "binary data is not text".to_string())?,
                Val::Dec(d) => Dec::parse(d).map(|x| x.text()).unwrap_or_else(|| d.clone()),
                other => other.text().unwrap_or_default(),
            };
            Ok(Some(json!(s)))
        }
    }
}

fn has_zone(s: &str) -> bool {
    let t = s.get(10..).unwrap_or("");
    t.ends_with('Z') || t.ends_with('z') || t.rfind(['+', '-']).is_some()
}

/// Any timestamp of the source as ISO 8601 with a zone: `2025-01-05 10:00:00`
/// and `2025-01-05T10:00:00+08` are both accepted; one with no zone takes
/// the map's `timezone`.
pub fn timestamp(v: &Val, tz: Option<i32>) -> Result<String, String> {
    match v {
        Val::At(s) => iso(s, tz),
        Val::Date(d) => iso(&format!("{}T00:00:00", d), tz),
        Val::Int(_) => Err("is a number; give `as: epoch` (seconds) or `as: epoch_ms` on a field, or convert it in `sql:`".to_string()),
        other => iso(&other.text().unwrap_or_default(), tz),
    }
}

fn iso(s: &str, tz: Option<i32>) -> Result<String, String> {
    let mut s = s.trim().to_string();
    if s.len() == 10 {
        s.push_str("T00:00:00");
    }
    if s.len() > 10 && s.as_bytes()[10] == b' ' {
        s.replace_range(10..11, "T");
    }
    let zone_at = s.get(10..).and_then(|t| t.rfind(['+', '-']).map(|i| i + 10)).filter(|i| *i > 16);
    if s.ends_with('Z') || s.ends_with('z') {
        // as it is
    } else if let Some(i) = zone_at {
        let zone = s[i..].replace(':', "");
        let (sign, digits) = zone.split_at(1);
        let digits = if digits.len() == 2 { format!("{}00", digits) } else { digits.to_string() };
        if digits.len() != 4 || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return Err(format!("`{}` has a time zone that is not +HH:MM", s));
        }
        s = format!("{}{}{}:{}", &s[..i], sign, &digits[..2], &digits[2..]);
    } else {
        let Some(m) = tz else { return Err(format!("`{}` has no time zone; set `timezone:` in the map to the zone the old system wrote it in", s)) };
        let (sign, a) = if m < 0 { ('-', -m) } else { ('+', m) };
        s = format!("{}{}{:02}:{:02}", s, sign, a / 60, a % 60);
    }
    keelson_expr::normalize_datetime(&s).map(|_| s.clone()).ok_or_else(|| format!("`{}` is not a date and time", s))
}

fn epoch(v: &Val, ms: bool) -> Result<String, String> {
    let n: i64 = match v {
        Val::Int(i) => *i,
        Val::Float(f) => *f as i64,
        other => other.text().and_then(|t| t.trim().parse().ok()).ok_or_else(|| format!("{:?} is not a whole number of seconds", other.text()))?,
    };
    let secs = if ms { n.div_euclid(1000) } else { n };
    let (y, mo, d) = keelson_expr::time::civil_from_days(secs.div_euclid(86400));
    let r = secs.rem_euclid(86400);
    Ok(format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, mo, d, r / 3600, r % 3600 / 60, r % 60))
}

/// The calendar day of an instant in the map's zone (UTC when none is given).
fn local_date(iso_at: &str, tz: Option<i32>) -> Result<String, String> {
    let utc = keelson_expr::normalize_datetime(iso_at).ok_or_else(|| format!("`{}` is not a date and time", iso_at))?;
    // YYYY-MM-DDTHH:MM:SSZ
    let num = |a: usize, b: usize| utc.get(a..b).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
    let days = keelson_expr::time::days_from_civil(num(0, 4), num(5, 7), num(8, 10));
    let secs = days * 86400 + num(11, 13) * 3600 + num(14, 16) * 60 + num(17, 19) + tz.unwrap_or(0) as i64 * 60;
    let (y, m, d) = keelson_expr::time::civil_from_days(secs.div_euclid(86400));
    Ok(format!("{:04}-{:02}-{:02}", y, m, d))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fm(kind: Kind) -> FieldMap {
        FieldMap { kind, path: vec![], map: None, unmapped: Unmapped::Error, default: None, trim: false, conv: None, join: None, missing: Missing::Error }
    }

    #[test]
    fn timestamps_from_any_source_end_up_with_a_zone() {
        assert_eq!(timestamp(&Val::At("2025-01-05T02:00:00.123456+00:00".into()), None).unwrap(), "2025-01-05T02:00:00.123456+00:00");
        assert_eq!(timestamp(&Val::Text("2025-01-05 10:00:00+08".into()), None).unwrap(), "2025-01-05T10:00:00+08:00");
        assert_eq!(timestamp(&Val::Naive("2025-01-05T10:00:00".into()), Some(480)).unwrap(), "2025-01-05T10:00:00+08:00");
        assert!(timestamp(&Val::Naive("2025-01-05T10:00:00".into()), None).unwrap_err().contains("timezone"));
        assert_eq!(timestamp(&Val::Text("2025-01-05T10:00:00Z".into()), None).unwrap(), "2025-01-05T10:00:00Z");
        assert_eq!(epoch(&Val::Int(1_700_000_000), false).unwrap(), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn values_take_the_field_type_exactly() {
        let col = fm(Kind::Column("x".into()));
        assert_eq!(convert(Val::Dec("1020.00".into()), &col, "money", None).unwrap(), Some(json!(1020)));
        assert_eq!(convert(Val::Text("0.10".into()), &col, "money", None).unwrap(), Some(json!(0.1)));
        assert!(convert(Val::Text("1,000".into()), &col, "money", None).is_err());
        let cents = FieldMap { conv: Some("cents".into()), ..col.clone() };
        assert_eq!(convert(Val::Int(115005), &cents, "money", None).unwrap(), Some(json!(1150.05)));
        assert_eq!(convert(Val::Text("Y".into()), &col, "bool", None).unwrap(), Some(json!(true)));
        assert_eq!(convert(Val::At("2025-01-31T20:00:00+00:00".into()), &col, "date", Some(480)).unwrap(), Some(json!("2025-02-01")), "the day in the map's zone");
        assert_eq!(convert(Val::Text("2025-01-31".into()), &col, "date", None).unwrap(), Some(json!("2025-01-31")));
        assert_eq!(convert(Val::Json(json!({"a": 1})), &col, "text", None).unwrap(), Some(json!("{\"a\":1}")));
        assert_eq!(convert(Val::Dec("7.50".into()), &col, "text", None).unwrap(), Some(json!("7.5")));
    }

    #[test]
    fn paths_joins_templates_and_maps() {
        let mut f = fm(Kind::Column("meta".into()));
        f.path = vec!["terms".into(), "days".into()];
        assert_eq!(extract(&Val::Json(json!({"terms": {"days": 30}})), &f).unwrap(), Val::Int(30));
        assert_eq!(extract(&Val::Text("{\"terms\": {\"days\": 14}}".into()), &f).unwrap(), Val::Int(14), "json held as text");
        let mut j = fm(Kind::Column("tags".into()));
        j.join = Some("\n".into());
        assert_eq!(extract(&Val::Json(json!(["a", "b"])), &j).unwrap(), Val::Text("a\nb".into()));
        let parts = template_parts("{first} {last} ({code})").unwrap();
        let get = |c: &str| match c {
            "first" => Val::Text("Ali".into()),
            "code" => Val::Text("A1".into()),
            _ => Val::Null,
        };
        assert_eq!(fill(&parts, &get), Val::Text("Ali (A1)".into()));
        assert!(template_parts("{open").is_err());
        let mut m = fm(Kind::Column("state".into()));
        m.map = Some(vec![("active".into(), json!("ACTIVE")), ("1".into(), json!("ONE"))]);
        let mut misses = BTreeMap::new();
        assert_eq!(apply_map(Val::Text("active".into()), &m, "f", &mut misses).unwrap(), Val::Text("ACTIVE".into()));
        assert_eq!(apply_map(Val::Int(1), &m, "f", &mut misses).unwrap(), Val::Text("ONE".into()));
        apply_map(Val::Text("gone".into()), &m, "f", &mut misses).unwrap();
        assert_eq!(misses["f"].iter().collect::<Vec<_>>(), vec!["gone"]);
    }

    #[test]
    fn a_map_file_is_checked_for_shape_with_every_problem_named() {
        let e = parse("entities:\n  Customer:\n    form: customers\n    fields:\n      name: { column: n, colour: red }\n      status: { column: s, unmapped: keep }\nverify:\n  - { entity: Customer }\n").unwrap_err().join("\n");
        for want in ["entities.Customer: unknown key `form`", "entities.Customer: give either `from: <table>`", "fields.name: unknown key `colour`", "verify[0]: give either `sum"] {
            assert!(e.contains(want), "missing {:?} in:\n{}", want, e);
        }
        let m = parse("timezone: \"+08:00\"\nentities:\n  Deal:\n    from: deals\n    fields:\n      stage: { column: stage, map: { 1: OPEN, true: WON, null: LOST } }\n").unwrap();
        assert_eq!(m.timezone, Some(480));
        let keys: Vec<&str> = m.entities[0].fields[0].1.map.as_ref().unwrap().iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["1", "true", "null"], "YAML keys of any kind are read as text");
    }
}
