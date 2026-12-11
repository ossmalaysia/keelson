//! The native database drivers behind `keelson_core::db::Db`: SQLite (a local
//! file, the default) and PostgreSQL (Supabase, Render, Neon, or any other),
//! chosen by a `postgres://` URL.
use keelson_core::db::{fail, Backend, Cell, Db, DbErr, Dialect, Param, Row};
use std::cell::RefCell;
use std::sync::Arc;

/// PostgreSQL's own message, not just "db error".
fn pg_fail<T>(e: postgres::Error) -> Result<T, DbErr> {
    let message = match e.as_db_error() {
        Some(d) => format!("{} ({})", d.message(), d.code().code()),
        None => {
            let mut m = e.to_string();
            let mut src = std::error::Error::source(&e);
            while let Some(s) = src {
                m.push_str(&format!(": {}", s));
                src = s.source();
            }
            m
        }
    };
    Err(DbErr { message, no_rows: false })
}

/// Accepts any certificate: used only for `sslmode=require`, which encrypts
/// the connection without checking who is on the other end (as libpq does).
#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);
impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, message: &[u8], cert: &rustls::pki_types::CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &rustls::pki_types::CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn sslmode(url: &str) -> String {
    url.split_once('?')
        .map(|(_, q)| q)
        .unwrap_or("")
        .split('&')
        .find_map(|p| p.strip_prefix("sslmode="))
        .unwrap_or("prefer")
        .to_string()
}

/// How the connection to PostgreSQL is protected, following libpq's `sslmode`:
/// - `disable`: no encryption.
/// - `prefer` (the default, as in psql): encrypted if the server offers it;
///   the server's identity is not checked.
/// - `require`: must be encrypted; the server's identity is not checked.
/// - `verify-full`: must be encrypted and the server must prove who it is with
///   a certificate from a public authority or from `KEELSON_DB_CA_FILE`.
pub(crate) fn pg_connect(url: &str) -> Result<postgres::Client, DbErr> {
    let mode = sslmode(url);
    if mode == "disable" {
        return postgres::Client::connect(url, postgres::NoTls).or_else(pg_fail);
    }
    let verify = mode == "verify-full" || mode == "verify-ca";
    // our own setting; the driver only knows disable/prefer/require
    let driver_url = url.replace("sslmode=verify-full", "sslmode=require").replace("sslmode=verify-ca", "sslmode=require");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().or_else(fail)?;
    let config = if verify {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if let Ok(path) = std::env::var("KEELSON_DB_CA_FILE") {
            let pem = std::fs::read(&path).map_err(|e| DbErr { message: format!("cannot read KEELSON_DB_CA_FILE {}: {}", path, e), no_rows: false })?;
            for cert in rustls_pemfile::certs(&mut pem.as_slice()).flatten() {
                roots.add(cert).or_else(fail)?;
            }
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerify(provider))).with_no_client_auth()
    };
    postgres::Client::connect(&driver_url, tokio_postgres_rustls::MakeRustlsConnect::new(config)).or_else(pg_fail)
}

/// A line for the startup log saying how the database connection is protected.
pub fn postgres_security_note(url: &str) -> &'static str {
    match sslmode(url).as_str() {
        "disable" => "database connection is NOT encrypted (sslmode=disable): only acceptable on a private network",
        "verify-full" | "verify-ca" => "database connection is encrypted and the server's identity is verified",
        "require" => "database connection is encrypted; the server's identity is not verified (use sslmode=verify-full to verify it)",
        _ => "database connection is encrypted if the server offers it; the server's identity is not verified (use sslmode=verify-full to require and verify)",
    }
}

