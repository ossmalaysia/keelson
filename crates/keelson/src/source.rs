//! The system being moved off (docs/migrate.md): a PostgreSQL database, a
//! SQLite file or a folder of CSV files, always opened read-only.
//!
//! - PostgreSQL: the session default is `READ ONLY`, everything runs in one
//!   `READ ONLY, REPEATABLE READ` transaction (one consistent snapshot) that
//!   the server confirms before anything is read, and it is rolled back at the
//!   end. Every query, the map's own `sql:` included, is sent as a subquery of
//!   a `SELECT`, one statement at a time, so it cannot end that transaction.
//! - SQLite: opened with SQLITE_OPEN_READ_ONLY (a missing file is an error,
//!   never created) and `PRAGMA query_only`.
//! - CSV: each `<table>.csv` is read into an in-memory SQLite table of text
//!   columns (header row = column names, an empty cell = NULL); the files are
//!   only read.
//!
//! Values come back typed ([`Val`]): numeric columns as their exact decimal
//! text, timestamps as ISO 8601, json as JSON.
use serde_json::{json, Map, Value};
use std::path::Path;

/// A JSON value of the source with every number kept exactly as written
/// (`1020.00`, a 20-digit id): parsing into `serde_json::Value` would turn
/// them into floats. Object keys keep their order.
#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    /// The number as written in the JSON text.
    Num(String),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    /// Reads JSON text; `None` when it is not one JSON value.
    pub fn parse(s: &str) -> Option<J> {
        let b = s.as_bytes();
        let mut i = 0;
        let v = json_value(s, b, &mut i, 0)?;
        skip_ws(b, &mut i);
        (i == b.len()).then_some(v)
    }

    /// Compact JSON text, numbers exactly as they were written.
    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Num(n) => out.push_str(n),
            J::Str(s) => out.push_str(&Value::String(s.clone()).to_string()),
            J::Arr(a) => {
                out.push('[');
                for (n, x) in a.iter().enumerate() {
                    if n > 0 {
                        out.push(',');
                    }
                    x.write(out);
                }
                out.push(']');
            }
            J::Obj(o) => {
                out.push('{');
                for (n, (k, x)) in o.iter().enumerate() {
                    if n > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    x.write(out);
                }
                out.push('}');
            }
        }
    }

    /// A JSON value (a constant of the map) as a source value.
    pub fn of_value(v: &Value) -> J {
        match v {
            Value::Null => J::Null,
            Value::Bool(b) => J::Bool(*b),
            Value::Number(n) => J::Num(n.to_string()),
            Value::String(s) => J::Str(s.clone()),
            Value::Array(a) => J::Arr(a.iter().map(J::of_value).collect()),
            Value::Object(o) => J::Obj(o.iter().map(|(k, v)| (k.clone(), J::of_value(v))).collect()),
        }
    }

    /// One step of a `path`: a key of an object or an index of a list.
    pub fn get(&self, step: &str) -> Option<&J> {
        match self {
            J::Obj(o) => o.iter().rev().find(|(k, _)| k == step).map(|(_, v)| v),
            J::Arr(a) => step.parse::<usize>().ok().and_then(|i| a.get(i)),
            _ => None,
        }
    }
}

/// Deepest nesting read; deeper JSON is refused rather than overflowing the stack.
const MAX_JSON_DEPTH: usize = 256;

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\n' | b'\r') {
        *i += 1;
    }
}

fn json_string(s: &str, b: &[u8], i: &mut usize) -> Option<String> {
    let start = *i;
    *i += 1; // the opening quote
    while *i < b.len() {
        match b[*i] {
            b'\\' => *i += 2,
            b'"' => {
                *i += 1;
                return serde_json::from_str::<String>(s.get(start..*i)?).ok();
            }
            _ => *i += 1,
        }
    }
    None
}

