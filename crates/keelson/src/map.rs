//! A map file (`map.yaml`, docs/migrate.md): which rows of the old system
//! become which Keelson records, field by field. It is read and checked
//! against the contract and the source before any row is read, then turns
//! source rows into records in the import format, so `keelson import --from`
//! loads them through exactly the path a JSON Lines import takes.
use crate::dec::Dec;
use crate::source::{Rows, Source, Val, J};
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
    /// Tables a `sql:` reads, as the map says (on top of the ones its text names).
    pub uses: Vec<String>,
    pub skip: bool,
    /// Documents already issued in the old system, kept as final.
    pub documents: Vec<(String, DocMap)>,
}

/// `documents: { quotation: { final_when: "status != 'DRAFT'", field: legacy_pdf } }`:
/// which records' document was already issued, and where its issued copy is.
#[derive(Debug, Clone, Default)]
pub struct DocMap {
    /// An expression on the record as the map makes it; none: every record.
    pub final_when: Option<String>,
    /// A `file` field of the record holding the issued PDF.
    pub field: Option<String>,
    /// A column holding the issued PDF's path under --files-dir.
    pub file: Option<String>,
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
    File { from: FileFrom, name: Option<String>, content_type: Option<Given> },
}

/// Where a file field's bytes are.
#[derive(Debug, Clone, PartialEq)]
pub enum FileFrom {
    /// `file: <column>`: a path under --files-dir (a json list of paths for `multiple`).
    Path(String),
    /// `file: { base64: <column> }`: the bytes, base64 encoded (a `data:` URL too).
    Base64(String),
    /// `file: { bytes: <column> }`: the bytes themselves (bytea, BLOB).
    Bytes(String),
}

impl FileFrom {
    pub fn column(&self) -> &str {
        match self {
            FileFrom::Path(c) | FileFrom::Base64(c) | FileFrom::Bytes(c) => c,
        }
    }
}