/// SQLite-flavoured SQL to PostgreSQL: `?1` becomes `$1`, and the type names
/// that differ. BIGINT throughout, so every integer reads back as 64-bit.
fn to_postgres(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 16);
    let b: Vec<char> = sql.chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                out.push(c);
            }
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                out.push(c);
            }
            None if c == '?' && b.get(i + 1).map(|d| d.is_ascii_digit()).unwrap_or(false) => out.push('$'),
            None => out.push(c),
        }
        i += 1;
    }
    out.replace("INTEGER PRIMARY KEY AUTOINCREMENT", "BIGSERIAL PRIMARY KEY").replace(" INTEGER", " BIGINT")
}

/// `postgres://...` or `postgresql://...` selects PostgreSQL.
pub fn is_postgres_url(s: &str) -> bool {
    s.starts_with("postgres://") || s.starts_with("postgresql://")
}

pub fn open(target: &str) -> Result<Db, DbErr> {
    open_target(target, false)
}

pub fn open_reader(target: &str) -> Result<Db, DbErr> {
    open_target(target, true)
}

fn open_target(target: &str, read_only: bool) -> Result<Db, DbErr> {
    if is_postgres_url(target) {
        return Ok(Db::new(Box::new(Postgres { client: RefCell::new(pg_connect(target)?), url: target.to_string(), in_tx: std::cell::Cell::new(false), tx_failed: std::cell::Cell::new(false) })));
    }
    let c = if read_only {
        rusqlite::Connection::open_with_flags(target, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI)
    } else {
        rusqlite::Connection::open(target)
    }.or_else(fail)?;
    let _ = c.busy_timeout(std::time::Duration::from_secs(5));
    if !read_only {
        let _ = c.pragma_update(None, "journal_mode", "WAL");
    }
    Ok(Db::new(Box::new(Sqlite(c))))
}

struct Sqlite(rusqlite::Connection);

/// SQLite that, like the Cloudflare Worker's database, cannot undo a write:
/// each statement stands as soon as it runs. For tests of what a refused
/// write leaves behind there.
#[cfg(test)]
pub fn open_without_transactions(target: &str) -> Result<Db, DbErr> {
    struct NoTx(Sqlite);
    impl Backend for NoTx {
        fn dialect(&self) -> Dialect {
            self.0.dialect()
        }
        fn execute(&self, sql: &str, params: &[Param]) -> Result<usize, DbErr> {
            self.0.execute(sql, params)
        }
        fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
            self.0.execute_batch(sql)
        }
        fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>, DbErr> {
            self.0.query(sql, params)
        }
    }
    let c = rusqlite::Connection::open(target).or_else(fail)?;
    Ok(Db::new(Box::new(NoTx(Sqlite(c)))))
}

impl Backend for Sqlite {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }
    fn execute(&self, sql: &str, params: &[Param]) -> Result<usize, DbErr> {
        self.0.execute(sql, rusqlite::params_from_iter(params.iter().map(sqlite_value))).or_else(fail)
    }
    fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
        self.0.execute_batch(sql).or_else(fail)
    }
    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>, DbErr> {
        let mut st = self.0.prepare(sql).or_else(fail)?;
        let n = st.column_count();
        let mut rows = st.query(rusqlite::params_from_iter(params.iter().map(sqlite_value))).or_else(fail)?;
        let mut out = vec![];
        while let Some(r) = rows.next().or_else(fail)? {
            let mut cells = Vec::with_capacity(n);
            for i in 0..n {
                cells.push(match r.get_ref(i).or_else(fail)? {
                    rusqlite::types::ValueRef::Null => Cell::Null,
                    rusqlite::types::ValueRef::Integer(v) => Cell::Int(v),
                    rusqlite::types::ValueRef::Real(v) => Cell::Real(v),
                    rusqlite::types::ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).to_string()),
                    rusqlite::types::ValueRef::Blob(_) => Cell::Null,
                });
            }
            out.push(Row(cells));
        }
        Ok(out)
    }
    // IMMEDIATE takes the write lock up front, so the checks inside a
    // transaction cannot be overtaken by another writer.
    fn begin_read(&self) -> Result<(), DbErr> {
        self.0.execute_batch("BEGIN DEFERRED").or_else(fail)
    }
    fn begin(&self) -> Result<(), DbErr> {
        self.0.execute_batch("BEGIN IMMEDIATE").or_else(fail)
    }
    fn commit(&self) -> Result<(), DbErr> {
        self.0.execute_batch("COMMIT").or_else(fail)
    }
    fn rollback(&self) -> Result<(), DbErr> {
        self.0.execute_batch("ROLLBACK").or_else(fail)
    }
    fn transactional(&self) -> bool {
        true
    }
    /// A consistent copy of the database file while it is in use.
    fn backup_to(&self, dest: &str) -> Result<(), DbErr> {
        self.0.execute("VACUUM INTO ?1", rusqlite::params![dest]).map(|_| ()).or_else(fail)
    }
}

