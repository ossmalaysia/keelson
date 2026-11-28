//! The one place the server talks to its database. Two back ends:
//! SQLite (a local file, the default) and PostgreSQL (Supabase, Render, Neon,
//! or any other PostgreSQL), chosen by a `postgres://` URL.
//!
//! The rest of the code writes SQLite-flavoured SQL with `?1` placeholders.
//! For PostgreSQL this module rewrites the placeholders and the handful of
//! type names that differ; the few genuinely different expressions (JSON field
//! access, insertion order) go through the helper methods below.
use std::cell::RefCell;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct DbErr {
    pub message: String,
    pub no_rows: bool,
}
impl std::fmt::Display for DbErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}
fn fail<T>(e: impl std::fmt::Display) -> Result<T, DbErr> {
    Err(DbErr { message: e.to_string(), no_rows: false })
}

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

#[derive(Debug, Clone)]
pub enum Param {
    Null,
    Int(i64),
    Text(String),
}
pub trait ToParam {
    fn to_param(&self) -> Param;
}
impl ToParam for str {
    fn to_param(&self) -> Param {
        Param::Text(self.to_string())
    }
}
impl ToParam for String {
    fn to_param(&self) -> Param {
        Param::Text(self.clone())
    }
}
impl ToParam for std::borrow::Cow<'_, str> {
    fn to_param(&self) -> Param {
        Param::Text(self.to_string())
    }
}
macro_rules! int_param {
    ($($t:ty),*) => {$(impl ToParam for $t { fn to_param(&self) -> Param { Param::Int(*self as i64) } })*};
}
int_param!(i64, i32, u32, usize);
impl<T: ToParam> ToParam for Option<T> {
    fn to_param(&self) -> Param {
        self.as_ref().map(|v| v.to_param()).unwrap_or(Param::Null)
    }
}
impl<T: ToParam + ?Sized> ToParam for &T {
    fn to_param(&self) -> Param {
        (**self).to_param()
    }
}

/// `params![a, b]`: the values for `?1`, `?2`, ...
#[macro_export]
macro_rules! params {
    ($($x:expr),* $(,)?) => { vec![$($crate::db::ToParam::to_param(&$x)),*] as Vec<$crate::db::Param> };
}

pub struct Params(pub Vec<Param>);
impl From<Vec<Param>> for Params {
    fn from(v: Vec<Param>) -> Self {
        Params(v)
    }
}
impl From<[Param; 0]> for Params {
    fn from(_: [Param; 0]) -> Self {
        Params(vec![])
    }
}

#[derive(Debug, Clone)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}
pub trait FromCell: Sized {
    fn from_cell(c: &Cell) -> Option<Self>;
}
impl FromCell for String {
    fn from_cell(c: &Cell) -> Option<Self> {
        match c {
            Cell::Text(s) => Some(s.clone()),
            Cell::Int(i) => Some(i.to_string()),
            _ => None,
        }
    }
}
impl FromCell for i64 {
    fn from_cell(c: &Cell) -> Option<Self> {
        match c {
            Cell::Int(i) => Some(*i),
            Cell::Real(f) => Some(*f as i64),
            _ => None,
        }
    }
}
impl FromCell for u32 {
    fn from_cell(c: &Cell) -> Option<Self> {
        i64::from_cell(c).and_then(|i| u32::try_from(i).ok())
    }
}
impl<T: FromCell> FromCell for Option<T> {
    fn from_cell(c: &Cell) -> Option<Self> {
        match c {
            Cell::Null => Some(None),
            other => T::from_cell(other).map(Some),
        }
    }
}

pub trait Idx {
    fn idx(self) -> usize;
}
impl Idx for usize {
    fn idx(self) -> usize {
        self
    }
}
impl Idx for i32 {
    fn idx(self) -> usize {
        self as usize
    }
}

pub struct Row(Vec<Cell>);
impl Row {
    pub fn get<I: Idx, T: FromCell>(&self, i: I) -> Result<T, DbErr> {
        let i = i.idx();
        match self.0.get(i).and_then(T::from_cell) {
            Some(v) => Ok(v),
            None => fail(format!("column {} is missing or has an unexpected type", i)),
        }
    }
}

