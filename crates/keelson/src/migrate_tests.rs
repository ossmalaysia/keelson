//! Moving an existing app onto Keelson (docs/migrate.md), end to end: a
//! legacy database (PostgreSQL in Docker, SQLite, CSV) is inspected,
//! imported through a map, verified, exported and imported again.
//!
//! The PostgreSQL tests run when KEELSON_TEST_POSTGRES points at a server
//! (`postgres://postgres@127.0.0.1:5434`); each test makes its own databases
//! there and drops them afterwards. Without it they print a note and pass.
use crate::source::{Source, Val};
use serde_json::Value;
use std::path::PathBuf;

/// A scratch folder, removed afterwards.
pub struct Dir(pub PathBuf);
impl Dir {
    pub fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("keelson-mig-{}-{}-{}", tag, std::process::id(), keelson_core::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    pub fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
    pub fn s(&self, rel: &str) -> String {
        self.path(rel).to_string_lossy().to_string()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A database of its own on the test PostgreSQL server, dropped afterwards.
pub struct PgDb {
    pub url: String,
    admin: String,
    name: String,
}
impl PgDb {
    pub fn new(tag: &str) -> Option<PgDb> {
        let base = std::env::var("KEELSON_TEST_POSTGRES").or_else(|_| std::env::var("KEELSON_TEST_PG_URL")).ok().filter(|v| !v.is_empty())?;
        let id = keelson_core::new_id().replace('-', "");
        // the random end of the id: its start is a timestamp, the same for tests begun in one millisecond
        let name = format!("kmig_{}_{}_{}", tag, std::process::id(), &id[id.len() - 12..]);
        let (admin, url) = crate::test_support::pg_urls(&base, &name);
        let mut c = crate::backends::pg_connect(&admin).expect("connect to KEELSON_TEST_POSTGRES");
        c.batch_execute(&format!("CREATE DATABASE {}", name)).unwrap();
        Some(PgDb { url, admin, name })
    }
    pub fn exec(&self, sql: &str) {
        let mut c = crate::backends::pg_connect(&self.url).unwrap();
        c.batch_execute(sql).unwrap_or_else(|e| panic!("{}: {:?}", sql, e));
    }
    pub fn count(&self, sql: &str) -> i64 {
        let mut c = crate::backends::pg_connect(&self.url).unwrap();
        c.query_one(sql, &[]).unwrap().get(0)
    }
}
impl Drop for PgDb {
    fn drop(&mut self) {
        if let Ok(mut c) = crate::backends::pg_connect(&self.admin) {
            let _ = c.batch_execute(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name));
        }
    }
}

pub fn skip_note(test: &str) {
    eprintln!("{}: KEELSON_TEST_POSTGRES is not set; the PostgreSQL part did not run", test);
}

/// The legacy app, PostgreSQL flavour: customers, deals linked to them,
/// quotations with an enum status, a number and a json column, lines with
/// exact decimals.
pub const LEGACY_PG: &str = r#"
CREATE TYPE quote_status AS ENUM ('draft', 'sent', 'won', 'lost');
CREATE TABLE customers (
  id serial PRIMARY KEY,
  name text NOT NULL,
  code varchar(10) NOT NULL UNIQUE,
  email text,
  tier text NOT NULL DEFAULT 'standard',
  created_at timestamptz NOT NULL,
  updated_at timestamptz NOT NULL
);
CREATE TABLE deals (
  id serial PRIMARY KEY,
  customer_id int NOT NULL REFERENCES customers(id),
  title text NOT NULL,
  stage text NOT NULL,
  amount numeric(12,2),
  opened_on date,
  created_at timestamptz NOT NULL
);
CREATE TABLE quotations (
  id uuid PRIMARY KEY,
  deal_id int NOT NULL REFERENCES deals(id),
  number text,
  status quote_status NOT NULL,
  meta jsonb,
  pdf_key text,
  sent_at timestamp,
  created_at timestamptz NOT NULL,
  updated_at timestamptz NOT NULL
);
CREATE TABLE quotation_lines (
  id bigserial PRIMARY KEY,
  quotation_id uuid NOT NULL REFERENCES quotations(id),
  description text NOT NULL,
  qty numeric(10,3) NOT NULL,
  unit_price numeric(12,2) NOT NULL,
  deleted boolean NOT NULL DEFAULT false
);
INSERT INTO customers VALUES
  (1, 'Acme Sdn Bhd', 'ACME', 'ops@acme.example', 'gold', '2024-01-05 10:00:00.250+08', '2025-06-01 00:00:00+00'),
  (2, 'Beta Trading', 'BETA', NULL, 'standard', '2024-02-01 09:00:00+08', '2024-02-01 09:00:00+08'),
  (3, 'Gamma Works', 'GAMMA', 'hi@gamma.example', 'standard', '2024-03-01 09:00:00+08', '2024-03-01 09:00:00+08');
INSERT INTO deals VALUES
  (10, 1, 'Laptops', 'open', 12500.50, '2025-01-10', '2025-01-10 08:00:00+08'),
  (11, 1, 'Servers', 'won', 99000.00, '2025-02-01', '2025-02-01 08:00:00+08'),
  (12, 2, 'Printers', 'lost', NULL, NULL, '2025-03-01 08:00:00+08');
INSERT INTO quotations VALUES
  ('6f1c0000-0000-4000-8000-000000000001', 10, 'ACME-2025-Q0041', 'sent', '{"terms": {"days": 30}, "currency": "MYR"}', 'q/q41.pdf', '2025-01-12 15:30:00', '2025-01-11 08:00:00+08', '2025-01-12 15:30:00+08'),
  ('6f1c0000-0000-4000-8000-000000000002', 11, 'ACME-2025-Q0042', 'won', '{"terms": {"days": 14}, "currency": "SGD"}', NULL, NULL, '2025-02-02 08:00:00+08', '2025-02-05 08:00:00+08'),
  ('6f1c0000-0000-4000-8000-000000000003', 12, NULL, 'draft', NULL, NULL, NULL, '2025-03-02 08:00:00+08', '2025-03-02 08:00:00+08');
INSERT INTO quotation_lines (quotation_id, description, qty, unit_price, deleted) VALUES
  ('6f1c0000-0000-4000-8000-000000000001', 'Laptop 14"', 10.000, 1150.05, false),
  ('6f1c0000-0000-4000-8000-000000000001', 'Bag', 10.000, 100.00, false),
  ('6f1c0000-0000-4000-8000-000000000001', 'Old line', 1.000, 1.00, true),
  ('6f1c0000-0000-4000-8000-000000000002', 'Server', 2.500, 39600.00, false),
  ('6f1c0000-0000-4000-8000-000000000003', 'Printer', 3.000, 0.10, false);
"#;

/// The same app as a SQLite file (no enums, decimals as REAL or TEXT).
pub const LEGACY_SQLITE: &str = r#"
CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, code TEXT NOT NULL UNIQUE, email TEXT, tier TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE deals (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id), title TEXT NOT NULL, stage TEXT NOT NULL, amount NUMERIC, opened_on TEXT, created_at TEXT NOT NULL);
INSERT INTO customers VALUES (1, 'Acme Sdn Bhd', 'ACME', 'ops@acme.example', 'gold', '2024-01-05T10:00:00+08:00', '2025-06-01T00:00:00Z');
INSERT INTO customers VALUES (2, 'Beta Trading', 'BETA', NULL, 'standard', '2024-02-01T09:00:00+08:00', '2024-02-01T09:00:00+08:00');
INSERT INTO customers VALUES (3, 'Gamma Works', 'GAMMA', 'hi@gamma.example', 'standard', '2024-03-01T09:00:00+08:00', '2024-03-01T09:00:00+08:00');
INSERT INTO deals VALUES (10, 1, 'Laptops', 'open', 12500.50, '2025-01-10', '2025-01-10T08:00:00+08:00');
INSERT INTO deals VALUES (11, 1, 'Servers', 'won', '99000.00', '2025-02-01', '2025-02-01T08:00:00+08:00');
INSERT INTO deals VALUES (12, 2, 'Printers', 'lost', NULL, NULL, '2025-03-01T08:00:00+08:00');
"#;

pub fn sqlite_file(dir: &Dir, name: &str, sql: &str) -> String {
    let p = dir.s(name);
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(sql).unwrap();
    p
}

fn table<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["tables"].as_array().unwrap().iter().find(|t| t["name"] == name).unwrap_or_else(|| panic!("no table {} in {}", name, v))
}
fn column<'a>(t: &'a Value, name: &str) -> &'a Value {
    t["columns"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("no column {} in {}", name, t))
}

#[test]
fn inspect_a_sqlite_file() {
    let d = Dir::new("inspect-lite");
    let path = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    let mut src = Source::open(&path).unwrap();
    assert_eq!(src.kind(), "sqlite");
    let v = src.inspect(true).unwrap();
    let deals = table(&v, "deals");
    assert_eq!(deals["rows"], 3);
    assert_eq!(deals["primary_key"], serde_json::json!(["id"]));
    assert_eq!(deals["foreign_keys"][0], serde_json::json!({"columns": ["customer_id"], "table": "customers", "references": ["id"]}));
    assert_eq!(column(deals, "amount")["type"], "NUMERIC");
    assert_eq!(column(deals, "title")["nullable"], false);
    // values that repeat are listed; unique ones (names) are not
    let tier = column(table(&v, "customers"), "tier");
    assert_eq!(tier["values"], serde_json::json!([{"value": "standard", "count": 2}, {"value": "gold", "count": 1}]));
    assert!(column(table(&v, "customers"), "name").get("values").is_none());
    let text = crate::source_cli::summary(&v, "legacy.db");
    assert!(text.contains("deals (3 rows, key id)") && text.contains("link customer_id -> customers(id)"), "{}", text);
    src.close();
}