struct Postgres {
    client: RefCell<postgres::Client>,
    url: String,
    /// In a transaction, a failed statement aborts it, and PostgreSQL answers a
    /// later COMMIT by rolling back without an error. Some callers ignore a
    /// failed write (the audit row, for one), so remember any failure here and
    /// make the commit fail, rather than report success for writes now undone.
    in_tx: std::cell::Cell<bool>,
    tx_failed: std::cell::Cell<bool>,
}

impl Postgres {
    fn with<T>(&self, f: impl FnOnce(&mut postgres::Client) -> Result<T, postgres::Error>) -> Result<T, DbErr> {
        let mut c = self.client.borrow_mut();
        if c.is_closed() {
            if self.in_tx.get() {
                // the transaction died with the connection; a new one would not have it
                self.tx_failed.set(true);
                return fail("the database connection was lost during a transaction");
            }
            // hosted databases drop idle connections; pick up where we left off
            *c = pg_connect(&self.url)?;
        }
        let r = f(&mut c).or_else(pg_fail);
        if r.is_err() && self.in_tx.get() {
            self.tx_failed.set(true);
        }
        r
    }
    fn boxed(params: &[Param]) -> Vec<Box<dyn postgres::types::ToSql + Sync>> {
        params
            .iter()
            .map(|p| -> Box<dyn postgres::types::ToSql + Sync> {
                match p {
                    Param::Null => Box::new(AnyNull),
                    Param::Int(i) => Box::new(*i),
                    Param::Text(s) => Box::new(s.clone()),
                }
            })
            .collect()
    }
}

/// SQL NULL for a column of any type: a text null (`None::<String>`) is
/// refused for a `BIGINT` or `INTEGER` column (a document kept with no PDF
/// has no `pdf_size`).
#[derive(Debug)]
struct AnyNull;

impl postgres::types::ToSql for AnyNull {
    fn to_sql(&self, _: &postgres::types::Type, _: &mut postgres::types::private::BytesMut) -> Result<postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>> {
        Ok(postgres::types::IsNull::Yes)
    }
    fn accepts(_: &postgres::types::Type) -> bool {
        true
    }
    postgres::types::to_sql_checked!();
}