/// A value given in the map (`content_type: application/pdf`) or read from a
/// column of the row (`content_type: { column: mime }`).
#[derive(Debug, Clone, PartialEq)]
pub enum Given {
    Fixed(String),
    Column(String),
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

/// The names a piece of SQL mentions: identifiers in lower case (a quoted
/// `"Name"` as written), a dotted name both whole (`sales.orders`) and by its
/// parts. String literals, dollar-quoted text and comments are skipped, and so
/// is the name after `AS` (an alias names a new column, it reads nothing).
/// Conservative by design: a word that is no table or column only means one
/// warning less.
pub fn sql_names(sql: &str) -> HashSet<String> {
    let c: Vec<char> = sql.chars().collect();
    let mut out = HashSet::new();
    let mut i = 0;
    // the dotted name being read (`a`, `"b"`, ...), and whether the word before it was AS
    let mut parts: Vec<String> = vec![];
    let mut after_as = false;
    let mut prev_as = false;
    fn flush(parts: &mut Vec<String>, alias: bool, out: &mut HashSet<String>) {
        if !parts.is_empty() && !alias {
            out.insert(parts.join("."));
            out.extend(parts.iter().cloned());
        }
        parts.clear();
    }
    while i < c.len() {
        let ch = c[i];
        if ch == '\'' {
            // 'text', with '' for a quote
            i += 1;
            while i < c.len() {
                if c[i] == '\'' && c.get(i + 1) == Some(&'\'') {
                    i += 2;
                } else if c[i] == '\'' {
                    break;
                } else {
                    i += 1;
                }
            }
            i += 1;
            flush(&mut parts, after_as, &mut out);
            continue;
        }
        if ch == '-' && c.get(i + 1) == Some(&'-') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if ch == '$' {
            // $tag$ ... $tag$ (PostgreSQL); `$1` and the like are not quotes
            let mut j = i + 1;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') && !c[j].is_ascii_digit() {
                j += 1;
            }
            if c.get(j) == Some(&'$') {
                let tag: String = c[i..=j].iter().collect();
                let rest: String = c[j + 1..].iter().collect();
                let skip = rest.find(&tag).map(|p| rest[..p].chars().count() + tag.chars().count()).unwrap_or(rest.chars().count());
                i = j + 1 + skip;
                flush(&mut parts, after_as, &mut out);
                continue;
            }
        }
        // "Name" (and `name` in SQLite); `[` is left alone: in PostgreSQL it is array syntax, whose contents are names too
        if ch == '"' || ch == '`' {
            let close = ch;
            if parts.is_empty() {
                after_as = prev_as;
                prev_as = false;
            }
            let mut name = String::new();
            i += 1;
            while i < c.len() {
                if c[i] == close && c.get(i + 1) == Some(&close) {
                    name.push(close);
                    i += 2;
                } else if c[i] == close {
                    break;
                } else {
                    name.push(c[i]);
                    i += 1;
                }
            }
            i += 1;
            parts.push(name);
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '$') {
                i += 1;
            }
            let word: String = c[start..i].iter().collect::<String>().to_lowercase();
            if parts.is_empty() && word == "as" {
                prev_as = true;
                continue;
            }
            if parts.is_empty() {
                after_as = prev_as;
                prev_as = false;
            }
            parts.push(word);
            continue;
        }
        if ch == '.' && !parts.is_empty() {
            i += 1;
            continue;
        }
        if !ch.is_whitespace() || !parts.is_empty() {
            // anything else ends a name (whitespace too, unless a `.` follows)
            let mut j = i;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if !parts.is_empty() && c.get(j) == Some(&'.') {
                i = j;
                continue;
            }
            flush(&mut parts, after_as, &mut out);
            if !ch.is_whitespace() {
                prev_as = false;
            }
        }
        i += 1;
    }
    flush(&mut parts, after_as, &mut out);
    out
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
            _ => {
                let from = match &o["file"] {
                    Value::String(c) => FileFrom::Path(c.clone()),
                    Value::Object(f) => {
                        keys_only(f, &["path", "base64", "bytes"], &format!("{}.file", at), errs);
                        let given: Vec<(&str, &Value)> = ["path", "base64", "bytes"].iter().filter_map(|k| f.get(*k).map(|v| (*k, v))).collect();
                        match given.as_slice() {
                            [(k, Value::String(c))] => match *k {
                                "path" => FileFrom::Path(c.clone()),
                                "base64" => FileFrom::Base64(c.clone()),
                                _ => FileFrom::Bytes(c.clone()),
                            },
                            _ => {
                                errs.push(format!("{}.file: give one column: `file: <column with the path>`, `file: {{ base64: <column> }}` or `file: {{ bytes: <column> }}`", at));
                                return None;
                            }
                        }
                    }
                    other => {
                        errs.push(format!("{}.file: must name a column, not {}", at, other));
                        return None;
                    }
                };
                let content_type = match o.get("content_type") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(t)) => Some(Given::Fixed(t.clone())),
                    Some(Value::Object(c)) if c.len() == 1 && c.get("column").map(|x| x.is_string()).unwrap_or(false) => Some(Given::Column(c["column"].as_str().unwrap_or_default().to_string())),
                    Some(other) => {
                        errs.push(format!("{}.content_type: give a type (`application/pdf`) or `{{ column: <column with the type> }}`, not {}", at, other));
                        None
                    }
                };
                Kind::File { from, name: opt_text(o, "name", at, errs), content_type }
            }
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
                keys_only(o, &["from", "sql", "where", "id", "id_prefix", "created_at", "updated_at", "version", "fields", "drop", "uses", "skip", "documents"], &at, &mut errs);
                let mut documents = vec![];
                match o.get("documents") {
                    None | Some(Value::Null) => {}
                    Some(Value::Object(d)) => {
                        for (dname, dv) in d {
                            let dat = format!("{}.documents.{}", at, dname);
                            let Some(dm) = dv.as_object() else {
                                errs.push(format!("{}: must be a mapping such as {{ final_when: \"status != 'DRAFT'\", field: legacy_pdf }}", dat));
                                continue;
                            };
                            keys_only(dm, &["final_when", "field", "file"], &dat, &mut errs);
                            let doc = DocMap { final_when: opt_text(dm, "final_when", &dat, &mut errs), field: opt_text(dm, "field", &dat, &mut errs), file: opt_text(dm, "file", &dat, &mut errs) };
                            if doc.field.is_some() && doc.file.is_some() {
                                errs.push(format!("{}: give `field` (a file field of the record) or `file` (a column with a path), not both", dat));
                            }
                            documents.push((dname.clone(), doc));
                        }
                    }
                    Some(other) => errs.push(format!("{}.documents: must be a mapping of document: {{ final_when, field | file }}, not {}", at, other)),
                }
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
                    uses: text_list(o.get("uses"), &format!("{}.uses", at), &mut errs),
                    skip,
                    documents,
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
    /// Per entity with a `where:`: the query without it (verify looks there
    /// for the source rows of `--also` records).
    pub unfiltered: BTreeMap<String, String>,
}