#[test]
fn a_sqlite_source_is_never_written() {
    let d = Dir::new("ro-lite");
    let path = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    let before = std::fs::read(&path).unwrap();
    let mut src = Source::open(&path).unwrap();
    for bad in ["DELETE FROM customers", "UPDATE customers SET name = 'x'", "SELECT 1; DELETE FROM customers"] {
        assert!(src.query(bad).is_err(), "{} must be refused", bad);
    }
    assert_eq!(src.query("SELECT * FROM customers").unwrap().rows.len(), 3);
    src.close();
    assert_eq!(std::fs::read(&path).unwrap(), before, "the file is unchanged");
    // a file that is not there is not created
    assert!(Source::open(&d.s("missing.db")).is_err());
    assert!(!d.path("missing.db").exists());
}

#[test]
fn inspect_and_read_a_postgres_database_read_only() {
    let Some(pg) = PgDb::new("inspect") else { return skip_note("inspect_and_read_a_postgres_database_read_only") };
    pg.exec(LEGACY_PG);
    let mut src = Source::open(&pg.url).unwrap();
    assert_eq!(src.kind(), "postgres");
    let v = src.inspect(true).unwrap();
    let q = table(&v, "quotations");
    assert_eq!(q["rows"], 3);
    assert_eq!(column(q, "status")["enum"], serde_json::json!(["draft", "sent", "won", "lost"]));
    assert_eq!(column(q, "meta")["json_keys"], serde_json::json!(["currency", "terms"]));
    assert_eq!(q["foreign_keys"][0], serde_json::json!({"columns": ["deal_id"], "table": "deals", "references": ["id"]}));
    assert_eq!(column(table(&v, "quotation_lines"), "unit_price")["type"], "numeric");
    assert_eq!(column(table(&v, "customers"), "tier")["values"][0], serde_json::json!({"value": "standard", "count": 2}));

    // values keep their exact form
    let r = src.query("SELECT unit_price, qty, deleted FROM quotation_lines ORDER BY id").unwrap();
    assert_eq!(r.rows[0], vec![Val::Dec("1150.05".into()), Val::Dec("10.000".into()), Val::Bool(false)]);
    let r = src.query("SELECT created_at, sent_at, meta FROM quotations ORDER BY number").unwrap();
    assert_eq!(r.rows[0][0], Val::At("2025-01-11T00:00:00+00:00".into()));
    assert_eq!(r.rows[0][1], Val::Naive("2025-01-12T15:30:00".into()));
    assert_eq!(r.rows[0][2], Val::Json(crate::source::J::of_value(&serde_json::json!({"terms": {"days": 30}, "currency": "MYR"}))));

    src.close();
    // nothing that writes gets through, and the transaction cannot be left
    for bad in ["DELETE FROM customers", "UPDATE customers SET name = 'x' RETURNING *", "COMMIT", "SELECT 1; DELETE FROM customers", "WITH d AS (DELETE FROM customers RETURNING *) SELECT * FROM d", "SELECT * FROM customers FOR UPDATE"] {
        let mut src = Source::open(&pg.url).unwrap();
        assert!(src.query(bad).is_err(), "{} must be refused", bad);
        src.close();
    }
    assert_eq!(pg.count("SELECT COUNT(*) FROM customers"), 3, "the source is unchanged");
}

// ------------------------------------------------------------ import through a map

pub const CONTRACT: &str = r#"
app: { name: sales, timezone: "+08:00" }
entities:
  Customer:
    fields:
      name: { type: text, required: true }
      code: { type: text, required: true, unique: true }
      email: { type: email }
      tier: { type: enum, values: [STANDARD, GOLD] }
  Deal:
    fields:
      customer: { type: ref, entity: Customer, required: true }
      title: { type: text, required: true }
      stage: { type: enum, values: [OPEN, WON, LOST] }
      amount: { type: money }
      opened_on: { type: date }
  Quotation:
    fields:
      number: { type: text, numbering: { pattern: "{customer.code}-{yyyy}-Q{seq:4}", on: send } }
      customer: { type: ref, entity: Customer, required: true }
      deal: { type: ref, entity: Deal, required: true }
      status: { type: enum, values: [DRAFT, SENT, ACCEPTED, LOST] }
      currency: { type: enum, values: [MYR, SGD] }
      payment_days: { type: number }
      pdf: { type: file, accept: [pdf] }
      sent_at: { type: datetime }
    computed:
      total: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: amount } }
    lifecycle:
      field: status
      initial: DRAFT
      states: [DRAFT, SENT, ACCEPTED, LOST]
      transitions:
        - { name: send, from: [DRAFT], to: SENT }
        - { name: accept, from: [SENT], to: ACCEPTED }
  QuotationLine:
    fields:
      quotation: { type: ref, entity: Quotation, required: true }
      description: { type: text, required: true }
      label: { type: text }
      qty: { type: number }
      unit_price: { type: money }
    computed:
      amount: { type: money, expr: "qty * unit_price" }
  Note:
    fields:
      customer: { type: ref, entity: Customer }
      text: { type: text }
  Ticket:
    fields:
      customer: { type: ref, entity: Customer }
      subject: { type: text }
      opened_at: { type: datetime }
      priority: { type: enum, values: [LOW, HIGH] }
      channel: { type: text }
      source: { type: text }
      attachments: { type: file, multiple: true }
"#;

/// The map for the legacy app; `deleted_filter` is how the source says "this
/// line was not removed" (a SQL condition, so it differs per source).
pub fn legacy_map(deleted_filter: &str) -> String {
    format!(
        r#"
timezone: "+08:00"
entities:
  Customer:
    from: customers
    id_prefix: "cus_"
    created_at: created_at
    updated_at: updated_at
    fields:
      name: name
      code: code
      email: email
      tier: {{ column: tier, map: {{ standard: STANDARD, gold: GOLD }} }}
  Deal:
    from: deals
    id_prefix: "deal_"
    created_at: created_at
    fields:
      customer: {{ ref: Customer, column: customer_id }}
      title: title
      stage: {{ column: stage, map: {{ open: OPEN, won: WON, lost: LOST }} }}
      amount: amount
      opened_on: opened_on
  Quotation:
    sql: "SELECT q.*, d.customer_id FROM quotations q JOIN deals d ON d.id = q.deal_id"
    id: id
    created_at: created_at
    updated_at: updated_at
    fields:
      number: number
      customer: {{ ref: Customer, column: customer_id }}
      deal: {{ ref: Deal, column: deal_id }}
      status: {{ column: status, map: {{ draft: DRAFT, sent: SENT, won: ACCEPTED, lost: LOST }} }}
      currency: {{ column: meta, path: currency }}
      payment_days: {{ column: meta, path: terms.days }}
      pdf: {{ file: pdf_key, content_type: application/pdf }}
      sent_at: sent_at
  QuotationLine:
    from: quotation_lines
    where: "{deleted_filter}"
    id_prefix: "line_"
    fields:
      quotation: {{ ref: Quotation, column: quotation_id }}
      description: description
      label: {{ template: "{{description}} x{{qty}}" }}
      qty: qty
      unit_price: unit_price
    drop: [deleted]
verify:
  - {{ entity: QuotationLine, sum: unit_price }}
  - {{ entity: QuotationLine, sum: unit_price, by: quotation }}
  - {{ entity: Quotation, count: true, by: status }}
  - {{ name: lines total in the source, entity: QuotationLine, sum: unit_price, source_sql: "SELECT SUM(unit_price) FROM quotation_lines WHERE {deleted_filter}" }}
"#
    )
}

/// A Keelson workspace in a scratch folder: contract, map, files to import.
pub struct Ws {
    pub dir: Dir,
    pub db: String,
}