impl Backend for Postgres {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }
    fn execute(&self, sql: &str, params: &[Param]) -> Result<usize, DbErr> {
        let boxed = Self::boxed(params);
        let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = boxed.iter().map(|b| b.as_ref()).collect();
        self.with(|c| c.execute(to_postgres(sql).as_str(), &refs)).map(|n| n as usize)
    }
    fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
        self.with(|c| c.batch_execute(&to_postgres(sql)))
    }
    fn begin_read(&self) -> Result<(), DbErr> {
        self.with(|c| c.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY"))?;
        self.in_tx.set(true);
        self.tx_failed.set(false);
        Ok(())
    }
    fn begin(&self) -> Result<(), DbErr> {
        self.with(|c| c.batch_execute("BEGIN"))?;
        self.in_tx.set(true);
        self.tx_failed.set(false);
        Ok(())
    }
    fn commit(&self) -> Result<(), DbErr> {
        if self.tx_failed.get() {
            return fail("a statement in this transaction failed, so nothing was saved");
        }
        let r = self.with(|c| c.batch_execute("COMMIT"));
        self.in_tx.set(false);
        r
    }
    fn rollback(&self) -> Result<(), DbErr> {
        self.in_tx.set(false);
        self.tx_failed.set(false);
        self.with(|c| c.batch_execute("ROLLBACK"))
    }
    fn transactional(&self) -> bool {
        true
    }
    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>, DbErr> {
        let boxed = Self::boxed(params);
        let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = boxed.iter().map(|b| b.as_ref()).collect();
        let rows = self.with(|c| c.query(to_postgres(sql).as_str(), &refs))?;
        Ok(rows
            .iter()
            .map(|r| {
                Row((0..r.len())
                    .map(|i| {
                        use postgres::types::Type;
                        let t = r.columns()[i].type_();
                        if *t == Type::INT8 {
                            r.try_get::<_, Option<i64>>(i).ok().flatten().map(Cell::Int)
                        } else if *t == Type::INT4 {
                            r.try_get::<_, Option<i32>>(i).ok().flatten().map(|v| Cell::Int(v as i64))
                        } else if *t == Type::INT2 {
                            r.try_get::<_, Option<i16>>(i).ok().flatten().map(|v| Cell::Int(v as i64))
                        } else if *t == Type::BOOL {
                            r.try_get::<_, Option<bool>>(i).ok().flatten().map(|v| Cell::Int(v as i64))
                        } else if *t == Type::FLOAT8 {
                            r.try_get::<_, Option<f64>>(i).ok().flatten().map(Cell::Real)
                        } else if *t == Type::FLOAT4 {
                            r.try_get::<_, Option<f32>>(i).ok().flatten().map(|v| Cell::Real(v as f64))
                        } else {
                            r.try_get::<_, Option<String>>(i).ok().flatten().map(Cell::Text)
                        }
                        .unwrap_or(Cell::Null)
                    })
                    .collect())
            })
            .collect())
    }
}