fn json_value(s: &str, b: &[u8], i: &mut usize, depth: usize) -> Option<J> {
    if depth > MAX_JSON_DEPTH {
        return None;
    }
    skip_ws(b, i);
    match *b.get(*i)? {
        b'"' => json_string(s, b, i).map(J::Str),
        b'{' => {
            *i += 1;
            let mut o = vec![];
            skip_ws(b, i);
            if b.get(*i) == Some(&b'}') {
                *i += 1;
                return Some(J::Obj(o));
            }
            loop {
                skip_ws(b, i);
                if b.get(*i) != Some(&b'"') {
                    return None;
                }
                let k = json_string(s, b, i)?;
                skip_ws(b, i);
                if b.get(*i) != Some(&b':') {
                    return None;
                }
                *i += 1;
                o.push((k, json_value(s, b, i, depth + 1)?));
                skip_ws(b, i);
                match b.get(*i)? {
                    b',' => *i += 1,
                    b'}' => {
                        *i += 1;
                        return Some(J::Obj(o));
                    }
                    _ => return None,
                }
            }
        }
        b'[' => {
            *i += 1;
            let mut a = vec![];
            skip_ws(b, i);
            if b.get(*i) == Some(&b']') {
                *i += 1;
                return Some(J::Arr(a));
            }
            loop {
                a.push(json_value(s, b, i, depth + 1)?);
                skip_ws(b, i);
                match b.get(*i)? {
                    b',' => *i += 1,
                    b']' => {
                        *i += 1;
                        return Some(J::Arr(a));
                    }
                    _ => return None,
                }
            }
        }
        b't' if s[*i..].starts_with("true") => {
            *i += 4;
            Some(J::Bool(true))
        }
        b'f' if s[*i..].starts_with("false") => {
            *i += 5;
            Some(J::Bool(false))
        }
        b'n' if s[*i..].starts_with("null") => {
            *i += 4;
            Some(J::Null)
        }
        b'-' | b'0'..=b'9' => {
            let start = *i;
            while *i < b.len() && matches!(b[*i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                *i += 1;
            }
            let n = &s[start..*i];
            // the JSON number grammar, checked by serde_json; the text is kept as it is
            serde_json::from_str::<serde_json::Number>(n).ok()?;
            Some(J::Num(n.to_string()))
        }
        _ => None,
    }
}

/// One value read from the source.
#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    /// An exact decimal (PostgreSQL `numeric`), as written: `1020.00`.
    Dec(String),
    Text(String),
    /// json / jsonb (and PostgreSQL arrays), numbers exactly as written.
    Json(J),
    /// `YYYY-MM-DD`
    Date(String),
    /// A date and time with its zone, ISO 8601.
    At(String),
    /// A date and time with no zone (`timestamp without time zone`).
    Naive(String),
    Bytes(Vec<u8>),
}

impl Val {
    pub fn is_null(&self) -> bool {
        matches!(self, Val::Null)
    }
    /// The value as text, as a person would write it (`None` for NULL).
    pub fn text(&self) -> Option<String> {
        Some(match self {
            Val::Null => return None,
            Val::Bool(b) => b.to_string(),
            Val::Int(i) => i.to_string(),
            Val::Float(f) => f.to_string(),
            Val::Dec(s) | Val::Text(s) | Val::Date(s) | Val::At(s) | Val::Naive(s) => s.clone(),
            Val::Json(J::Str(s)) => s.clone(),
            Val::Json(v) => v.text(),
            Val::Bytes(b) => String::from_utf8_lossy(b).to_string(),
        })
    }
}

/// A column of a query or table.
#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    /// The source's own type name (`numeric`, `timestamptz`, `TEXT`, ...).
    pub ty: String,
}

/// The rows of a query.
#[derive(Debug, Default)]
pub struct Rows {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Val>>,
}

impl Rows {
    pub fn index(&self, column: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == column)
    }
}

pub enum Source {
    Postgres(postgres::Client),
    /// A SQLite file (`csv: false`) or a folder of CSV files loaded into memory.
    Sqlite { conn: rusqlite::Connection, csv: bool },
}

/// `postgres://...`, `env:NAME` (the location is read from that environment
/// variable, so it never appears on a command line), a SQLite file, or a
/// folder of CSV files.
pub fn resolve(spec: &str) -> Result<String, String> {
    if let Some(name) = spec.strip_prefix("env:") {
        return std::env::var(name).ok().filter(|v| !v.is_empty()).ok_or_else(|| format!("the environment variable {} is not set", name));
    }
    Ok(spec.to_string())
}

/// How a source is shown in messages: never its URL (it may hold a password).
pub fn describe(spec: &str) -> String {
    if spec.starts_with("env:") {
        return spec.to_string();
    }
    if crate::backends::is_postgres_url(spec) {
        return "the PostgreSQL source".to_string();
    }
    spec.to_string()
}