impl Ws {
    pub fn new(tag: &str, map: &str) -> Ws {
        let dir = Dir::new(tag);
        std::fs::write(dir.path("contract.yaml"), CONTRACT).unwrap();
        std::fs::write(dir.path("map.yaml"), map).unwrap();
        std::fs::create_dir_all(dir.path("legacy-files/q")).unwrap();
        std::fs::write(dir.path("legacy-files/q/q41.pdf"), b"%PDF-1.4 quotation 41").unwrap();
        let db = dir.s("keelson.db");
        Ws { dir, db }
    }
    /// Another Keelson database (a PostgreSQL URL or a file) for the same contract.
    pub fn with_db(mut self, db: &str) -> Ws {
        if crate::backends::is_postgres_url(db) {
            // a PostgreSQL workspace keeps its files in KEELSON_DATA_DIR/files: a scratch folder, never the repository
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| std::env::set_var("KEELSON_DATA_DIR", std::env::temp_dir().join(format!("keelson-mig-pgdata-{}", std::process::id()))));
        }
        self.db = db.to_string();
        self
    }
    /// `keelson export --out <out>`: the report.
    pub fn export(&self, out: &std::path::Path) -> Value {
        crate::export_cli::run(&self.app(), None, out).unwrap_or_else(|e| panic!("export: {}", e))
    }
    /// `keelson import <records.jsonl> --files-dir <dir>`: the exit code.
    pub fn import_jsonl(&self, file: &std::path::Path, files_dir: &std::path::Path) -> i32 {
        let rest = self.args(&[file.to_string_lossy().to_string(), "--files-dir".into(), files_dir.to_string_lossy().to_string()]);
        crate::import_cli::main(&rest)
    }
    /// Every record of every entity, with each file's bytes as a checksum in
    /// place of its id (ids of files are new after an import), and the
    /// numbering series.
    pub fn snapshot(&self) -> std::collections::BTreeMap<String, Value> {
        use sha2::Digest;
        let app = self.app();
        let mut out = std::collections::BTreeMap::new();
        for ent in app.contract["entities"].as_object().unwrap().keys() {
            let mut st = app.db.prepare(&format!("SELECT id, data, version, created_at, updated_at FROM \"{}\"", ent)).unwrap();
            let rows: Vec<(String, String, i64, String, String)> = st.query_map(keelson_core::params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(|r| r.unwrap()).collect();
            for (id, data, version, created, updated) in rows {
                let mut data: Value = serde_json::from_str(&data).unwrap();
                for (_, v) in data.as_object_mut().unwrap().iter_mut() {
                    let fix = |m: &mut Value| {
                        if let Some(fid) = m.get("id").and_then(|x| x.as_str()).map(String::from) {
                            let bytes = app.files.as_deref().unwrap().read(&fid).unwrap();
                            m["id"] = serde_json::json!(sha2::Sha256::digest(&bytes).iter().map(|b| format!("{:02x}", b)).collect::<String>());
                        }
                    };
                    match v {
                        Value::Object(_) => fix(v),
                        Value::Array(a) => a.iter_mut().filter(|x| x.is_object()).for_each(fix),
                        _ => {}
                    }
                }
                out.insert(format!("{}/{}", ent, id), serde_json::json!({"data": data, "version": version, "created_at": created, "updated_at": updated}));
            }
        }
        let mut st = app.db.prepare("SELECT entity, field, series, last FROM _sequences").unwrap();
        for r in st.query_map(keelson_core::params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?))).unwrap() {
            let (e, f, s, n) = r.unwrap();
            out.insert(format!("_sequences/{}.{}/{}", e, f, s), serde_json::json!(n));
        }
        out
    }
    pub fn args(&self, extra: &[String]) -> Vec<String> {
        let db_flag = if crate::backends::is_postgres_url(&self.db) { "--database-url" } else { "--db" };
        let mut v: Vec<String> = vec!["--contract".into(), self.dir.s("contract.yaml"), db_flag.into(), self.db.clone()];
        v.extend(extra.iter().cloned());
        v
    }
    pub fn map_args(&self, from: &str, extra: &[&str]) -> Vec<String> {
        let mut e: Vec<String> = vec!["--from".into(), from.into(), "--map".into(), self.dir.s("map.yaml"), "--files-dir".into(), self.dir.s("legacy-files")];
        e.extend(extra.iter().map(|s| s.to_string()));
        self.args(&e)
    }
    /// `import --verify`: the report (PASS or FAIL), or what stopped it.
    pub fn verify(&self, from: &str, extra: &[&str]) -> Result<Value, Vec<String>> {
        let mut e = vec!["--verify"];
        e.extend_from_slice(extra);
        let rest = self.map_args(from, &e);
        let args = crate::import_cli::parse_args(&rest).unwrap();
        crate::verify::run(&args, &rest).map_err(|s| s.errors)
    }
    pub fn sql(&self, sql: &str) {
        self.app().db.execute(sql, keelson_core::params![]).unwrap();
    }
    pub fn import(&self, from: &str, extra: &[&str]) -> Result<Value, Vec<String>> {
        let rest = self.map_args(from, extra);
        let args = crate::import_cli::parse_args(&rest).unwrap();
        crate::migrate_cli::run_import(&args, &rest).map_err(|s| s.errors)
    }
    pub fn app(&self) -> keelson_core::App {
        crate::open_app(&self.dir.s("contract.yaml"), &self.db).unwrap()
    }
    pub fn get(&self, path: &str) -> Value {
        let app = self.app();
        keelson_core::handle(&app.db, &app.contract, &crate::test_support::root(), "GET", &format!("/api/v1/records/{}", path), "").map(|(_, r)| r).unwrap_or_else(|e| panic!("GET {}: {:?}", path, e))
    }
    pub fn count(&self, entity: &str) -> i64 {
        let app = self.app();
        app.db.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", entity), keelson_core::params![], |r| r.get(0)).unwrap()
    }
}