fn sqlite_value(p: &Param) -> rusqlite::types::Value {
    match p {
        Param::Null => rusqlite::types::Value::Null,
        Param::Int(i) => rusqlite::types::Value::Integer(*i),
        Param::Text(s) => rusqlite::types::Value::Text(s.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keelson_core::db::OptionalExtension;
    use keelson_core::params;

    #[test]
    fn rewrites_for_postgres() {
        assert_eq!(to_postgres("SELECT a FROM t WHERE b = ?1 AND c != ?12"), "SELECT a FROM t WHERE b = $1 AND c != $12");
        assert_eq!(to_postgres("SELECT '?1', \"a?2\" FROM t WHERE x = ?3"), "SELECT '?1', \"a?2\" FROM t WHERE x = $3");
        assert_eq!(to_postgres("CREATE TABLE t (v INTEGER PRIMARY KEY AUTOINCREMENT, n INTEGER NOT NULL)"), "CREATE TABLE t (v BIGSERIAL PRIMARY KEY, n BIGINT NOT NULL)");
    }

    #[test]
    fn transaction_rolls_back_on_error() {
        let db = open(":memory:").unwrap();
        db.execute_batch("CREATE TABLE t (id TEXT PRIMARY KEY);").unwrap();
        let count = |db: &Db| db.query_row("SELECT COUNT(*) FROM t", params![], |r| r.get::<_, i64>(0)).unwrap();
        let r: Result<(), &str> = db
            .transaction(|| {
                db.execute("INSERT INTO t (id) VALUES (?1)", params!["a"]).unwrap();
                Err("nope")
            })
            .unwrap();
        assert_eq!(r, Err("nope"));
        assert_eq!(count(&db), 0);
        let r: Result<(), &str> = db.transaction(|| Ok(db.execute("INSERT INTO t (id) VALUES (?1)", params!["b"]).map(|_| ()).unwrap())).unwrap();
        assert_eq!(r, Ok(()));
        assert_eq!(count(&db), 1);
    }

    #[test]
    fn sqlite_round_trip() {
        let db = open(":memory:").unwrap();
        db.execute_batch("CREATE TABLE t (id TEXT PRIMARY KEY, n INTEGER, note TEXT);").unwrap();
        db.execute("INSERT INTO t (id, n, note) VALUES (?1, ?2, ?3)", params!["a", 7, None::<String>]).unwrap();
        let (n, note): (i64, Option<String>) = db.query_row("SELECT n, note FROM t WHERE id = ?1", params!["a"], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((n, note), (7, None));
        assert!(db.query_row("SELECT n FROM t WHERE id = ?1", params!["zz"], |r| r.get::<_, i64>(0)).optional().unwrap().is_none());
        assert_eq!(sslmode("postgres://u:p@h/db?sslmode=require"), "require");
        assert_eq!(sslmode("postgres://u:p@h/db"), "prefer");
    }

    fn index_names(db: &Db, table: &str) -> Vec<String> {
        let mut st = db.prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = ?1 AND name LIKE 'kx_%' AND name NOT LIKE '%~%' ORDER BY name").unwrap();
        st.query_map(params![table], |r| r.get::<_, String>(0)).unwrap().flatten().collect()
    }

    fn plan(db: &Db, sql: &str) -> String {
        let mut st = db.prepare(&format!("EXPLAIN QUERY PLAN {}", sql)).unwrap();
        st.query_map(params![], |r| r.get::<_, String>(3)).unwrap().flatten().collect::<Vec<_>>().join(" | ")
    }

    #[test]
    fn indexes_follow_the_contract_and_serve_lookups() {
        let db = open(":memory:").unwrap();
        let v1: serde_json::Value = serde_yaml::from_str(
            "entities:\n  Company:\n    fields:\n      name: { type: text, searchable: true }\n      note: { type: text }\n  Contact:\n    fields:\n      email: { type: email, unique: true }\n      company: { type: ref, entity: Company }\n      region: { type: text, index: true }\n  Deal:\n    fields:\n      stage: { type: enum, values: [A, B] }\n    lifecycle: { field: stage, initial: A, states: [A, B], transitions: [] }\n",
        )
        .unwrap();
        keelson_core::ensure_tables(&db, &v1).unwrap();
        assert_eq!(index_names(&db, "Company"), vec!["kx_Company_name"]);
        assert_eq!(index_names(&db, "Contact"), vec!["kx_Contact_company", "kx_Contact_email", "kx_Contact_email_ci", "kx_Contact_region"]);
        assert_eq!(index_names(&db, "Deal"), vec!["kx_Deal_stage"]);

        // The lookups Keelson makes use the index rather than reading every row.
        let by = |f: &str| format!("SELECT COUNT(*) FROM \"Contact\" WHERE {} = 'x'", db.data_field(f));
        assert!(plan(&db, &by("email")).contains("kx_Contact_email"), "{}", plan(&db, &by("email")));
        assert!(plan(&db, &by("company")).contains("kx_Contact_company"), "{}", plan(&db, &by("company")));

        // A field that stops being indexed loses its index; data is untouched.
        let v2: serde_json::Value = serde_yaml::from_str(
            "entities:\n  Company:\n    fields:\n      name: { type: text }\n  Contact:\n    fields:\n      email: { type: email, unique: true }\n      company: { type: ref, entity: Company }\n  Deal:\n    fields:\n      stage: { type: enum, values: [A, B] }\n",
        )
        .unwrap();
        keelson_core::ensure_tables(&db, &v2).unwrap();
        assert!(index_names(&db, "Company").is_empty());
        // an indexed email field is also found ignoring case (`find` in automations): a second index
        assert_eq!(index_names(&db, "Contact"), vec!["kx_Contact_company", "kx_Contact_email", "kx_Contact_email_ci"]);
        assert!(index_names(&db, "Deal").is_empty());
    }
}