impl Source {
    pub fn open(spec: &str) -> Result<Source, String> {
        let target = resolve(spec)?;
        let target = target.trim();
        if crate::backends::is_postgres_url(target) {
            return open_postgres(target);
        }
        // what the messages call it: never the value of an environment variable (it may hold a password)
        let shown = describe(spec);
        let p = Path::new(target);
        if p.is_dir() {
            return open_csv(p);
        }
        if !p.is_file() {
            return Err(format!("{}: no such file or folder (give a postgres:// URL, env:NAME, a SQLite file or a folder of CSV files)", shown));
        }
        let mut head = [0u8; 16];
        let is_sqlite = std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head)).map(|_| &head == b"SQLite format 3\0").unwrap_or(false);
        if !is_sqlite {
            return Err(format!("{} is not a SQLite database (for CSV files, give the folder that holds them)", shown));
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = rusqlite::Connection::open_with_flags(p, flags).map_err(|e| format!("cannot open {}: {}", shown, e))?;
        conn.execute_batch("PRAGMA query_only = ON").map_err(|e| e.to_string())?;
        Ok(Source::Sqlite { conn, csv: false })
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Source::Postgres(_) => "postgres",
            Source::Sqlite { csv: false, .. } => "sqlite",
            Source::Sqlite { csv: true, .. } => "csv",
        }
    }

    /// Ends the read-only transaction (PostgreSQL). Nothing was written.
    pub fn close(self) {
        if let Source::Postgres(mut c) = self {
            let _ = c.batch_execute("ROLLBACK");
        }
    }

    /// `SELECT *` of a table, its name quoted (`schema.table` for PostgreSQL
    /// tables outside `public`).
    pub fn table_sql(&self, table: &str) -> String {
        let quoted: Vec<String> = match self {
            Source::Postgres(_) => table.splitn(2, '.').map(quote).collect(),
            Source::Sqlite { .. } => vec![quote(table)],
        };
        format!("SELECT * FROM {}", quoted.join("."))
    }

    /// Runs `f` so that, on PostgreSQL, a query the server refuses does not
    /// abort the read-only transaction for the queries after it.
    fn guarded<T>(&mut self, f: impl FnOnce(&mut Source) -> Result<T, String>) -> Result<T, String> {
        if let Source::Postgres(c) = self {
            c.batch_execute("SAVEPOINT keelson_q").map_err(pg_err)?;
        }
        let r = f(self);
        if let Source::Postgres(c) = self {
            let undo = if r.is_ok() { "RELEASE SAVEPOINT keelson_q" } else { "ROLLBACK TO SAVEPOINT keelson_q; RELEASE SAVEPOINT keelson_q" };
            c.batch_execute(undo).map_err(pg_err)?;
        }
        r
    }

    /// The columns a query returns, without reading its rows.
    pub fn columns(&mut self, sql: &str) -> Result<Vec<Column>, String> {
        let sql = clean_sql(sql)?;
        self.guarded(|s| s.columns_unguarded(&sql))
    }

    fn columns_unguarded(&mut self, sql: &str) -> Result<Vec<Column>, String> {
        match self {
            Source::Postgres(c) => {
                let st = c.prepare(&format!("SELECT * FROM ({}) AS _src LIMIT 0", sql)).map_err(pg_err)?;
                Ok(st.columns().iter().map(|c| Column { name: c.name().to_string(), ty: pg_type(c.type_()) }).collect())
            }
            Source::Sqlite { conn, .. } => {
                let st = conn.prepare(&format!("SELECT * FROM ({}) AS _src LIMIT 0", sql)).map_err(|e| e.to_string())?;
                Ok(st.column_names().iter().map(|n| Column { name: n.to_string(), ty: String::new() }).collect())
            }
        }
    }

    /// Every row of a query (a `SELECT`; anything else is refused).
    pub fn query(&mut self, sql: &str) -> Result<Rows, String> {
        let sql = clean_sql(sql)?;
        self.guarded(|s| s.query_unguarded(&sql))
    }

    fn query_unguarded(&mut self, sql: &str) -> Result<Rows, String> {
        let columns = self.columns_unguarded(sql)?;
        let mut names = std::collections::HashSet::new();
        for c in &columns {
            if !names.insert(c.name.clone()) {
                return Err(format!("the query returns two columns named `{}`; give them different names with AS", c.name));
            }
        }
        match self {
            Source::Postgres(c) => {
                if columns.is_empty() {
                    return Ok(Rows { columns, rows: vec![] });
                }
                // every value as JSON text: numeric keeps its digits, timestamps are ISO 8601
                let list: Vec<String> = columns.iter().map(|c| format!("to_json(_src.{})::text", quote(&c.name))).collect();
                let rows = c.query(&format!("SELECT {} FROM ({}) AS _src", list.join(", "), sql), &[]).map_err(pg_err)?;
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    let mut vals = Vec::with_capacity(columns.len());
                    for (i, col) in columns.iter().enumerate() {
                        let raw: Option<String> = r.get(i);
                        vals.push(match raw {
                            None => Val::Null,
                            Some(t) => pg_val(&col.ty, &t),
                        });
                    }
                    out.push(vals);
                }
                Ok(Rows { columns, rows: out })
            }
            Source::Sqlite { conn, .. } => {
                let mut st = conn.prepare(&format!("SELECT * FROM ({}) AS _src", sql)).map_err(|e| e.to_string())?;
                if !st.readonly() {
                    return Err("only a query that reads (SELECT) may be used".to_string());
                }
                let n = st.column_count();
                let mut rows = st.query([]).map_err(|e| e.to_string())?;
                let mut out = vec![];
                while let Some(r) = rows.next().map_err(|e| e.to_string())? {
                    let mut vals = Vec::with_capacity(n);
                    for i in 0..n {
                        vals.push(match r.get_ref(i).map_err(|e| e.to_string())? {
                            rusqlite::types::ValueRef::Null => Val::Null,
                            rusqlite::types::ValueRef::Integer(v) => Val::Int(v),
                            rusqlite::types::ValueRef::Real(v) => Val::Float(v),
                            rusqlite::types::ValueRef::Text(t) => Val::Text(String::from_utf8_lossy(t).to_string()),
                            rusqlite::types::ValueRef::Blob(b) => Val::Bytes(b.to_vec()),
                        });
                    }
                    out.push(vals);
                }
                Ok(Rows { columns, rows: out })
            }
        }
    }

    /// A single value (the first column of the first row) of a query.
    pub fn scalar(&mut self, sql: &str) -> Result<Val, String> {
        let r = self.query(sql)?;
        Ok(r.rows.into_iter().next().and_then(|row| row.into_iter().next()).unwrap_or(Val::Null))
    }

    /// What is in the source: tables, columns and their types, keys, enum
    /// values, row counts and, for columns whose values repeat (statuses,
    /// types, currencies), the distinct values with their counts.
    pub fn inspect(&mut self, samples: bool) -> Result<Value, String> {
        let mut tables = self.schema()?;
        for t in tables.iter_mut() {
            let name = t["name"].as_str().unwrap_or("").to_string();
            let from = self.table_sql(&name);
            let rows = match self.scalar(&format!("SELECT COUNT(*) FROM ({}) AS t", from))? {
                Val::Int(n) => n,
                other => other.text().and_then(|s| s.parse().ok()).unwrap_or(0),
            };
            t["rows"] = json!(rows);
            if !samples || rows == 0 {
                continue;
            }
            let cols = t["columns"].as_array().cloned().unwrap_or_default();
            let mut out_cols = vec![];
            for mut c in cols {
                let cname = c["name"].as_str().unwrap_or("").to_string();
                let ty = c["type"].as_str().unwrap_or("").to_lowercase();
                if textual(&ty) || c.get("enum").is_some() {
                    let q = match self {
                        Source::Postgres(_) => format!("SELECT {c}::text AS v, COUNT(*) AS n FROM ({from}) AS t WHERE {c} IS NOT NULL GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 21", c = quote(&cname)),
                        Source::Sqlite { .. } => format!("SELECT CAST({c} AS TEXT) AS v, COUNT(*) AS n FROM ({from}) AS t WHERE {c} IS NOT NULL GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 21", c = quote(&cname)),
                    };
                    let r = self.query(&q)?;
                    let distinct = r.rows.len() as i64;
                    let short = r.rows.iter().all(|row| row[0].text().map(|s| s.chars().count() <= 64).unwrap_or(true));
                    let repeats = r.rows.iter().any(|row| matches!(&row[1], Val::Int(n) if *n > 1) || matches!(&row[1], Val::Dec(s) if s != "1"));
                    if distinct <= 20 && short && (repeats || c.get("enum").is_some()) {
                        c["values"] = Value::Array(r.rows.iter().map(|row| json!({"value": row[0].text(), "count": count(&row[1])})).collect());
                    }
                }
                if matches!(self, Source::Postgres(_)) && (ty == "json" || ty == "jsonb") {
                    let q = format!(
                        "SELECT k, COUNT(*) FROM ({from}) AS t, jsonb_object_keys(CASE WHEN jsonb_typeof(t.{c}::jsonb) = 'object' THEN t.{c}::jsonb ELSE '{{}}'::jsonb END) AS k GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 50",
                        c = quote(&cname)
                    );
                    let r = self.query(&q)?;
                    c["json_keys"] = Value::Array(r.rows.iter().map(|row| json!(row[0].text())).collect());
                }
                out_cols.push(c);
            }
            t["columns"] = Value::Array(out_cols);
        }
        Ok(json!({"source": self.kind(), "tables": tables}))
    }

    /// Tables and views with their columns and keys (no counts, no values).
    pub fn schema(&mut self) -> Result<Vec<Value>, String> {
        match self {
            Source::Postgres(_) => self.pg_schema(),
            Source::Sqlite { .. } => self.sqlite_schema(),
        }
    }

    fn pg_schema(&mut self) -> Result<Vec<Value>, String> {
        let Source::Postgres(c) = self else { return Ok(vec![]) };
        let mut enums: Map<String, Value> = Map::new();
        for r in c.query("SELECT t.typname::text, e.enumlabel::text FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid ORDER BY t.typname, e.enumsortorder", &[]).map_err(pg_err)? {
            let (t, v): (String, String) = (r.get(0), r.get(1));
            enums.entry(t).or_insert_with(|| json!([])).as_array_mut().unwrap().push(json!(v));
        }
        let mut tables: Vec<Value> = vec![];
        let q = "SELECT CASE WHEN table_schema = 'public' THEN table_name::text ELSE table_schema || '.' || table_name END, table_type::text FROM information_schema.tables
                 WHERE table_schema NOT IN ('pg_catalog', 'information_schema') AND table_schema NOT LIKE 'pg_toast%' ORDER BY 1";
        for r in c.query(q, &[]).map_err(pg_err)? {
            let (name, kind): (String, String) = (r.get(0), r.get(1));
            tables.push(json!({"name": name, "kind": if kind == "VIEW" { "view" } else { "table" }, "columns": [], "primary_key": [], "foreign_keys": []}));
        }
        let q = "SELECT CASE WHEN table_schema = 'public' THEN table_name::text ELSE table_schema || '.' || table_name END, column_name::text,
                        CASE WHEN data_type = 'USER-DEFINED' THEN udt_name::text WHEN data_type = 'ARRAY' THEN udt_name::text ELSE data_type::text END,
                        is_nullable::text, udt_name::text
                 FROM information_schema.columns WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, ordinal_position";
        for r in c.query(q, &[]).map_err(pg_err)? {
            let (t, col, ty, nullable, udt): (String, String, String, String, String) = (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
            let Some(tv) = tables.iter_mut().find(|x| x["name"] == t) else { continue };
            let mut cv = json!({"name": col, "type": ty, "nullable": nullable == "YES"});
            if let Some(vals) = enums.get(&udt) {
                cv["enum"] = vals.clone();
            }
            tv["columns"].as_array_mut().unwrap().push(cv);
        }
        let q = "SELECT c.conrelid::regclass::text, c.contype::text,
                    (SELECT string_agg(a.attname::text, ',' ORDER BY k.o) FROM unnest(c.conkey) WITH ORDINALITY AS k(n, o) JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.n),
                    CASE WHEN c.contype = 'f' THEN c.confrelid::regclass::text END,
                    (SELECT string_agg(a.attname::text, ',' ORDER BY k.o) FROM unnest(c.confkey) WITH ORDINALITY AS k(n, o) JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.n)
                 FROM pg_constraint c JOIN pg_namespace ns ON ns.oid = c.connamespace
                 WHERE c.contype IN ('p', 'f') AND ns.nspname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2, 3";
        for r in c.query(q, &[]).map_err(pg_err)? {
            let (t, kind, cols, target, tcols): (String, String, Option<String>, Option<String>, Option<String>) = (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
            let t = t.trim_matches('"').to_string();
            let Some(tv) = tables.iter_mut().find(|x| x["name"] == t) else { continue };
            let split = |s: Option<String>| -> Vec<String> { s.unwrap_or_default().split(',').filter(|x| !x.is_empty()).map(String::from).collect() };
            if kind == "p" {
                tv["primary_key"] = json!(split(cols));
            } else {
                tv["foreign_keys"].as_array_mut().unwrap().push(json!({"columns": split(cols), "table": target.unwrap_or_default().trim_matches('"'), "references": split(tcols)}));
            }
        }
        Ok(tables)
    }

    fn sqlite_schema(&mut self) -> Result<Vec<Value>, String> {
        let Source::Sqlite { conn, csv } = self else { return Ok(vec![]) };
        let mut tables = vec![];
        let names: Vec<(String, String)> = {
            let mut st = conn.prepare("SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name").map_err(|e| e.to_string())?;
            let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?;
            it.collect::<Result<_, _>>().map_err(|e| e.to_string())?
        };
        for (name, kind) in names {
            let mut cols = vec![];
            let mut pk: Vec<(i64, String)> = vec![];
            {
                let mut st = conn.prepare(&format!("PRAGMA table_info({})", quote(&name))).map_err(|e| e.to_string())?;
                let it = st.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(5)?))).map_err(|e| e.to_string())?;
                for x in it {
                    let (col, ty, notnull, pkn) = x.map_err(|e| e.to_string())?;
                    if pkn > 0 {
                        pk.push((pkn, col.clone()));
                    }
                    let ty = if *csv { "text".to_string() } else { ty };
                    cols.push(json!({"name": col, "type": ty, "nullable": notnull == 0 && pkn == 0}));
                }
            }
            pk.sort();
            let mut fks: Vec<Value> = vec![];
            {
                let mut st = conn.prepare(&format!("PRAGMA foreign_key_list({})", quote(&name))).map_err(|e| e.to_string())?;
                let it = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?))).map_err(|e| e.to_string())?;
                let mut by_id: std::collections::BTreeMap<i64, (String, Vec<String>, Vec<String>)> = Default::default();
                for x in it {
                    let (id, table, from, to) = x.map_err(|e| e.to_string())?;
                    let e = by_id.entry(id).or_insert_with(|| (table, vec![], vec![]));
                    e.1.push(from);
                    if let Some(t) = to {
                        e.2.push(t);
                    }
                }
                for (_, (table, from, to)) in by_id {
                    fks.push(json!({"columns": from, "table": table, "references": to}));
                }
            }
            tables.push(json!({"name": name, "kind": kind, "columns": cols, "primary_key": pk.into_iter().map(|p| p.1).collect::<Vec<_>>(), "foreign_keys": fks}));
        }
        Ok(tables)
    }
}