/// What the legacy app holds, as Keelson records (the same for every source).
pub fn check_imported(ws: &Ws, report: &Value, label: &str) {
    assert_eq!(report["entities"]["QuotationLine"], serde_json::json!({"source_rows": 4, "created": 4, "replaced": 0}), "the deleted line is filtered out: {}", report);
    assert_eq!(report["records"], 13);
    let c = ws.get("Customer/cus_1");
    assert_eq!((c["name"].as_str(), c["code"].as_str(), c["tier"].as_str()), (Some("Acme Sdn Bhd"), Some("ACME"), Some("GOLD")));
    assert_eq!((c["created_at"].as_str(), c["updated_at"].as_str()), (Some("2024-01-05T02:00:00.250Z"), Some("2025-06-01T00:00:00.000Z")), "timestamps kept, in UTC");
    assert!(ws.get("Customer/cus_2")["email"].is_null());
    let d = ws.get("Deal/deal_10");
    assert_eq!((d["customer"].as_str(), d["stage"].as_str(), d["amount"].as_f64(), d["opened_on"].as_str()), (Some("cus_1"), Some("OPEN"), Some(12500.5), Some("2025-01-10")));
    assert!(ws.get("Deal/deal_12")["amount"].is_null());
    let q = ws.get("Quotation/6f1c0000-0000-4000-8000-000000000001");
    assert_eq!((q["number"].as_str(), q["status"].as_str(), q["customer"].as_str(), q["deal"].as_str()), (Some("ACME-2025-Q0041"), Some("SENT"), Some("cus_1"), Some("deal_10")));
    assert_eq!((q["currency"].as_str(), q["payment_days"].as_i64()), (Some("MYR"), Some(30)), "values from a json column");
    assert_eq!(q["sent_at"], "2025-01-12T07:30:00Z", "a timestamp with no zone takes the map's timezone");
    assert_eq!(q["total"].as_f64(), Some(12500.5), "lines: 10 x 1150.05 + 10 x 100.00");
    assert_eq!((q["pdf"]["name"].as_str(), q["pdf"]["size"].as_i64()), (Some("q41.pdf"), Some(21)));
    assert_eq!(ws.get("Quotation/6f1c0000-0000-4000-8000-000000000002")["status"], "ACCEPTED");
    let lines = ws.get("QuotationLine?quotation=6f1c0000-0000-4000-8000-000000000003");
    assert_eq!(lines["items"][0]["unit_price"].as_f64(), Some(0.1));
    assert_eq!(lines["items"][0]["label"], label, "a template: a numeric 3.000 is written as 3, text as it is");
    // numbering carries on after the imported numbers
    assert_eq!(report["sequences"][0], serde_json::json!({"entity": "Quotation", "field": "number", "series": "ACME-2025-Q{seq}", "next": 43}));
    let app = ws.app();
    let audits: i64 = app.db.query_row("SELECT COUNT(*) FROM _audit WHERE action = 'import'", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(audits, 13, "one audit entry per record");
}

#[test]
fn import_a_postgres_app_through_a_map() {
    let Some(pg) = PgDb::new("import") else { return skip_note("import_a_postgres_app_through_a_map") };
    pg.exec(LEGACY_PG);
    let ws = Ws::new("pg-import", &legacy_map("NOT deleted"));
    // a dry run checks everything and writes nothing
    let r = ws.import(&pg.url, &["--dry-run"]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!((r["dry_run"].as_bool(), r["records"].as_i64()), (Some(true), Some(13)));
    assert_eq!(ws.count("Customer"), 0);
    let r = ws.import(&pg.url, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    check_imported(&ws, &r, "Printer x3");
    // a second run without --replace fails as a whole; with it, it is safe
    assert!(ws.import(&pg.url, &[]).unwrap_err().iter().any(|e| e.contains("already exists")));
    let r = ws.import(&pg.url, &["--replace"]).unwrap();
    assert_eq!(r["entities"]["Customer"]["replaced"], 3);
    assert_eq!(pg.count("SELECT COUNT(*) FROM quotation_lines"), 5, "the source is unchanged");

    // verify: everything matches
    let v = ws.verify(&pg.url, &["--all"]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    assert_eq!(v["entities"]["QuotationLine"]["compared"], 4);
    let checks: Vec<(&str, &str)> = v["checks"].as_array().unwrap().iter().map(|c| (c["name"].as_str().unwrap(), c["result"].as_str().unwrap())).collect();
    assert_eq!(checks.len(), 4);
    assert!(checks.iter().all(|c| c.1 == "PASS"), "{:?}", checks);
    assert_eq!(v["checks"][0]["source"], "40850.15", "1150.05 + 100.00 + 39600.00 + 0.10, exactly");
    assert_eq!(v["checks"][3]["keelson"], "40850.15");

    // what Keelson holds drifts from the source: verify says where (a value where the source has none, too)
    ws.sql("UPDATE \"Customer\" SET data = replace(data, '\"name\":\"Beta Trading\"', '\"name\":\"Beta Trading\",\"email\":\"x@y.example\"') WHERE id = 'cus_2'");
    ws.sql("UPDATE \"QuotationLine\" SET data = replace(data, '\"unit_price\":0.1', '\"unit_price\":0.2')");
    ws.sql("DELETE FROM \"Deal\" WHERE id = 'deal_12'");
    ws.sql("INSERT INTO \"Customer\" (id, data, version, created_at, updated_at) VALUES ('stray', '{}', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')");
    let v = ws.verify(&pg.url, &["--all"]).unwrap();
    assert_eq!(v["result"], "FAIL");
    assert_eq!(v["entities"]["Deal"]["missing_in_keelson"], serde_json::json!(["deal_12"]));
    assert_eq!(v["entities"]["Customer"]["not_in_source"], serde_json::json!(["stray"]));
    let line_diff = v["entities"]["QuotationLine"]["listed"][0].as_str().unwrap();
    assert!(line_diff.ends_with(".unit_price: source `0.1`, Keelson `0.2`"), "{}", line_diff);
    assert_eq!(v["entities"]["Customer"]["listed"][0], "Customer `cus_2`.email: source (none), Keelson `x@y.example`");
    assert_eq!(v["checks"][3]["result"], "FAIL", "the independent total sees it too");
    let md = crate::verify::markdown(&v);
    assert!(md.starts_with("# Verify: FAIL") && md.contains("Deal missing in Keelson: deal_12"), "{}", md);
    // and through the command: exit code 1
    let rest = ws.map_args(&pg.url, &["--verify", "--json"]);
    assert_eq!(crate::import_cli::main(&rest), 1);
}

/// The whole move, as the guide (skills/keelson-port) runs it: a legacy
/// PostgreSQL app, a map, dry run, import, verify PASS; then export and
/// import into a fresh Keelson on PostgreSQL, verify again, and back into a
/// fresh SQLite one: the same records each time.
#[test]
fn the_whole_move_from_postgres_round_trips_through_export() {
    let Some(legacy) = PgDb::new("legacy") else { return skip_note("the_whole_move_from_postgres_round_trips_through_export") };
    let Some(target) = PgDb::new("target") else { return };
    legacy.exec(LEGACY_PG);
    let a = Ws::new("move-a", &legacy_map("NOT deleted"));
    a.import(&legacy.url, &["--dry-run"]).unwrap_or_else(|e| panic!("{:#?}", e));
    let r = a.import(&legacy.url, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    check_imported(&a, &r, "Printer x3");
    let v = a.verify(&legacy.url, &[]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));

    // export: every record in the import format, files beside
    let out = a.dir.path("export");
    let e = a.export(&out);
    assert_eq!((e["records"].as_i64(), e["files"].as_i64()), (Some(13), Some(1)));
    assert!(e["warnings"].as_array().unwrap().is_empty(), "{}", e);
    let text = std::fs::read_to_string(out.join("records.jsonl")).unwrap();
    let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(first["entity"], "Customer");
    let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).filter(|l: &Value| l["entity"] == "QuotationLine").collect();
    assert!(lines.len() == 4 && lines.iter().all(|l| l["data"].get("amount").is_none()), "computed values are not exported");

    // into a fresh Keelson on PostgreSQL
    let b = Ws::new("move-b", &legacy_map("NOT deleted")).with_db(&target.url);
    assert_eq!(b.import_jsonl(&out.join("records.jsonl"), &out.join("files")), 0);
    assert_eq!(b.snapshot(), a.snapshot(), "the same records, timestamps, versions, files and numbering series");
    let v = b.verify(&legacy.url, &["--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    assert_eq!(b.get("Quotation/6f1c0000-0000-4000-8000-000000000001")["total"].as_f64(), Some(12500.5));

    // and from PostgreSQL back to a fresh SQLite workspace
    let out2 = b.dir.path("export");
    b.export(&out2);
    let c = Ws::new("move-c", &legacy_map("NOT deleted"));
    assert_eq!(c.import_jsonl(&out2.join("records.jsonl"), &out2.join("files")), 0);
    assert_eq!(c.snapshot(), a.snapshot());
    // an export never overwrites another
    assert!(crate::export_cli::run(&c.app(), None, &out2).unwrap_err().contains("already exists"));
}

#[test]
fn export_and_import_round_trip_on_sqlite() {
    let d = Dir::new("rt-src");
    let src = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    let map = "entities:\n  Customer:\n    from: customers\n    id_prefix: \"cus_\"\n    created_at: created_at\n    updated_at: updated_at\n    fields: { name: name, code: code, email: email, tier: { column: tier, map: { standard: STANDARD, gold: GOLD } } }\n  Deal:\n    from: deals\n    id_prefix: \"deal_\"\n    fields:\n      customer: { ref: Customer, column: customer_id }\n      title: title\n      stage: { column: stage, map: { open: OPEN, won: WON, lost: LOST } }\n      amount: amount\n      opened_on: opened_on\n";
    let a = Ws::new("rt-a", map);
    // a quotation with a pdf, from a custom step
    let extra = a.dir.s("extra.jsonl");
    std::fs::write(&extra, "{\"entity\":\"Quotation\",\"id\":\"q1\",\"version\":3,\"data\":{\"number\":\"ACME-2025-Q0007\",\"customer\":\"cus_1\",\"deal\":\"deal_10\",\"status\":\"SENT\",\"sent_at\":\"2025-01-02T03:04:05Z\",\"pdf\":{\"file\":\"q/q41.pdf\",\"name\":\"Q 7: final.pdf\"}}}\n{\"entity\":\"QuotationLine\",\"id\":\"l1\",\"data\":{\"quotation\":\"q1\",\"description\":\"Work\",\"qty\":1.5,\"unit_price\":0.1}}\n").unwrap();
    a.import(&src, &["--also", &extra]).unwrap_or_else(|e| panic!("{:#?}", e));
    let out = a.dir.path("export");
    let e = a.export(&out);
    assert_eq!((e["records"].as_i64(), e["files"].as_i64()), (Some(8), Some(1)));
    let text = std::fs::read_to_string(out.join("records.jsonl")).unwrap();
    assert!(text.contains("\"name\":\"Q 7: final.pdf\""), "the file keeps its name: {}", text);
    let b = Ws::new("rt-b", map);
    assert_eq!(b.import_jsonl(&out.join("records.jsonl"), &out.join("files")), 0);
    assert_eq!(b.snapshot(), a.snapshot());
    assert_eq!(b.get("Quotation/q1")["version"], 3);
    let v = b.verify(&src, &["--also", &extra, "--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    // only some entities
    let only = b.dir.path("only");
    let r = crate::export_cli::run(&b.app(), Some(&["Deal".to_string()]), &only).unwrap();
    assert_eq!(r["entities"], serde_json::json!({"Deal": 3}));
    assert!(crate::export_cli::run(&b.app(), Some(&["Nope".to_string()]), &b.dir.path("x")).unwrap_err().contains("no entity `Nope`"));
}

#[test]
fn import_a_sqlite_app_through_a_map() {
    let d = Dir::new("lite-src");
    let src = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    let map = r#"
entities:
  Customer:
    from: customers
    id_prefix: "cus_"
    created_at: created_at
    updated_at: updated_at
    fields: { name: name, code: code, email: email, tier: { column: tier, map: { standard: STANDARD, gold: GOLD } } }
  Deal:
    from: deals
    where: "stage <> 'lost'"
    id_prefix: "deal_"
    created_at: created_at
    fields:
      customer: { ref: Customer, column: customer_id }
      title: title
      stage: { column: stage, map: { open: OPEN, won: WON } }
      amount: amount
      opened_on: opened_on
"#;
    let ws = Ws::new("lite-import", map);
    let r = ws.import(&src, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!(r["entities"]["Deal"]["created"], 2, "the where: filter");
    assert_eq!(ws.get("Deal/deal_10")["amount"].as_f64(), Some(12500.5), "REAL in SQLite");
    assert_eq!(ws.get("Deal/deal_11")["amount"].as_f64(), Some(99000.0), "numeric text in SQLite");
    assert_eq!(ws.get("Customer/cus_1")["created_at"], "2024-01-05T02:00:00.000Z");
}

#[test]
fn a_map_is_checked_against_the_contract_and_the_source_before_reading() {
    let d = Dir::new("lite-check");
    let src = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    let map = r#"
entities:
  Customer:
    from: customers
    fields:
      name: full_name
      tier: { column: tier, map: { gold: PLATINUM } }
      vip: { value: true }
  Deal:
    from: dealz
  Invoice:
    from: customers
  Quotation:
    from: deals
    fields:
      deal: { ref: Customer, column: id }
"#;
    let ws = Ws::new("lite-check", map);
    let e = ws.import(&src, &["--dry-run"]).unwrap_err().join("\n");
    for want in [
        "entities.Customer.fields.name: the source has no column `full_name`",
        "entities.Customer.fields.tier: \"PLATINUM\" is not one of STANDARD, GOLD",
        "entities.Customer.fields.vip: entity Customer has no field `vip`",
        "entities.Deal.from: the source has no table `dealz`",
        "entities.Invoice: the contract has no entity `Invoice`",
        "entities.Quotation.fields.deal: Quotation.deal points at Deal, not Customer",
    ] {
        assert!(e.contains(want), "missing {:?} in:\n{}", want, e);
    }
}

#[test]
fn values_with_no_entry_in_a_value_map_are_listed_together() {
    let d = Dir::new("lite-unmapped");
    let src = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    let map = "entities:\n  Deal:\n    from: deals\n    fields:\n      customer: { ref: Customer, column: customer_id, missing: keep }\n      title: title\n      stage: { column: stage, map: { open: OPEN } }\n";
    let ws = Ws::new("lite-unmapped", map);
    let e = ws.import(&src, &[]).unwrap_err();
    assert_eq!(e.len(), 1, "{:?}", e);
    assert!(e[0].contains("Deal.stage: source values with no entry in its `map`: `lost`, `won`"), "{}", e[0]);
    assert_eq!(ws.count("Deal"), 0);
}

#[test]
fn records_from_a_custom_step_load_in_the_same_transaction() {
    let d = Dir::new("lite-also");
    let src = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    let map = "entities:\n  Customer:\n    from: customers\n    fields: { name: name, code: code }\n  Note:\n    from: deals\n    id_prefix: \"note_\"\n    fields:\n      customer: { ref: Customer, column: customer_id }\n      text: title\n";
    let ws = Ws::new("lite-also", map);
    // a customer the custom step made, and a note pointing at a mapped customer
    let extra = ws.dir.s("extra.jsonl");
    std::fs::write(&extra, "{\"entity\":\"Customer\",\"id\":\"walk-in\",\"data\":{\"name\":\"Walk-in\",\"code\":\"WALK\"}}\n{\"entity\":\"Note\",\"id\":\"n-1\",\"data\":{\"customer\":\"1\",\"text\":\"from the custom step\"}}\n").unwrap();
    let r = ws.import(&src, &["--also", &extra]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!((r["records"].as_i64(), r["from_also"].as_i64()), (Some(8), Some(2)));
    assert_eq!(ws.get("Note/n-1")["customer"], "1");
    // one bad line in the extra file: nothing at all is written
    let ws2 = Ws::new("lite-also-bad", map);
    std::fs::write(&extra, "{\"entity\":\"Customer\",\"id\":\"x\",\"data\":{\"colour\":\"red\"}}\n").unwrap();
    let e = ws2.import(&src, &["--also", &extra]).unwrap_err();
    assert!(e.iter().any(|m| m.contains("extra.jsonl line 1: unknown field Customer.colour")), "{:?}", e);
    assert_eq!(ws2.count("Customer"), 0);
}

// ------------------------------------------------------------ CSV files

/// The legacy app as a spreadsheet export: one CSV per table, header row first,
/// every value text, an empty cell for NULL.
pub fn legacy_csv(dir: &Dir) -> String {
    let folder = dir.path("csv");
    std::fs::create_dir_all(&folder).unwrap();
    let files = [
        ("customers.csv", "id,name,code,email,tier,created_at,updated_at\r\n1,Acme Sdn Bhd,ACME,ops@acme.example,gold,2024-01-05 10:00:00.250+08,2025-06-01 00:00:00+00\r\n2,Beta Trading,BETA,,standard,2024-02-01 09:00:00+08,2024-02-01 09:00:00+08\r\n3,Gamma Works,GAMMA,hi@gamma.example,standard,2024-03-01T09:00:00+08:00,2024-03-01T09:00:00+08:00\r\n"),
        ("deals.csv", "id,customer_id,title,stage,amount,opened_on,created_at\n10,1,Laptops,open,12500.50,2025-01-10,2025-01-10 08:00:00+08\n11,1,Servers,won,99000.00,2025-02-01,2025-02-01 08:00:00+08\n12,2,Printers,lost,,,2025-03-01 08:00:00+08\n"),
        ("quotations.csv", "id,deal_id,number,status,meta,pdf_key,sent_at,created_at,updated_at\n6f1c0000-0000-4000-8000-000000000001,10,ACME-2025-Q0041,sent,\"{\"\"terms\"\": {\"\"days\"\": 30}, \"\"currency\"\": \"\"MYR\"\"}\",q/q41.pdf,2025-01-12 15:30:00,2025-01-11 08:00:00+08,2025-01-12 15:30:00+08\n6f1c0000-0000-4000-8000-000000000002,11,ACME-2025-Q0042,won,\"{\"\"terms\"\": {\"\"days\"\": 14}, \"\"currency\"\": \"\"SGD\"\"}\",,,2025-02-02 08:00:00+08,2025-02-05 08:00:00+08\n6f1c0000-0000-4000-8000-000000000003,12,,draft,,,,2025-03-02 08:00:00+08,2025-03-02 08:00:00+08\n"),
        ("quotation_lines.csv", "id,quotation_id,description,qty,unit_price,deleted\n1,6f1c0000-0000-4000-8000-000000000001,\"Laptop 14\"\"\",10.000,1150.05,false\n2,6f1c0000-0000-4000-8000-000000000001,Bag,10.000,100.00,false\n3,6f1c0000-0000-4000-8000-000000000001,Old line,1.000,1.00,true\n4,6f1c0000-0000-4000-8000-000000000002,Server,2.500,39600.00,false\n5,6f1c0000-0000-4000-8000-000000000003,Printer,3.000,0.10,false\n"),
    ];
    for (name, text) in files {
        std::fs::write(folder.join(name), text).unwrap();
    }
    folder.to_string_lossy().to_string()
}

#[test]
fn a_folder_of_csv_files_imports_with_the_same_map() {
    let d = Dir::new("csv-src");
    let folder = legacy_csv(&d);
    // inspect: tables from the file names, columns from the header row
    let mut src = Source::open(&folder).unwrap();
    assert_eq!(src.kind(), "csv");
    let v = src.inspect(true).unwrap();
    assert_eq!(table(&v, "quotation_lines")["rows"], 5);
    assert_eq!(column(table(&v, "deals"), "stage")["type"], "text");
    assert_eq!(column(table(&v, "quotation_lines"), "deleted")["values"], serde_json::json!([{"value": "false", "count": 4}, {"value": "true", "count": 1}]));
    src.close();

    // the PostgreSQL app's map, with the filter written for text columns
    let ws = Ws::new("csv-import", &legacy_map("deleted = 'false'"));
    let r = ws.import(&folder, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    check_imported(&ws, &r, "Printer x3.000");
    let v = ws.verify(&folder, &["--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    assert_eq!(v["checks"][3]["source"], "40850.15");
    // the files are only read
    assert_eq!(std::fs::read_to_string(d.path("csv/deals.csv")).unwrap().lines().count(), 4);
}

#[test]
fn csv_files_that_do_not_fit_are_refused_with_where() {
    let d = Dir::new("csv-bad");
    std::fs::create_dir_all(d.path("a")).unwrap();
    std::fs::write(d.path("a/t.csv"), "id,name\n1,x,extra\n").unwrap();
    assert!(Source::open(&d.s("a")).err().unwrap().contains("row 2 has 3 cells, the header has 2"));
    std::fs::create_dir_all(d.path("b")).unwrap();
    std::fs::write(d.path("b/t.csv"), "id,id\n1,2\n").unwrap();
    assert!(Source::open(&d.s("b")).err().unwrap().contains("column `id` appears twice"));
    std::fs::create_dir_all(d.path("c")).unwrap();
    assert!(Source::open(&d.s("c")).err().unwrap().contains("holds no .csv files"));
    // a value that is not a number names the row and the field
    std::fs::create_dir_all(d.path("e")).unwrap();
    std::fs::write(d.path("e/deals.csv"), "id,customer_id,title,amount\n7,1,X,\"1,200.00\"\n").unwrap();
    let ws = Ws::new("csv-bad", "entities:\n  Deal:\n    from: deals\n    fields: { customer: { ref: Customer, column: customer_id, missing: keep }, title: title, amount: amount }\n");
    let e = ws.import(&d.s("e"), &[]).unwrap_err().join("\n");
    assert!(e.contains("Deal from deals `7`: amount: \"1,200.00\" is not a number"), "{}", e);
}

// ------------------------------------------------------------ the guide

const PORT_SKILL: &str = include_str!("../../../skills/keelson-port/SKILL.md");

/// The porting guide names only MCP tools a build-scope client really has,
/// and its map example is a valid map.
#[test]
fn the_porting_guide_names_real_tools_and_a_valid_map() {
    let mut app = keelson_core::App { db: crate::backends::open(":memory:").unwrap(), contract: Value::Null, contract_path: String::new(), throttle: keelson_core::users::Throttle::default(), files: None };
    let builder = keelson_core::auth::Actor { via: keelson_core::auth::Via::Api, client: Some("ai".into()), owner: None, name: "ai".into(), scope: keelson_core::auth::Scope::Build, roles: vec![], all_data: true, key: true };
    let list = keelson_core::mcp::handle(&mut app, &builder, &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap();
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for tool in ["get_contract", "validate_change", "propose_change", "describe_app", "list_records", "get_record", "explain_record"] {
        assert!(PORT_SKILL.contains(&format!("`{}`", tool)), "the guide mentions {}", tool);
        assert!(names.contains(&tool), "MCP has no tool {}", tool);
    }
    assert!(!names.iter().any(|n| n.contains("import")), "there is no import over MCP");
    // the map in the guide parses
    let start = PORT_SKILL.find("```yaml\ntimezone:").expect("the guide has a map example") + 8;
    let end = start + PORT_SKILL[start..].find("```").unwrap();
    let m = crate::map::parse(&PORT_SKILL[start..end]).unwrap_or_else(|e| panic!("{:?}", e));
    assert_eq!((m.entities.len(), m.verify.len()), (2, 3));
    // and every command it shows exists
    for cmd in ["source", "import", "export", "validate", "dev", "serve", "user"] {
        assert!(PORT_SKILL.contains(&format!("keelson {}", cmd)), "{}", cmd);
    }
    for topic in ["source", "import", "export"] {
        assert!(crate::help::command(topic).is_some(), "keelson help {}", topic);
    }
}

// ------------------------------------------------------------ every kind of mapping, and sources that misbehave

/// A legacy helpdesk: a composite key, links by customer code, epoch times,
/// revisions, lists of attachments held as JSON text.
const HELPDESK: &str = r#"
CREATE TABLE tickets (t_code TEXT, t_num INTEGER, cust_code TEXT, subject TEXT, opened INTEGER, prio TEXT, rev INTEGER, files TEXT, chan TEXT, PRIMARY KEY (t_code, t_num));
INSERT INTO tickets VALUES ('HD', 1, 'ACME', '  Printer jam  ', 1700000000, 'hi', 3, '["q/q41.pdf", "t/log.txt"]', 'email');
INSERT INTO tickets VALUES ('HD', 2, 'NOPE', NULL, 1700003600, 'mid', 1, NULL, 'phone');
INSERT INTO tickets VALUES ('HD', 3, 'BETA', 'Toner', NULL, 'lo', NULL, '["t/missing.txt"]', NULL);
"#;

#[test]
fn every_kind_of_field_mapping_on_a_sqlite_source() {
    let d = Dir::new("kinds");
    let src = sqlite_file(&d, "legacy.db", &format!("{}{}", LEGACY_SQLITE, HELPDESK));
    let map = r#"
entities:
  Customer:
    from: customers
    id_prefix: "cus_"
    fields: { name: name, code: code }
    drop: [email, tier, created_at, updated_at]
  Deal:
    from: deals
    skip: "loaded later by hand"
  Ticket:
    from: tickets
    id: [t_code, t_num]
    version: rev
    fields:
      customer: { ref: Customer, column: cust_code, by: code, missing: null }
      subject: { column: subject, trim: true, default: "(no subject)" }
      opened_at: { column: opened, as: epoch }
      priority: { column: prio, map: { hi: HIGH, lo: LOW }, unmapped: null }
      channel: { column: chan, map: { email: Email }, unmapped: keep }
      source: { value: legacy }
      attachments: { file: files, missing: null }
"#;
    let ws = Ws::new("kinds", map);
    std::fs::create_dir_all(ws.dir.path("legacy-files/t")).unwrap();
    std::fs::write(ws.dir.path("legacy-files/t/log.txt"), b"log").unwrap();
    let r = ws.import(&src, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert!(r["entities"].get("Deal").is_none(), "skip: true leaves the entity out");
    let w = r["warnings"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>().join("\n");
    assert!(w.contains("cust_code `NOPE` is not a Customer record; customer left empty"), "{}", w);
    assert!(w.contains("no file `t/missing.txt` in --files-dir; left out"), "{}", w);
    assert!(w.contains("Ticket: source columns not carried") == false, "every column is used: {}", w);
    let t1 = ws.get("Ticket/HD:1");
    assert_eq!((t1["customer"].as_str(), t1["subject"].as_str(), t1["priority"].as_str(), t1["channel"].as_str(), t1["source"].as_str()), (Some("cus_1"), Some("Printer jam"), Some("HIGH"), Some("Email"), Some("legacy")));
    assert_eq!((t1["opened_at"].as_str(), t1["version"].as_i64()), (Some("2023-11-14T22:13:20Z"), Some(3)));
    let names: Vec<&str> = t1["attachments"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["q41.pdf", "log.txt"], "a JSON list of paths held as text");
    let t2 = ws.get("Ticket/HD:2");
    assert!(t2["customer"].is_null() && t2["priority"].is_null(), "missing: null and unmapped: null");
    assert_eq!((t2["subject"].as_str(), t2["channel"].as_str()), (Some("(no subject)"), Some("phone")), "default, and unmapped: keep");
    let t3 = ws.get("Ticket/HD:3");
    assert_eq!((t3["customer"].as_str(), t3["version"].as_i64()), (Some("cus_2"), Some(1)));
    assert!(t3["attachments"].is_null() || t3["attachments"] == serde_json::json!([]));
    // verify a sample of one row per entity, then all of them
    let v = ws.verify(&src, &["--sample", "1"]).unwrap();
    assert_eq!((v["result"].as_str(), v["entities"]["Ticket"]["compared"].as_i64()), (Some("PASS"), Some(1)), "{}", crate::verify::markdown(&v));
    let v = ws.verify(&src, &["--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
}

#[test]
fn an_env_source_never_shows_what_the_variable_holds() {
    std::env::set_var("KMIG_TEST_LEGACY_URL", "mysql://admin:hunter2@db.example/crm");
    let e = Source::open("env:KMIG_TEST_LEGACY_URL").err().unwrap();
    assert!(!e.contains("hunter2") && e.contains("env:KMIG_TEST_LEGACY_URL"), "{}", e);
    std::env::set_var("KMIG_TEST_LEGACY_URL", "  ");
    assert!(!Source::open("env:KMIG_TEST_LEGACY_URL").err().unwrap().contains("hunter2"));
    std::env::remove_var("KMIG_TEST_LEGACY_URL");
    assert!(Source::open("env:KMIG_TEST_LEGACY_URL").err().unwrap().contains("is not set"));
}

#[test]
fn a_sqlite_source_in_wal_mode_is_read_without_writing() {
    let d = Dir::new("wal");
    let path = d.s("legacy.db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        c.execute_batch(LEGACY_SQLITE).unwrap();
    }
    let before: Vec<String> = std::fs::read_dir(&d.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    let bytes = std::fs::read(&path).unwrap();
    let mut src = Source::open(&path).unwrap();
    assert_eq!(src.query("SELECT * FROM deals").unwrap().rows.len(), 3);
    assert!(src.query("DELETE FROM deals").is_err());
    src.close();
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "the database file is unchanged");
    let mut after: Vec<String> = std::fs::read_dir(&d.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    after.sort();
    let mut before = before;
    before.sort();
    // SQLite itself makes the -wal and -shm files it reads a WAL database through (docs/migrate.md)
    assert_eq!((before, after), (vec!["legacy.db".to_string()], vec!["legacy.db".to_string(), "legacy.db-shm".to_string(), "legacy.db-wal".to_string()]));
}

#[test]
fn a_failed_query_on_postgres_does_not_hide_the_other_problems() {
    let Some(pg) = PgDb::new("cascade") else { return skip_note("a_failed_query_on_postgres_does_not_hide_the_other_problems") };
    pg.exec(LEGACY_PG);
    let map = "entities:\n  Customer:\n    from: customers\n    where: \"no_such_column = 1\"\n    fields: { name: name, code: code }\n  Deal:\n    from: deals\n    where: \"stage = \"\n    fields: { title: title, customer: { ref: Customer, column: customer_id, missing: keep } }\n  Note:\n    from: deals\n    fields: { text: titel }\n";
    let ws = Ws::new("pg-cascade", map);
    let e = ws.import(&pg.url, &["--dry-run"]).unwrap_err().join("\n");
    assert!(e.contains("entities.Customer: the source refused the query: column \"no_such_column\" does not exist"), "{}", e);
    assert!(e.contains("entities.Deal: the source refused the query: syntax error"), "{}", e);
    assert!(e.contains("entities.Note.fields.text: the source has no column `titel`"), "a later entity is still checked: {}", e);
    assert!(!e.contains("current transaction is aborted"), "{}", e);
}

/// A json column holding `1020.00` and a 20-digit number: copied as text it
/// stays exactly as the source wrote it; read with `path` it is exact too.
const EXACT_JSON_MAP: &str = r#"
entities:
  Note:
    from: docs
    fields:
      text: body
  Ticket:
    from: docs
    id_prefix: "t_"
    fields:
      subject: { column: body, path: big }
      channel: { column: body, path: total }
"#;

fn check_exact_json(ws: &Ws, from: &str) {
    ws.import(from, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    // (json held as text is copied as it is, spaces included)
    let text = ws.get("Note/1")["text"].as_str().unwrap().replace(' ', "");
    assert!(text.contains("\"total\":1020.00") && text.contains("\"big\":12345678901234567890"), "{}", text);
    let t = ws.get("Ticket/t_1");
    assert_eq!((t["subject"].as_str(), t["channel"].as_str()), (Some("12345678901234567890"), Some("1020.00")));
    let v = ws.verify(from, &["--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
}

#[test]
fn numbers_inside_a_postgres_jsonb_column_are_copied_exactly() {
    let Some(pg) = PgDb::new("exactjson") else { return skip_note("numbers_inside_a_postgres_jsonb_column_are_copied_exactly") };
    pg.exec("CREATE TABLE docs (id int PRIMARY KEY, body jsonb); INSERT INTO docs VALUES (1, '{\"total\": 1020.00, \"big\": 12345678901234567890}');");
    let ws = Ws::new("pg-exactjson", EXACT_JSON_MAP);
    check_exact_json(&ws, &pg.url);
    assert_eq!(ws.get("Note/1")["text"], "{\"big\":12345678901234567890,\"total\":1020.00}", "jsonb's own key order, numbers as stored");
}

#[test]
fn numbers_inside_json_held_as_text_are_copied_exactly() {
    let d = Dir::new("exactjson");
    let src = sqlite_file(&d, "legacy.db", "CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT); INSERT INTO docs VALUES (1, '{\"total\": 1020.00, \"big\": 12345678901234567890}');");
    let ws = Ws::new("lite-exactjson", EXACT_JSON_MAP);
    check_exact_json(&ws, &src);
}

#[test]
fn tables_and_columns_a_sql_query_reads_are_not_reported_as_unused() {
    let d = Dir::new("sqluse");
    let src = sqlite_file(&d, "legacy.db", &format!("{}{}CREATE TABLE audit_log (id INTEGER PRIMARY KEY, what TEXT); CREATE TABLE settings (k TEXT, v TEXT);", LEGACY_SQLITE, HELPDESK));
    let map = r#"
entities:
  Customer:
    from: customers
    fields: { name: name, code: code }
    drop: [email, tier, created_at, updated_at]
  Deal:
    sql: |
      SELECT d.*, c.code AS customer_code,
             CASE WHEN d.opened_on IS NULL THEN 'no date' END AS "Flag" -- a comment naming audit_log
      FROM deals d JOIN "customers" c ON c.id = d.customer_id
      WHERE d.stage <> 'tickets'
    id: id
    fields:
      customer: { ref: Customer, column: customer_id }
      title: title
      stage: { column: stage, map: { open: OPEN, won: WON, lost: LOST } }
      amount: amount
  Note:
    sql: "SELECT 1 AS id, 'x' AS text"
    uses: [settings]
    fields: { text: text }
"#;
    let ws = Ws::new("sqluse", map);
    let r = ws.import(&src, &["--dry-run"]).unwrap_or_else(|e| panic!("{:#?}", e));
    // customers is read by Deal's sql, settings declared with uses:; a comment or a string naming a table reads nothing
    assert_eq!(r["unused_tables"], serde_json::json!(["audit_log", "tickets"]));
    let w: Vec<&str> = r["warnings"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    // d.* brings every column of deals: one the query names (opened_on, in an expression) counts as carried,
    // one it does not name (created_at) and a new column it makes (AS ...) are still reported
    assert!(w.contains(&"entities.Deal: source columns not carried: created_at, customer_code, Flag (map them, or list them under `drop:`)"), "{:#?}", w);
    // uses: names a table the source has, and goes with sql:
    std::fs::write(ws.dir.path("map.yaml"), "entities:\n  Note:\n    sql: \"SELECT 1 AS id, 'x' AS text\"\n    uses: [nope]\n    fields: { text: text }\n  Customer:\n    from: customers\n    uses: [deals]\n    fields: { name: name, code: code }\n").unwrap();
    let e = ws.import(&src, &["--dry-run"]).unwrap_err().join("\n");
    assert!(e.contains("entities.Note.uses: the source has no table `nope`") && e.contains("entities.Customer.uses: goes with `sql:`"), "{}", e);
}

const FILES_CONTRACT: &str = r#"
app: { name: files }
entities:
  Company:
    fields:
      name: { type: text }
      logo: { type: file }
      stamp: { type: file }
      scans: { type: file, multiple: true }
"#;

/// File fields from bytes the source holds (base64 text, a BLOB), and a
/// content type from a column, on a SQLite source; then verify by checksum.
#[test]
fn file_fields_from_source_bytes_and_a_content_type_column() {
    let d = Dir::new("bytes");
    let png = b"\x89PNG\r\n\x1a\nnot really an image".to_vec();
    let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3].to_vec();
    let pdf = b"%PDF-1.4 stamp".to_vec();
    let b64 = keelson_core::assets::base64;
    let src = d.s("legacy.db");
    {
        let c = rusqlite::Connection::open(&src).unwrap();
        c.execute_batch("CREATE TABLE companies (id INTEGER PRIMARY KEY, name TEXT, logo_b64 TEXT, logo_mime TEXT, logo_name TEXT, stamp BLOB, doc_path TEXT, doc_mime TEXT);").unwrap();
        let mut st = c.prepare("INSERT INTO companies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)").unwrap();
        // 1: base64 with its type and name in columns, a PDF as a BLOB, a path with a type column
        st.execute(rusqlite::params![1, "Acme", b64(&png), "image/png", "acme logo.png", pdf, "q/q41.pdf", "application/x-quote"]).unwrap();
        // 2: a data: URL with no name (named after the field), no BLOB, a path whose type column is empty (guessed from .pdf)
        st.execute(rusqlite::params![2, "Beta", format!("data:image/jpeg;base64,{}", b64(&jpeg)), None::<String>, None::<String>, None::<Vec<u8>>, "q/q41.pdf", ""]).unwrap();
        // 3: text the bytes do not say the type of: the column's type is kept; a declared type the bytes are not: the bytes win
        st.execute(rusqlite::params![3, "Gamma", b64(b"plain words"), "text/plain", None::<String>, None::<Vec<u8>>, None::<String>, None::<String>]).unwrap();
        st.execute(rusqlite::params![4, "Delta", b64(&png), "image/jpeg", "d.png", None::<Vec<u8>>, None::<String>, None::<String>]).unwrap();
        // 5: no logo at all (empty text)
        st.execute(rusqlite::params![5, "Echo", "", None::<String>, None::<String>, None::<Vec<u8>>, None::<String>, None::<String>]).unwrap();
    }
    let map = r#"
entities:
  Company:
    from: companies
    fields:
      name: name
      logo: { file: { base64: logo_b64 }, name: logo_name, content_type: { column: logo_mime } }
      stamp: { file: { bytes: stamp } }
      scans: { file: doc_path, content_type: { column: doc_mime } }
"#;
    let ws = Ws::new("bytes", map);
    std::fs::write(ws.dir.path("contract.yaml"), FILES_CONTRACT).unwrap();
    let r = ws.import(&src, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!(r["files"], 7, "{}", r);
    let w = r["warnings"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>().join("\n");
    assert!(w.contains("Company from companies `4`: logo: the content type given is image/jpeg, but the bytes are image/png; stored as image/png"), "{}", w);
    assert!(!w.contains("not carried"), "the type and name columns count as carried: {}", w);
    let c1 = ws.get("Company/1");
    assert_eq!((c1["logo"]["name"].as_str(), c1["logo"]["mime"].as_str(), c1["logo"]["size"].as_u64()), (Some("acme logo.png"), Some("image/png"), Some(png.len() as u64)));
    assert_eq!((c1["stamp"]["name"].as_str(), c1["stamp"]["mime"].as_str()), (Some("stamp.pdf"), Some("application/pdf")), "named after the field, typed by its bytes");
    assert_eq!(c1["scans"][0]["mime"], "application/x-quote", "a type from a column");
    let c2 = ws.get("Company/2");
    assert_eq!((c2["logo"]["name"].as_str(), c2["logo"]["mime"].as_str()), (Some("logo.jpg"), Some("image/jpeg")));
    assert!(c2["stamp"].is_null());
    assert_eq!(c2["scans"][0]["mime"], "application/pdf", "an empty type column: guessed from the name");
    assert_eq!(ws.get("Company/3")["logo"]["mime"], "text/plain");
    assert_eq!(ws.get("Company/4")["logo"]["mime"], "image/png");
    assert!(ws.get("Company/5")["logo"].is_null());
    // the bytes Keelson keeps are the source's
    let app = ws.app();
    let fid = c1["logo"]["id"].as_str().unwrap();
    assert_eq!(app.files.as_deref().unwrap().read(fid).unwrap(), png);
    let v = ws.verify(&src, &["--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    // a stamp that changes in the source is seen by verify
    rusqlite::Connection::open(&src).unwrap().execute("UPDATE companies SET stamp = X'255044462D312E3520' WHERE id = 1", []).unwrap();
    let v = ws.verify(&src, &["--all"]).unwrap();
    assert_eq!(v["result"], "FAIL");
    assert!(v["entities"]["Company"]["listed"][0].as_str().unwrap().contains("Company `1`.stamp: the file"), "{}", v);

    // bad bytes stop the import with the row named; missing: null leaves the file out instead
    rusqlite::Connection::open(&src).unwrap().execute("UPDATE companies SET logo_b64 = 'not base64!' WHERE id = 3", []).unwrap();
    let ws2 = Ws::new("bytes-bad", map);
    std::fs::write(ws2.dir.path("contract.yaml"), FILES_CONTRACT).unwrap();
    let e = ws2.import(&src, &[]).unwrap_err().join("\n");
    assert!(e.contains("Company from companies `3`: logo: is not base64 (missing: null leaves it out)"), "{}", e);
    std::fs::write(ws2.dir.path("map.yaml"), map.replace("content_type: { column: logo_mime } }", "content_type: { column: logo_mime }, missing: null }")).unwrap();
    let r = ws2.import(&src, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert!(r["warnings"].to_string().contains("`3`: logo: is not base64; left out"), "{}", r);
}

/// Customers and deals from SQLite; what the map leaves out comes from a custom step.
const MERGE_MAP: &str = r#"
entities:
  Customer:
    from: customers
    id_prefix: "cus_"
    fields: { name: name, code: code }
    drop: [email, tier, created_at, updated_at]
  Deal:
    from: deals
    id_prefix: "deal_"
    created_at: created_at
    fields:
      customer: { ref: Customer, column: customer_id }
      title: title
      stage: { column: stage, map: { open: OPEN, won: WON, lost: LOST } }
      amount: amount
    drop: [opened_on]
"#;

#[test]
fn an_also_merge_line_adds_fields_to_a_record_the_map_makes() {
    let d = Dir::new("merge");
    let src = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    let ws = Ws::new("merge", MERGE_MAP);
    let extra = ws.dir.s("extra.jsonl");
    let lines = [
        // a field the map does not fill
        r#"{"entity":"Deal","id":"deal_10","merge":true,"data":{"opened_on":"2025-01-11"}}"#,
        // the mapped values again, written differently: not a conflict
        r#"{"entity":"Deal","id":"deal_11","merge":true,"created_at":"2025-02-01T00:00:00Z","data":{"amount":99000.0,"title":"Servers","opened_on":"2025-02-02"}}"#,
        // a different value, replaced on purpose
        r#"{"entity":"Deal","id":"deal_12","merge":true,"override":["title","created_at"],"created_at":"2025-03-02T00:00:00Z","data":{"title":"Printers (lost)"}}"#,
        // a record of its own
        r#"{"entity":"Customer","id":"walk-in","data":{"name":"Walk-in","code":"WALK"}}"#,
    ];
    std::fs::write(&extra, lines.join("\n")).unwrap();
    let r = ws.import(&src, &["--also", &extra]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!((r["records"].as_i64(), r["from_also"].as_i64(), r["merged"].as_i64(), r["merged_records"].as_i64()), (Some(7), Some(1), Some(3), Some(3)), "{}", r);
    assert_eq!(r["entities"]["Deal"], serde_json::json!({"source_rows": 3, "created": 3, "replaced": 0}));
    let d10 = ws.get("Deal/deal_10");
    assert_eq!((d10["opened_on"].as_str(), d10["title"].as_str(), d10["amount"].as_f64()), (Some("2025-01-11"), Some("Laptops"), Some(12500.5)), "mapped fields kept, one added");
    assert_eq!(ws.get("Deal/deal_11")["created_at"], "2025-02-01T00:00:00.000Z");
    let d12 = ws.get("Deal/deal_12");
    assert_eq!((d12["title"].as_str(), d12["created_at"].as_str()), (Some("Printers (lost)"), Some("2025-03-02T00:00:00.000Z")));
    let app = ws.app();
    let audits: i64 = app.db.query_row("SELECT COUNT(*) FROM _audit WHERE record_id = 'deal_12'", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(audits, 1, "one record, not two");

    // what is refused, all of it listed, nothing written: first the lines' own shape, before the source is read
    let ws2 = Ws::new("merge-bad", MERGE_MAP);
    let shape = [
        r#"{"entity":"Deal","id":"deal_11","merge":true,"override":["stage"],"data":{"title":"Servers"}}"#,
        r#"{"entity":"Deal","id":"deal_11","override":["title"],"data":{"title":"Servers"}}"#,
        r#"{"entity":"Deal","id":"deal_11","merge":"yes","data":{}}"#,
        r#"{"entity":"Deal","merge":true,"data":{}}"#,
    ];
    std::fs::write(&extra, shape.join("\n")).unwrap();
    let e = ws2.import(&src, &["--also", &extra]).unwrap_err().join("\n");
    for want in [
        "extra.jsonl line 1: `override` names `stage`, which the line does not set",
        "extra.jsonl line 2: `override` goes with \"merge\": true",
        "extra.jsonl line 3: `merge` must be true or false",
        "extra.jsonl line 4: a merge line names the record it adds to",
    ] {
        assert!(e.contains(want), "missing {:?} in:\n{}", want, e);
    }
    // then against the records the map makes
    let bad = [
        r#"{"entity":"Deal","id":"deal_12","merge":true,"data":{"title":"Printers v2"}}"#,
        r#"{"entity":"Deal","id":"deal_99","merge":true,"data":{"title":"x"}}"#,
        r#"{"entity":"Deal","id":"deal_10","data":{"title":"again"}}"#,
        r#"{"entity":"Deal","id":"deal_11","merge":true,"data":{"colour":"red"}}"#,
        r#"{"entity":"Deal","id":"deal_11","merge":true,"created_at":"2025-02-01T00:00:01Z"}"#,
    ];
    std::fs::write(&extra, bad.join("\n")).unwrap();
    let e = ws2.import(&src, &["--also", &extra]).unwrap_err().join("\n");
    for want in [
        "extra.jsonl line 1: merge: Deal `deal_12`.title: the map gives `Printers`, this line `Printers v2`; to replace the mapped value, list it: \"override\": [\"title\"]",
        "extra.jsonl line 2: merge: the map makes no Deal `deal_99` to add to",
        "extra.jsonl line 3: Deal `deal_10` is a record the map makes too; to add fields to it (or change them), write the line with \"merge\": true",
        "extra.jsonl line 4: unknown field Deal.colour",
        "extra.jsonl line 5: merge: Deal `deal_11`.created_at: the map gives `2025-02-01T08:00:00+08:00`",
    ] {
        assert!(e.contains(want), "missing {:?} in:\n{}", want, e);
    }
    assert_eq!(ws2.count("Deal"), 0);
}

#[test]
fn file_fields_from_postgres_bytea_and_base64() {
    let Some(pg) = PgDb::new("bytea") else { return skip_note("file_fields_from_postgres_bytea_and_base64") };
    let png = b"\x89PNG\r\n\x1a\npg image".to_vec();
    pg.exec(&format!(
        "CREATE TABLE companies (id int PRIMARY KEY, name text, logo_b64 text, logo_mime text, stamp bytea);
         INSERT INTO companies VALUES (1, 'Acme', '{}', 'image/png', '\\x255044462d312e34'::bytea), (2, 'Beta', NULL, NULL, NULL);",
        keelson_core::assets::base64(&png)
    ));
    let map = "entities:\n  Company:\n    from: companies\n    fields:\n      name: name\n      logo: { file: { base64: logo_b64 }, content_type: { column: logo_mime } }\n      stamp: { file: { bytes: stamp } }\n";
    let ws = Ws::new("pg-bytea", map);
    std::fs::write(ws.dir.path("contract.yaml"), FILES_CONTRACT).unwrap();
    let r = ws.import(&pg.url, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!(r["files"], 2, "{}", r);
    let c1 = ws.get("Company/1");
    assert_eq!((c1["logo"]["name"].as_str(), c1["logo"]["mime"].as_str()), (Some("logo.png"), Some("image/png")));
    assert_eq!((c1["stamp"]["name"].as_str(), c1["stamp"]["mime"].as_str(), c1["stamp"]["size"].as_u64()), (Some("stamp.pdf"), Some("application/pdf"), Some(8)));
    let app = ws.app();
    assert_eq!(app.files.as_deref().unwrap().read(c1["stamp"]["id"].as_str().unwrap()).unwrap(), b"%PDF-1.4");
    assert!(ws.get("Company/2")["logo"].is_null() && ws.get("Company/2")["stamp"].is_null());
    let v = ws.verify(&pg.url, &["--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
}

/// `--verify` holds what a custom step gave against the source wherever the
/// map says how, and counts the rest.
#[test]
fn verify_checks_also_records_against_the_source_and_counts_the_rest() {
    let d = Dir::new("also-verify");
    let src = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    // lost deals are left to the custom step
    let map = MERGE_MAP.replace("    from: deals\n", "    from: deals\n    where: \"stage <> 'lost'\"\n");
    let extra_lines = |title: &str| {
        [
            // the lost deal, as a record of its own: the map still says what its mapped fields are
            format!(r#"{{"entity":"Deal","id":"deal_12","created_at":"2025-03-01T08:00:00+08:00","data":{{"customer":"cus_2","title":"{}","stage":"LOST","amount":5,"opened_on":"2025-03-01"}}}}"#, title),
            // a field for a mapped deal
            r#"{"entity":"Deal","id":"deal_10","merge":true,"data":{"opened_on":"2025-01-11"}}"#.to_string(),
            // a customer and a note the source has no row for
            r#"{"entity":"Customer","id":"walk-in","data":{"name":"Walk-in","code":"WALK"}}"#.to_string(),
            r#"{"entity":"Note","id":"n1","data":{"text":"hello"}}"#.to_string(),
        ]
        .join("\n")
    };
    let ws = Ws::new("also-verify", &map);
    let extra = ws.dir.s("extra.jsonl");
    std::fs::write(&extra, extra_lines("Printers")).unwrap();
    ws.import(&src, &["--also", &extra]).unwrap_or_else(|e| panic!("{:#?}", e));
    let v = ws.verify(&src, &["--also", &extra, "--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    let deal = &v["entities"]["Deal"]["custom_step"];
    assert_eq!(deal, &serde_json::json!({"mapped": true, "records": 1, "checked_against_source": 1, "without_source_row": [], "merged_records": 1, "fields_not_checked": 3, "fields": {"amount": 1, "opened_on": 2}}), "{}", deal);
    assert_eq!(v["entities"]["Customer"]["custom_step"]["without_source_row"], serde_json::json!(["walk-in"]));
    assert_eq!(v["entities"]["Customer"]["custom_step"]["fields_not_checked"], 2);
    assert_eq!(v["entities"]["Note"]["custom_step"]["mapped"], false);
    assert!(v["entities"]["Quotation"].is_null() && v["entities"]["Deal"]["custom_step"].is_object());
    let md = crate::verify::markdown(&v);
    assert!(md.contains("## From a custom step (--also)") && md.contains("- Deal: 3 field value(s) from the custom step, not checked against the source: amount (1), opened_on (2)"), "{}", md);
    assert!(md.contains("with no source row the map can read: walk-in"), "{}", md);

    // a custom step that gets a mapped field wrong no longer passes
    let ws2 = Ws::new("also-verify-bad", &map);
    std::fs::write(&extra, extra_lines("Printers (typo)")).unwrap();
    ws2.import(&src, &["--also", &extra]).unwrap_or_else(|e| panic!("{:#?}", e));
    let v = ws2.verify(&src, &["--also", &extra, "--all"]).unwrap();
    assert_eq!(v["result"], "FAIL");
    assert_eq!(v["entities"]["Deal"]["listed"], serde_json::json!(["Deal `deal_12` (from --also, against its source row).title: source `Printers`, Keelson `Printers (typo)`"]));
}

#[test]
fn a_grouped_check_fails_when_a_group_is_on_one_side_only() {
    let d = Dir::new("groups");
    let src = sqlite_file(&d, "legacy.db", LEGACY_SQLITE);
    // lost deals are left out of the import; the source's own figure still has the group (with a total of 0)
    let map = r#"
entities:
  Customer:
    from: customers
    fields: { name: name, code: code }
    drop: [email, tier, created_at, updated_at]
  Deal:
    from: deals
    where: "stage <> 'lost'"
    fields:
      customer: { ref: Customer, column: customer_id }
      title: title
      stage: { column: stage, map: { open: OPEN, won: WON } }
      amount: amount
    drop: [opened_on, created_at]
verify:
  - name: amount per stage
    entity: Deal
    sum: amount
    by: stage
    source_sql: "SELECT upper(stage), SUM(COALESCE(amount, 0)) FROM deals GROUP BY 1"
"#;
    let ws = Ws::new("groups", map);
    ws.import(&src, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    let v = ws.verify(&src, &["--all"]).unwrap();
    let c = &v["checks"][0];
    assert_eq!((v["result"].as_str(), c["result"].as_str()), (Some("FAIL"), Some("FAIL")), "{}", crate::verify::markdown(&v));
    assert_eq!(c["groups_missing_in_keelson"], serde_json::json!(["LOST"]));
    assert_eq!(c["groups_not_in_source"], serde_json::json!([]));
    assert_eq!(c["listed"], serde_json::json!(["`LOST`: only in the source (total 0); Keelson has no such group"]));
    assert!(crate::verify::markdown(&v).contains("amount per stage: `LOST`: only in the source"));
}

#[test]
fn a_file_type_from_a_column_with_the_extension_as_fallback() {
    let d = Dir::new("ctcol");
    let src = sqlite_file(&d, "legacy.db", "CREATE TABLE tickets (id INTEGER PRIMARY KEY, doc TEXT, mime TEXT); INSERT INTO tickets VALUES (1, 'q/q41.pdf', 'application/x-quote'), (2, 'q/q41.pdf', ''), (3, 'q/q41.pdf', NULL);");
    let ws = Ws::new("ctcol", "entities:\n  Ticket:\n    from: tickets\n    fields:\n      attachments: { file: doc, content_type: { column: mime } }\n");
    let r = ws.import(&src, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert!(!r["warnings"].to_string().contains("not carried"), "the type column counts as carried: {}", r);
    assert_eq!(ws.get("Ticket/1")["attachments"][0]["mime"], "application/x-quote");
    assert_eq!(ws.get("Ticket/2")["attachments"][0]["mime"], "application/pdf", "empty: guessed from .pdf");
    assert_eq!(ws.get("Ticket/3")["attachments"][0]["mime"], "application/pdf");
    let v = ws.verify(&src, &["--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    let e = crate::map::parse("entities:\n  T:\n    from: t\n    fields:\n      a: { file: x, content_type: { col: m } }\n").unwrap_err().join("\n");
    assert!(e.contains("fields.a.content_type: give a type"), "{}", e);
}