fn field_type(edef: &Value, f: &str) -> String {
    edef.pointer(&format!("/fields/{}/type", f)).and_then(|t| t.as_str()).unwrap_or("text").to_string()
}

fn columns_of(fm: &FieldMap) -> Vec<String> {
    match &fm.kind {
        Kind::Column(c) => vec![c.clone()],
        Kind::Ref { column, .. } => vec![column.clone()],
        Kind::File { from, name, content_type } => {
            let ct = match content_type {
                Some(Given::Column(c)) => Some(c.clone()),
                _ => None,
            };
            std::iter::once(from.column().to_string()).chain(name.clone()).chain(ct).collect()
        }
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
        // what the entity's own SQL (`sql:`, `where:`) names: the tables it reads count as read,
        // and the columns it reads count as carried
        let mut named: HashSet<String> = HashSet::new();
        if let From::Sql(q) = &em.from {
            named.extend(sql_names(q));
        }
        if let Some(w) = &em.filter {
            named.extend(sql_names(w));
        }
        let names = |n: &str| named.contains(n) || named.contains(&n.to_lowercase());
        for t in tables.keys() {
            // a PostgreSQL table in `public` is named `orders` in the schema, and may be written `public.orders`
            if names(t) || names(&format!("public.{}", t)) {
                used_tables.insert(t.clone());
            }
        }
        if !em.uses.is_empty() && !matches!(em.from, From::Sql(_)) {
            errs.push(format!("{}.uses: goes with `sql:` (a `from:` table is read already)", at));
        }
        for t in &em.uses {
            if tables.contains_key(t) {
                used_tables.insert(t.clone());
            } else {
                errs.push(format!("{}.uses: the source has no table `{}`", at, t));
            }
        }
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
                Kind::File { from, .. } => {
                    if ty != "file" {
                        errs.push(format!("{}.{}: `file` fills a file field, and {}.{} is {}", at, fat, em.entity, fname, ty));
                    }
                    if files_dir.is_none() && matches!(from, FileFrom::Path(_)) {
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
        // documents already issued: a document that is kept, a final_when on the record, a file field or a path column
        for (dname, dm) in &em.documents {
            let dat = format!("{}.documents.{}", at, dname);
            match edef.pointer(&format!("/documents/{}", dname)) {
                None => errs.push(format!("{}: {} has no document `{}`", dat, em.entity, dname)),
                Some(d) if d.get("freeze_on").is_none() => errs.push(format!("{}: `{}` has no `freeze_on`, so it is never kept", dat, dname)),
                _ => {}
            }
            if let Some(src) = &dm.final_when {
                match keelson_expr::parse(src) {
                    Err(e) => errs.push(format!("{}.final_when: `{}` does not parse: {}", dat, src, e.0)),
                    Ok(ast) => {
                        for p in keelson_expr::paths(&ast) {
                            let f = p[0].as_str();
                            if !matches!(f, "null" | "true" | "false" | "id") && edef.pointer(&format!("/fields/{}", f)).is_none() {
                                errs.push(format!("{}.final_when: `{}` is not a stored field of {} (final_when reads the record as the map makes it)", dat, f, em.entity));
                            }
                        }
                    }
                }
            }
            if let Some(f) = &dm.field {
                if field_type(edef, f) != "file" || edef.pointer(&format!("/fields/{}", f)).is_none() {
                    errs.push(format!("{}.field: `{}` is not a file field of {}", dat, f, em.entity));
                } else if !em.fields.iter().any(|(n, _)| n == f) {
                    errs.push(format!("{}.field: the map does not fill {}.{}", dat, em.entity, f));
                }
            }
            if let Some(c) = &dm.file {
                need(c, &format!("documents.{}.file", dname), &mut errs);
                if files_dir.is_none() {
                    errs.push(format!("{}.file: files are read from --files-dir; give it", dat));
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
        let unmapped: Vec<&String> = cols.iter().filter(|c| !used.contains(*c) && !names(c)).collect();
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
            if em.filter.is_some() {
                plan.unfiltered.insert(em.entity.clone(), base.clone());
            }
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
    /// Files whose bytes came from the source itself (`file: { base64: .. }`,
    /// `file: { bytes: .. }`), by the path their record's file spec names.
    pub blobs: HashMap<String, Vec<u8>>,
}

impl Made {
    /// The bytes of a file a record names: from the source itself, else from
    /// `files_dir`.
    pub fn read_file(&self, files_dir: Option<&Path>, rel: &str) -> Result<Vec<u8>, String> {
        match self.blobs.get(rel) {
            Some(b) => Ok(b.clone()),
            None => crate::import_cli::read_under(files_dir, rel),
        }
    }
}

/// Where the bytes of the n-th file read from the source are kept: a path no
/// real file under --files-dir is expected to have.
fn blob_path(n: usize) -> String {
    format!(".keelson-source-bytes/{}", n)
}

/// The largest file read from the source's own bytes: the server's upload cap
/// (KEELSON_MAX_UPLOAD_MB, 10 MB by default).
fn max_file_bytes() -> usize {
    let mb: f64 = std::env::var("KEELSON_MAX_UPLOAD_MB").ok().and_then(|v| v.trim().parse().ok()).filter(|n: &f64| *n > 0.0).unwrap_or(10.0);
    (mb * 1024.0 * 1024.0) as usize
}

/// What bytes really are, for the kinds of file a migration is likely to
/// carry (the image types an asset may be, PDF, GIF).
fn sniff(b: &[u8]) -> Option<&'static str> {
    if let Some(m) = keelson_core::assets::sniff(b) {
        return Some(m);
    }
    if b.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}

fn ext_of(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "text/csv" => "csv",
        _ => return None,
    })
}

/// A file field's bytes from a column of the row: the bytes, their type and a
/// warning (a declared type the bytes are not). The type is what the bytes are
/// when they are a kind Keelson recognises (PNG, JPEG, WebP, GIF, PDF), else
/// the declared one (`content_type:`, or a `data:` URL's), else none (the
/// import goes by the name's extension).
#[allow(clippy::type_complexity)]
fn source_bytes(v: &Val, from: &FileFrom, declared: Option<String>, max: usize) -> Result<(Vec<u8>, Option<String>, Option<String>), String> {
    let too_big = |n: usize| format!("the file is {:.1} MB, larger than the {:.1} MB limit (KEELSON_MAX_UPLOAD_MB)", n as f64 / 1048576.0, max as f64 / 1048576.0);
    let mut declared = declared;
    let bytes = match from {
        FileFrom::Bytes(_) => match v {
            Val::Bytes(b) => b.clone(),
            other => return Err(format!("`bytes:` reads binary data (bytea, BLOB), and the column holds {}; for base64 text use `base64:`", if matches!(other, Val::Text(_)) { "text" } else { "another type" })),
        },
        _ => {
            let raw = v.text().unwrap_or_default();
            let mut s = raw.trim();
            // a data: URL carries its type
            if let Some(rest) = s.strip_prefix("data:") {
                let Some((head, body)) = rest.split_once(',') else { return Err("a `data:` URL with no `,`".to_string()) };
                let Some(mime) = head.strip_suffix(";base64") else { return Err("a `data:` URL that is not base64".to_string()) };
                if declared.is_none() && !mime.is_empty() {
                    declared = Some(mime.to_string());
                }
                s = body;
            }
            let clean: String = s.chars().filter(|c| !c.is_whitespace()).collect();
            if clean.len() / 4 * 3 > max + 3 {
                return Err(too_big(clean.len() / 4 * 3));
            }
            let clean = clean.replace('-', "+").replace('_', "/");
            if clean.len() % 4 == 1 {
                return Err("is not base64".to_string());
            }
            keelson_core::assets::unbase64(&clean).ok_or("is not base64")?
        }
    };
    if bytes.is_empty() {
        return Err("the file is empty".to_string());
    }
    if bytes.len() > max {
        return Err(too_big(bytes.len()));
    }
    let declared = declared.map(|d| keelson_core::files::clean_mime(&d)).filter(|d| d != "application/octet-stream");
    let (mime, warning) = match (sniff(&bytes), declared) {
        (Some(s), Some(d)) if s != d => (Some(s.to_string()), Some(format!("the content type given is {}, but the bytes are {}; stored as {}", d, s, s))),
        (Some(s), _) => (Some(s.to_string()), None),
        (None, d) => (d, None),
    };
    Ok((bytes, mime, warning))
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
/// `only`: make just these records (entity -> ids), from the rows read.
#[allow(clippy::too_many_arguments)]
pub fn make(m: &MapFile, contract: &Value, src: &mut Source, plan: &Plan, extra_ids: &HashMap<String, HashSet<String>>, existing: &dyn Fn(&str) -> HashSet<String>, files_dir: Option<&Path>, only: Option<&HashMap<String, HashSet<String>>>) -> Made {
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
                if only.is_none() {
                    made.errors.push(format!("{} from {} row {}: the key ({}) is empty", em.entity, table, n + 1, idcols.join(", ")));
                }
                continue;
            };
            let at = format!("{} from {} `{}`", em.entity, table, key);
            let id = format!("{}{}", em.id_prefix, key);
            if let Some(only) = only {
                if !only.get(&em.entity).map(|s| s.contains(&id)).unwrap_or(false) {
                    continue;
                }
            }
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
                    Kind::File { from, name, content_type } => match extract(&get(from.column()), fm) {
                        Ok(Val::Null) => Ok(None),
                        // empty base64 text: no file
                        Ok(v) if matches!(from, FileFrom::Base64(_)) && v.text().map(|t| t.trim().is_empty()).unwrap_or(true) => Ok(None),
                        // the bytes are in the row: kept in memory, named by a path of their own
                        Ok(v) if !matches!(from, FileFrom::Path(_)) => {
                            let declared = match content_type {
                                Some(Given::Fixed(t)) => Some(t.clone()),
                                Some(Given::Column(c)) => get(c).text().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()),
                                None => None,
                            };
                            match source_bytes(&v, from, declared, max_file_bytes()) {
                                Ok((bytes, mime, warning)) => {
                                    if let Some(w) = warning {
                                        made.warnings.push(format!("{}: {}: {}", at, fname, w));
                                    }
                                    let path = blob_path(made.blobs.len());
                                    let given_name = name.as_ref().and_then(|nc| get(nc).text()).map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                                    let file_name = given_name.unwrap_or_else(|| match mime.as_deref().and_then(ext_of) {
                                        Some(ext) => format!("{}.{}", fname, ext),
                                        None => fname.clone(),
                                    });
                                    let mut spec = json!({"file": path, "name": file_name});
                                    if let Some(m) = mime {
                                        spec["content_type"] = json!(m);
                                    }
                                    made.blobs.insert(path, bytes);
                                    let multiple = fdef.get("multiple") == Some(&Value::Bool(true));
                                    Ok(Some(if multiple { json!([spec]) } else { spec }))
                                }
                                Err(e) if fm.missing == Missing::Null => {
                                    made.warnings.push(format!("{}: {}: {}; left out", at, fname, e));
                                    Ok(None)
                                }
                                Err(e) => Err(format!("{} (missing: null leaves it out)", e)),
                            }
                        }
                        Ok(v) => {
                            let paths: Vec<String> = match &v {
                                Val::Json(J::Arr(a)) => a.iter().filter_map(|x| if let J::Str(s) = x { Some(s.clone()) } else { None }).collect(),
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
                                // a type from a column; an empty one leaves the import to go by the name's extension
                                let ct = match content_type {
                                    Some(Given::Fixed(t)) => Some(t.clone()),
                                    Some(Given::Column(c)) => get(c).text().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()),
                                    None => None,
                                };
                                if let Some(ct) = ct {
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
            // documents already issued in the old system: kept as final
            let mut docs = JMap::new();
            for (dname, dm) in &em.documents {
                let fin = match &dm.final_when {
                    None => Ok(true),
                    Some(src) => {
                        let rec = Value::Object(data.clone());
                        match keelson_expr::parse(src).and_then(|e| keelson_expr::eval(&e, &keelson_engine::bindings(edef, &rec))) {
                            Ok(Value::Bool(b)) => Ok(b),
                            Ok(Value::Null) => Ok(false),
                            Ok(other) => Err(format!("documents.{}.final_when must give true or false, and gave {}", dname, other)),
                            Err(e) => Err(format!("documents.{}.final_when: {}", dname, e.0)),
                        }
                    }
                };
                match fin {
                    Ok(false) => {}
                    Ok(true) => {
                        let mut d = json!({"final": true});
                        if let Some(f) = &dm.field {
                            if data.get(f).map(|v| !v.is_null()).unwrap_or(false) {
                                d["field"] = json!(f);
                            } else {
                                made.warnings.push(format!("{}: document {} is final but {} holds no file; it is drawn from the record at import and kept", at, dname, f));
                            }
                        }
                        if let Some(c) = &dm.file {
                            match get(c).text().map(|p| p.trim().trim_start_matches('/').to_string()).filter(|p| !p.is_empty()) {
                                Some(p) => {
                                    d["file"] = json!(p);
                                }
                                None => made.warnings.push(format!("{}: document {} is final but `{}` is empty; it is drawn from the record at import and kept", at, dname, c)),
                            }
                        }
                        docs.insert(dname.clone(), d);
                    }
                    Err(e) => made.errors.push(format!("{}: {}", at, e)),
                }
            }
            line.insert("data".into(), Value::Object(data));
            if !docs.is_empty() {
                line.insert("documents".into(), Value::Object(docs));
            }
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

/// A constant of the map (YAML) as a source value.
fn json_val(v: &Value) -> Val {
    j_val(&J::of_value(v))
}

/// A value inside a json column as a source value. A whole number that fits
/// is an integer; any other number stays as written (`1020.00`), so it is
/// converted exactly and copied to text as it was.
fn j_val(v: &J) -> Val {
    match v {
        J::Null => Val::Null,
        J::Bool(b) => Val::Bool(*b),
        J::Num(n) => match n.parse::<i64>() {
            Ok(i) if i.to_string() == *n => Val::Int(i),
            _ => Val::Json(v.clone()),
        },
        J::Str(s) => Val::Text(s.clone()),
        other => Val::Json(other.clone()),
    }
}

/// A JSON number as a decimal: exactly, from its digits.
fn dec_of_num(n: &str) -> Option<Dec> {
    Dec::parse(n).or_else(|| n.parse::<f64>().ok().and_then(Dec::of_f64))
}

/// The column's value, after `path` (into json), `join` (a list into text)
/// and `trim`.
fn extract(v: &Val, fm: &FieldMap) -> Result<Val, String> {
    let mut v = v.clone();
    if !fm.path.is_empty() {
        let j = match &v {
            Val::Null => return Ok(Val::Null),
            Val::Json(j) => j.clone(),
            // json held as text (SQLite, CSV): read with its numbers as written
            other => match J::parse(&other.text().unwrap_or_default()) {
                Some(j) => j,
                None => return Err(format!("`path` reads into JSON, and {:?} is not JSON", other.text().unwrap_or_default())),
            },
        };
        let mut cur = Some(&j);
        for p in &fm.path {
            cur = cur.and_then(|c| c.get(p));
        }
        v = cur.map(j_val).unwrap_or(Val::Null);
    }
    if let Some(sep) = &fm.join {
        v = match v {
            Val::Json(J::Arr(a)) => {
                let parts: Vec<String> = a
                    .iter()
                    .filter(|x| **x != J::Null)
                    .map(|x| match x {
                        J::Str(s) => s.clone(),
                        other => other.text(),
                    })
                    .collect();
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
                Val::Json(J::Num(n)) => dec_of_num(n).ok_or_else(|| format!("{} is not a number", n))?,
                Val::Json(J::Str(s)) => Dec::parse(s).ok_or_else(|| format!("{:?} is not a number", s))?,
                Val::Json(j) => return Err(format!("{} is not a number", j.text())),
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
                // json copied as text: compact, numbers exactly as the source wrote them
                Val::Json(j) if conv != Some("text") => match j {
                    J::Str(s) => s.clone(),
                    other => other.text(),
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
        assert_eq!(convert(Val::Json(J::of_value(&json!({"a": 1}))), &col, "text", None).unwrap(), Some(json!("{\"a\":1}")));
        assert_eq!(convert(Val::Dec("7.50".into()), &col, "text", None).unwrap(), Some(json!("7.5")));
    }

    #[test]
    fn numbers_inside_json_are_never_rounded() {
        let col = fm(Kind::Column("x".into()));
        let doc = Val::Json(J::parse("{\"total\": 1020.00, \"big\": 12345678901234567890, \"lines\": [{\"p\": 0.10}]}").unwrap());
        // copied as JSON text: exactly as the source wrote it
        assert_eq!(convert(doc.clone(), &col, "text", None).unwrap(), Some(json!("{\"total\":1020.00,\"big\":12345678901234567890,\"lines\":[{\"p\":0.10}]}")));
        let at = |p: &str| {
            let mut f = fm(Kind::Column("x".into()));
            f.path = p.split('.').map(String::from).collect();
            extract(&doc, &f).unwrap()
        };
        // a number read with `path`: to text as written, to a number exactly (or refused)
        assert_eq!(convert(at("total"), &col, "text", None).unwrap(), Some(json!("1020.00")));
        assert_eq!(convert(at("big"), &col, "text", None).unwrap(), Some(json!("12345678901234567890")));
        assert_eq!(convert(at("total"), &col, "money", None).unwrap(), Some(json!(1020)));
        assert_eq!(convert(at("lines.0.p"), &col, "money", None).unwrap(), Some(json!(0.1)));
        assert!(convert(at("big"), &col, "number", None).is_err(), "20 digits do not fit a JSON number exactly: refused, not rounded");
        // json held as text (SQLite, CSV) is read the same way
        let mut f = fm(Kind::Column("x".into()));
        f.path = vec!["big".into()];
        assert_eq!(extract(&Val::Text("{\"big\": 12345678901234567890}".into()), &f).unwrap().text().as_deref(), Some("12345678901234567890"));
        let mut j = fm(Kind::Column("x".into()));
        j.join = Some(",".into());
        assert_eq!(extract(&Val::Json(J::parse("[1.50, \"a\", null, 2]").unwrap()), &j).unwrap(), Val::Text("1.50,a,2".into()));
    }

    #[test]
    fn paths_joins_templates_and_maps() {
        let mut f = fm(Kind::Column("meta".into()));
        f.path = vec!["terms".into(), "days".into()];
        assert_eq!(extract(&Val::Json(J::of_value(&json!({"terms": {"days": 30}}))), &f).unwrap(), Val::Int(30));
        assert_eq!(extract(&Val::Text("{\"terms\": {\"days\": 14}}".into()), &f).unwrap(), Val::Int(14), "json held as text");
        let mut j = fm(Kind::Column("tags".into()));
        j.join = Some("\n".into());
        assert_eq!(extract(&Val::Json(J::of_value(&json!(["a", "b"]))), &j).unwrap(), Val::Text("a\nb".into()));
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
    fn file_bytes_from_the_source_are_decoded_sized_and_sniffed() {
        let png = b"\x89PNG\r\n\x1a\nrest of the image".to_vec();
        let b64 = keelson_core::assets::base64(&png);
        let b = FileFrom::Base64("c".into());
        // base64 split over lines, the type sniffed from the bytes
        let wrapped = format!("{}\n{}", &b64[..10], &b64[10..]);
        assert_eq!(source_bytes(&Val::Text(wrapped), &b, None, 1000).unwrap(), (png.clone(), Some("image/png".into()), None));
        // a data: URL; a declared type the bytes are not: the bytes win, with a warning
        let (_, mime, warn) = source_bytes(&Val::Text(format!("data:image/jpeg;base64,{}", b64)), &b, None, 1000).unwrap();
        assert_eq!(mime.as_deref(), Some("image/png"));
        assert!(warn.unwrap().contains("given is image/jpeg, but the bytes are image/png"));
        // bytes Keelson does not recognise keep the declared type (or none)
        let txt = Val::Text(keelson_core::assets::base64(b"hello"));
        assert_eq!(source_bytes(&txt, &b, Some("text/plain; charset=utf-8".into()), 1000).unwrap().1.as_deref(), Some("text/plain"));
        assert_eq!(source_bytes(&txt, &b, None, 1000).unwrap().1, None);
        // too big, not base64, empty, text where bytes are expected
        assert!(source_bytes(&Val::Text(b64.clone()), &b, None, 10).unwrap_err().contains("larger than"));
        assert!(source_bytes(&Val::Bytes(png.clone()), &FileFrom::Bytes("c".into()), None, 10).unwrap_err().contains("larger than"));
        assert!(source_bytes(&Val::Text("!!!!".into()), &b, None, 1000).unwrap_err().contains("not base64"));
        assert!(source_bytes(&Val::Text("".into()), &b, None, 1000).unwrap_err().contains("empty"));
        assert!(source_bytes(&Val::Text(b64), &FileFrom::Bytes("c".into()), None, 1000).unwrap_err().contains("use `base64:`"));
        assert_eq!(source_bytes(&Val::Bytes(b"%PDF-1.4".to_vec()), &FileFrom::Bytes("c".into()), None, 1000).unwrap().1.as_deref(), Some("application/pdf"));
        // the map's shape
        let m = parse("entities:\n  C:\n    from: c\n    fields:\n      a: { file: { base64: x }, content_type: { column: m } }\n      b: { file: { bytes: y }, name: n }\n").unwrap();
        assert!(matches!(&m.entities[0].fields[0].1.kind, Kind::File { from: FileFrom::Base64(c), content_type: Some(Given::Column(t)), .. } if c == "x" && t == "m"));
        let e = parse("entities:\n  C:\n    from: c\n    fields:\n      a: { file: { base64: x, bytes: y } }\n      b: { file: x, content_type: { col: m } }\n").unwrap_err().join("\n");
        assert!(e.contains("fields.a.file: give one column") && e.contains("fields.b.content_type: give a type"), "{}", e);
    }

    #[test]
    fn the_names_a_query_reads() {
        let n = sql_names("SELECT q.*, d.Customer_ID, x AS alias, \"Odd Name\" AS \"Shown\", sales.orders.total, 'not_a_table' s, $$ hidden $$ /* gone */ -- gone too\nFROM quotations q JOIN [br] ON $1 = E'it''s' WHERE a::text = 'b' AND z = ANY(ARRAY[(SELECT v FROM arr_tbl)])");
        for want in ["q", "d", "customer_id", "d.customer_id", "x", "Odd Name", "sales.orders.total", "sales", "orders", "total", "quotations", "br", "a", "text", "s", "arr_tbl", "v"] {
            assert!(n.contains(want), "{} missing from {:?}", want, n);
        }
        for not in ["alias", "Shown", "not_a_table", "hidden", "gone", "too", "it"] {
            assert!(!n.contains(not), "{} in {:?}", not, n);
        }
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