fn count(v: &Val) -> i64 {
    match v {
        Val::Int(n) => *n,
        other => other.text().and_then(|s| s.parse().ok()).unwrap_or(0),
    }
}

/// Text-like column types, whose distinct values are worth listing.
fn textual(ty: &str) -> bool {
    let t = ty.to_lowercase();
    t.is_empty() || t.contains("char") || t.contains("text") || t == "user-defined" || t == "citext" || t == "string"
}

/// A query from a map file: one statement, no trailing `;`.
fn clean_sql(sql: &str) -> Result<String, String> {
    let s = sql.trim().trim_end_matches(';').trim();
    if s.is_empty() {
        return Err("the query is empty".to_string());
    }
    Ok(s.to_string())
}

pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn pg_err(e: postgres::Error) -> String {
    match e.as_db_error() {
        Some(d) => format!("{} ({})", d.message(), d.code().code()),
        None => e.to_string(),
    }
}

fn pg_type(t: &postgres::types::Type) -> String {
    match t.kind() {
        postgres::types::Kind::Array(_) => "array".to_string(),
        postgres::types::Kind::Enum(_) => format!("enum:{}", t.name()),
        _ => t.name().to_string(),
    }
}

/// A value PostgreSQL gave as JSON text (`to_json(col)::text`), by column type.
fn pg_val(ty: &str, raw: &str) -> Val {
    let parsed = || serde_json::from_str::<Value>(raw).unwrap_or_else(|_| Value::String(raw.to_string()));
    let string = || match parsed() {
        Value::String(s) => s,
        other => other.to_string(),
    };
    match ty {
        "int2" | "int4" | "int8" | "oid" => raw.parse().map(Val::Int).unwrap_or_else(|_| Val::Text(string())),
        "float4" | "float8" => match parsed() {
            Value::Number(n) => Val::Float(n.as_f64().unwrap_or(0.0)),
            other => Val::Text(other.as_str().unwrap_or("").to_string()),
        },
        // the digits exactly as stored (`1020.00`); "NaN" comes quoted
        "numeric" => {
            if raw.starts_with('"') {
                Val::Text(string())
            } else {
                Val::Dec(raw.to_string())
            }
        }
        "bool" => Val::Bool(raw == "true"),
        // numbers inside stay exactly as written (`1020.00`, 20-digit ids)
        "json" | "jsonb" | "array" => J::parse(raw).map(Val::Json).unwrap_or_else(|| Val::Text(raw.to_string())),
        "date" => Val::Date(string()),
        "timestamptz" => Val::At(string()),
        "timestamp" => Val::Naive(string()),
        "bytea" => {
            let s = string();
            let hex = s.strip_prefix("\\x").unwrap_or(&s);
            let bytes: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(|i| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok())).collect();
            bytes.map(Val::Bytes).unwrap_or(Val::Text(s))
        }
        _ => Val::Text(string()),
    }
}