/// `.optional()`: a query that found nothing becomes `Ok(None)`.
pub trait OptionalExtension<T> {
    fn optional(self) -> Result<Option<T>, DbErr>;
}
impl<T> OptionalExtension<T> for Result<T, DbErr> {
    fn optional(self) -> Result<Option<T>, DbErr> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.no_rows => Ok(None),
            Err(e) => Err(e),
        }
    }
}

enum Backend {
    Sqlite(rusqlite::Connection),
    Postgres { client: RefCell<postgres::Client>, url: String },
}

pub struct Db {
    backend: Backend,
}

pub struct Stmt<'a> {
    db: &'a Db,
    sql: String,
}
impl Stmt<'_> {
    pub fn query_map<P: Into<Params>, T, F: FnMut(&Row) -> Result<T, DbErr>>(&mut self, params: P, mut f: F) -> Result<std::vec::IntoIter<Result<T, DbErr>>, DbErr> {
        Ok(self.db.query(&self.sql, params.into())?.iter().map(|r| f(r)).collect::<Vec<_>>().into_iter())
    }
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
fn pg_connect(url: &str) -> Result<postgres::Client, DbErr> {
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

impl Db {
    /// `postgres://...` or `postgresql://...` selects PostgreSQL.
    pub fn is_postgres_url(s: &str) -> bool {
        s.starts_with("postgres://") || s.starts_with("postgresql://")
    }

    pub fn open(target: &str) -> Result<Db, DbErr> {
        if Self::is_postgres_url(target) {
            return Ok(Db { backend: Backend::Postgres { client: RefCell::new(pg_connect(target)?), url: target.to_string() } });
        }
        let c = rusqlite::Connection::open(target).or_else(fail)?;
        let _ = c.busy_timeout(std::time::Duration::from_secs(5));
        let _ = c.pragma_update(None, "journal_mode", "WAL");
        Ok(Db { backend: Backend::Sqlite(c) })
    }

    pub fn is_postgres(&self) -> bool {
        matches!(self.backend, Backend::Postgres { .. })
    }

    /// The text of JSON field `?n` of a JSON column. Bind `json_key(field)` to `?n`.
    pub fn json_text(&self, column: &str, n: usize) -> String {
        if self.is_postgres() {
            format!("({}::jsonb ->> ?{})", column, n)
        } else {
            format!("json_extract({}, ?{})", column, n)
        }
    }
    /// A typed comparison of JSON field `?n` with the JSON value in `?m`.
    pub fn json_equals(&self, column: &str, n: usize, m: usize) -> String {
        if self.is_postgres() {
            format!("({}::jsonb -> ?{}) = CAST(?{} AS TEXT)::jsonb", column, n, m)
        } else {
            format!("json_extract({}, ?{}) = json_extract(?{}, '$')", column, n, m)
        }
    }
    pub fn json_key(&self, field: &str) -> String {
        if self.is_postgres() {
            field.to_string()
        } else {
            format!("$.\"{}\"", field)
        }
    }
    /// A column that follows insertion order, for tables that need one.
    pub fn insertion_order(&self) -> &'static str {
        if self.is_postgres() {
            "seq"
        } else {
            "rowid"
        }
    }

    fn with_pg<T>(&self, f: impl FnOnce(&mut postgres::Client) -> Result<T, postgres::Error>) -> Result<T, DbErr> {
        let Backend::Postgres { client, url } = &self.backend else { return fail("not a PostgreSQL database") };
        let mut c = client.borrow_mut();
        if c.is_closed() {
            // hosted databases drop idle connections; pick up where we left off
            *c = pg_connect(url)?;
        }
        f(&mut c).or_else(pg_fail)
    }

    fn pg_params(params: &[Param]) -> Vec<Box<dyn postgres::types::ToSql + Sync>> {
        params
            .iter()
            .map(|p| -> Box<dyn postgres::types::ToSql + Sync> {
                match p {
                    Param::Null => Box::new(None::<String>),
                    Param::Int(i) => Box::new(*i),
                    Param::Text(s) => Box::new(s.clone()),
                }
            })
            .collect()
    }

    pub fn execute<P: Into<Params>>(&self, sql: &str, params: P) -> Result<usize, DbErr> {
        let params = params.into().0;
        match &self.backend {
            Backend::Sqlite(c) => c.execute(sql, rusqlite::params_from_iter(params.iter().map(sqlite_value))).or_else(fail),
            Backend::Postgres { .. } => {
                let boxed = Self::pg_params(&params);
                let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = boxed.iter().map(|b| b.as_ref()).collect();
                self.with_pg(|c| c.execute(to_postgres(sql).as_str(), &refs)).map(|n| n as usize)
            }
        }
    }

    pub fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
        match &self.backend {
            Backend::Sqlite(c) => c.execute_batch(sql).or_else(fail),
            Backend::Postgres { .. } => self.with_pg(|c| c.batch_execute(&to_postgres(sql))),
        }
    }

    fn query(&self, sql: &str, params: Params) -> Result<Vec<Row>, DbErr> {
        let params = params.0;
        match &self.backend {
            Backend::Sqlite(c) => {
                let mut st = c.prepare(sql).or_else(fail)?;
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
            Backend::Postgres { .. } => {
                let boxed = Self::pg_params(&params);
                let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = boxed.iter().map(|b| b.as_ref()).collect();
                let rows = self.with_pg(|c| c.query(to_postgres(sql).as_str(), &refs))?;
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
    }

    pub fn query_row<P: Into<Params>, T, F: FnOnce(&Row) -> Result<T, DbErr>>(&self, sql: &str, params: P, f: F) -> Result<T, DbErr> {
        match self.query(sql, params.into())?.first() {
            Some(r) => f(r),
            None => Err(DbErr { message: "no rows".into(), no_rows: true }),
        }
    }

    pub fn prepare(&self, sql: &str) -> Result<Stmt<'_>, DbErr> {
        Ok(Stmt { db: self, sql: sql.to_string() })
    }

    /// SQLite only: a consistent copy of the database file while it is in use.
    pub fn sqlite_backup_to(&self, dest: &str) -> Result<(), DbErr> {
        match &self.backend {
            Backend::Sqlite(c) => c.execute("VACUUM INTO ?1", rusqlite::params![dest]).map(|_| ()).or_else(fail),
            Backend::Postgres { .. } => fail("this workspace uses PostgreSQL: back it up with your provider's backups or pg_dump"),
        }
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

    #[test]
    fn rewrites_for_postgres() {
        assert_eq!(to_postgres("SELECT a FROM t WHERE b = ?1 AND c != ?12"), "SELECT a FROM t WHERE b = $1 AND c != $12");
        assert_eq!(to_postgres("SELECT '?1', \"a?2\" FROM t WHERE x = ?3"), "SELECT '?1', \"a?2\" FROM t WHERE x = $3");
        assert_eq!(to_postgres("CREATE TABLE t (v INTEGER PRIMARY KEY AUTOINCREMENT, n INTEGER NOT NULL)"), "CREATE TABLE t (v BIGSERIAL PRIMARY KEY, n BIGINT NOT NULL)");
    }

    #[test]
    fn sqlite_round_trip() {
        let db = Db::open(":memory:").unwrap();
        db.execute_batch("CREATE TABLE t (id TEXT PRIMARY KEY, n INTEGER, note TEXT);").unwrap();
        db.execute("INSERT INTO t (id, n, note) VALUES (?1, ?2, ?3)", params!["a", 7, None::<String>]).unwrap();
        let (n, note): (i64, Option<String>) = db.query_row("SELECT n, note FROM t WHERE id = ?1", params!["a"], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((n, note), (7, None));
        assert!(db.query_row("SELECT n FROM t WHERE id = ?1", params!["zz"], |r| r.get::<_, i64>(0)).optional().unwrap().is_none());
        assert_eq!(sslmode("postgres://u:p@h/db?sslmode=require"), "require");
        assert_eq!(sslmode("postgres://u:p@h/db"), "prefer");
    }
}