fn open_postgres(url: &str) -> Result<Source, String> {
    let mut c = crate::backends::pg_connect(url).map_err(|e| format!("cannot open the PostgreSQL source: {}", e))?;
    c.batch_execute("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY; SET TIME ZONE 'UTC'; BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").map_err(pg_err)?;
    let ro: String = c.query_one("SHOW transaction_read_only", &[]).map_err(pg_err)?.get(0);
    if ro != "on" {
        let _ = c.batch_execute("ROLLBACK");
        return Err("refusing to read: the PostgreSQL server did not make the transaction read-only".to_string());
    }
    Ok(Source::Postgres(c))
}

fn open_csv(dir: &Path) -> Result<Source, String> {
    let conn = rusqlite::Connection::open_in_memory().map_err(|e| e.to_string())?;
    let mut entries: Vec<_> = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {}", dir.display(), e))?.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    entries.sort();
    let mut any = false;
    for p in entries {
        if p.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("csv")) != Some(true) {
            continue;
        }
        let table = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let text = std::fs::read_to_string(&p).map_err(|e| format!("cannot read {}: {}", p.display(), e))?;
        let rows = parse_csv(&text).map_err(|e| format!("{}: {}", p.display(), e))?;
        let mut it = rows.into_iter();
        let header = it.next().unwrap_or_default();
        if header.is_empty() || header.iter().any(|h| h.trim().is_empty()) {
            return Err(format!("{}: the first row must name every column", p.display()));
        }
        let mut seen = std::collections::HashSet::new();
        for h in &header {
            if !seen.insert(h.trim()) {
                return Err(format!("{}: column `{}` appears twice in the header", p.display(), h.trim()));
            }
        }
        let cols: Vec<String> = header.iter().map(|h| format!("{} TEXT", quote(h.trim()))).collect();
        conn.execute_batch(&format!("CREATE TABLE {} ({})", quote(&table), cols.join(", "))).map_err(|e| format!("{}: {}", p.display(), e))?;
        let marks: Vec<String> = (1..=header.len()).map(|i| format!("?{}", i)).collect();
        let mut st = conn.prepare(&format!("INSERT INTO {} VALUES ({})", quote(&table), marks.join(", "))).map_err(|e| e.to_string())?;
        for (n, row) in it.enumerate() {
            if row.len() == 1 && row[0].is_empty() {
                continue; // a blank line
            }
            if row.len() != header.len() {
                return Err(format!("{}: row {} has {} cells, the header has {}", p.display(), n + 2, row.len(), header.len()));
            }
            let vals: Vec<Option<String>> = row.into_iter().map(|c| if c.is_empty() { None } else { Some(c) }).collect();
            st.execute(rusqlite::params_from_iter(vals)).map_err(|e| e.to_string())?;
        }
        any = true;
    }
    if !any {
        return Err(format!("{} holds no .csv files", dir.display()));
    }
    conn.execute_batch("PRAGMA query_only = ON").map_err(|e| e.to_string())?;
    Ok(Source::Sqlite { conn, csv: true })
}

/// RFC 4180 CSV: comma separated, `"` quotes (a doubled `""` inside is one
/// quote), line breaks inside quotes kept, CRLF or LF, a leading BOM ignored.
pub fn parse_csv(text: &str) -> Result<Vec<Vec<String>>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = vec![];
    let mut row = vec![];
    let mut cell = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    let mut line = 1;
    let mut started = false;
    while let Some(c) = chars.next() {
        started = true;
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = false,
                '\n' => {
                    line += 1;
                    cell.push(c);
                }
                _ => cell.push(c),
            }
            continue;
        }
        match c {
            '"' if cell.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut cell)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                line += 1;
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                started = false;
            }
            _ => cell.push(c),
        }
    }
    if quoted {
        return Err(format!("a quoted cell is not closed (line {})", line));
    }
    if started {
        row.push(cell);
        rows.push(row);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_cells_quotes_and_line_breaks() {
        let r = parse_csv("\u{feff}id,name,note\r\n1,\"Acme, Inc\",\"say \"\"hi\"\"\nthere\"\n2,Beta,\n").unwrap();
        assert_eq!(r, vec![vec!["id", "name", "note"], vec!["1", "Acme, Inc", "say \"hi\"\nthere"], vec!["2", "Beta", ""]]);
        assert!(parse_csv("a,\"b\n").is_err());
        assert_eq!(parse_csv("a,b").unwrap(), vec![vec!["a", "b"]]);
    }

    #[test]
    fn postgres_values_by_type() {
        assert_eq!(pg_val("numeric", "1020.00"), Val::Dec("1020.00".into()));
        assert_eq!(pg_val("timestamptz", "\"2025-01-05T02:00:00.123456+00:00\""), Val::At("2025-01-05T02:00:00.123456+00:00".into()));
        assert_eq!(pg_val("timestamp", "\"2025-01-05T10:00:00\""), Val::Naive("2025-01-05T10:00:00".into()));
        assert_eq!(pg_val("int8", "42"), Val::Int(42));
        assert_eq!(pg_val("enum:st", "\"sent\""), Val::Text("sent".into()));
        assert_eq!(pg_val("jsonb", "{\"a\": [1]}"), Val::Json(J::of_value(&json!({"a": [1]}))));
        assert_eq!(pg_val("bytea", "\"\\\\x6869\""), Val::Bytes(b"hi".to_vec()));
    }

    #[test]
    fn json_numbers_are_kept_exactly_as_written() {
        let raw = "{\"total\": 1020.00, \"id\": 12345678901234567890, \"neg\": -0.5e-3, \"s\": \"a\\\"b\\u00e9\", \"l\": [1, true, null, {}], \"e\": []}";
        let j = J::parse(raw).unwrap();
        assert_eq!(j.text(), "{\"total\":1020.00,\"id\":12345678901234567890,\"neg\":-0.5e-3,\"s\":\"a\\\"bé\",\"l\":[1,true,null,{}],\"e\":[]}");
        assert_eq!(j.get("total"), Some(&J::Num("1020.00".into())));
        assert_eq!(j.get("l").and_then(|l| l.get("1")), Some(&J::Bool(true)));
        assert_eq!(serde_json::from_str::<Value>(&j.text()).unwrap(), serde_json::from_str::<Value>(raw).unwrap(), "still the same JSON");
        for bad in ["", "{", "[1,]", "{\"a\" 1}", "01", "+1", "1 2", "\"open", "nul", "[1e]"] {
            assert_eq!(J::parse(bad), None, "{:?}", bad);
        }
        assert!(J::parse(&"[".repeat(300)).is_none(), "too deep is refused, not a stack overflow");
        assert_eq!(pg_val("jsonb", "{\"a\": 1020.00}").text(), Some("{\"a\":1020.00}".into()));
    }

    #[test]
    fn a_source_location_is_never_shown() {
        assert_eq!(describe("postgres://u:secret@h/db"), "the PostgreSQL source");
        assert_eq!(describe("env:LEGACY_URL"), "env:LEGACY_URL");
    }
}
