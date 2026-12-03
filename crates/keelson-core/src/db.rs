//! The one door to the database. The rest of the core writes SQLite-flavoured
//! SQL with `?1` placeholders and calls `Db`; a `Backend` does the real work.
//! Backends exist for SQLite and PostgreSQL (native program) and for the
//! SQLite storage of a Cloudflare Durable Object (Worker build). The few
//! places where the dialects truly differ (JSON field access, insertion
//! order) go through helper methods here.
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
pub fn fail<T>(e: impl std::fmt::Display) -> Result<T, DbErr> {
    Err(DbErr { message: e.to_string(), no_rows: false })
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

pub struct Row(pub Vec<Cell>);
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dialect {
    Sqlite,
    Postgres,
}

/// What a database must be able to do for Keelson.
pub trait Backend {
    fn dialect(&self) -> Dialect;
    fn execute(&self, sql: &str, params: &[Param]) -> Result<usize, DbErr>;
    fn execute_batch(&self, sql: &str) -> Result<(), DbErr>;
    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>, DbErr>;
    fn begin_read(&self) -> Result<(), DbErr> { Ok(()) }
    /// Start a transaction. Backends that cannot run one through this
    /// interface leave the default, which does nothing: the statements then
    /// run one by one, as they did before transactions existed.
    fn begin(&self) -> Result<(), DbErr> {
        Ok(())
    }
    fn commit(&self) -> Result<(), DbErr> {
        Ok(())
    }
    fn rollback(&self) -> Result<(), DbErr> {
        Ok(())
    }
    /// Does `rollback` really undo what was written since `begin`? Backends
    /// that leave the defaults above cannot, so all-or-nothing batches are
    /// refused on them.
    fn transactional(&self) -> bool {
        false
    }
    /// A consistent copy of the whole database, where the backend can make one.
    fn backup_to(&self, _dest: &str) -> Result<(), DbErr> {
        fail("this database is backed up by its provider, not by `keelson backup`")
    }
}

pub struct Db {
    backend: Box<dyn Backend>,
    in_tx: std::cell::Cell<bool>,
    reads: std::cell::Cell<Reads>,
}

/// How much has been read through a `Db` since it was opened: the queries
/// run and the rows they returned. Tests use it to pin how much an operation
/// reads, so a change that makes it read more per record shows up as a
/// failure rather than as a slow server.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reads {
    pub queries: u64,
    pub rows: u64,
}

pub struct Stmt<'a> {
    db: &'a Db,
    sql: String,
}
impl Stmt<'_> {
    pub fn query_map<P: Into<Params>, T, F: FnMut(&Row) -> Result<T, DbErr>>(&mut self, params: P, f: F) -> Result<std::vec::IntoIter<Result<T, DbErr>>, DbErr> {
        Ok(self.db.query(&self.sql, &params.into().0)?.iter().map(f).collect::<Vec<_>>().into_iter())
    }
}

impl Db {
    pub fn new(backend: Box<dyn Backend>) -> Db {
        Db { backend, in_tx: std::cell::Cell::new(false), reads: std::cell::Cell::new(Reads::default()) }
    }

    /// What has been read so far (see `Reads`).
    pub fn reads(&self) -> Reads {
        self.reads.get()
    }

    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>, DbErr> {
        let rows = self.backend.query(sql, params)?;
        let r = self.reads.get();
        self.reads.set(Reads { queries: r.queries + 1, rows: r.rows + rows.len() as u64 });
        Ok(rows)
    }

    pub fn is_postgres(&self) -> bool {
        self.backend.dialect() == Dialect::Postgres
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
    /// The text of a field of the `data` column, with the field name written
    /// into the SQL so that an index on the same expression (`ensure_indexes`)
    /// can serve the query. Only for names the contract allows: letters,
    /// digits and `_`, which `check_contract` enforces; anything else is dropped.
    pub fn data_field(&self, field: &str) -> String {
        let f: String = field.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if self.is_postgres() {
            format!("(data::jsonb ->> '{}')", f)
        } else {
            format!("json_extract(data, '$.\"{}\"')", f)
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

    pub fn execute<P: Into<Params>>(&self, sql: &str, params: P) -> Result<usize, DbErr> {
        self.backend.execute(sql, &params.into().0)
    }

    pub fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
        self.backend.execute_batch(sql)
    }

    pub fn query_row<P: Into<Params>, T, F: FnOnce(&Row) -> Result<T, DbErr>>(&self, sql: &str, params: P, f: F) -> Result<T, DbErr> {
        match self.query(sql, &params.into().0)?.first() {
            Some(r) => f(r),
            None => Err(DbErr { message: "no rows".into(), no_rows: true }),
        }
    }

    pub fn prepare(&self, sql: &str) -> Result<Stmt<'_>, DbErr> {
        Ok(Stmt { db: self, sql: sql.to_string() })
    }

    /// Can this database undo a failed transaction? (Not on the Cloudflare Worker.)
    pub fn transactional(&self) -> bool {
        self.backend.transactional()
    }

    pub fn backup_to(&self, dest: &str) -> Result<(), DbErr> {
        self.backend.backup_to(dest)
    }

    /// Run `f` in one transaction: everything it writes is kept if it returns
    /// `Ok`, and undone if it returns `Err` (the `Err` is handed back). The
    /// outer `Result` is the database failing to begin or commit. A call
    /// inside a running transaction joins it. On the Cloudflare Worker backend
    /// this is a no-op: a Durable Object's SQLite does not accept `BEGIN` and
    /// `COMMIT` as SQL, so there `f` simply runs.
    pub fn read_snapshot<T, E>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<Result<T, E>, DbErr> {
        if self.in_tx.get() {
            return Ok(f());
        }
        self.backend.begin_read()?;
        self.in_tx.set(true);
        let r = f();
        self.in_tx.set(false);
        if r.is_ok() {
            if let Err(e) = self.backend.commit() {
                let _ = self.backend.rollback();
                return Err(e);
            }
        } else {
            let _ = self.backend.rollback();
        }
        Ok(r)
    }

    pub fn transaction<T, E>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<Result<T, E>, DbErr> {
        if self.in_tx.get() {
            return Ok(f());
        }
        self.backend.begin()?;
        self.in_tx.set(true);
        let r = f();
        self.in_tx.set(false);
        if r.is_ok() {
            if let Err(e) = self.backend.commit() {
                let _ = self.backend.rollback();
                return Err(e);
            }
        } else {
            let _ = self.backend.rollback();
        }
        Ok(r)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKind { Text, Number }

pub fn sortable_fields(edef: &serde_json::Value) -> Vec<(String, SortKind)> {
    crate::indexed_fields(edef).into_iter().filter_map(|f| {
        let kind = match edef["fields"][&f]["type"].as_str()? {
            "text" | "email" | "phone" | "url" | "enum" | "date" | "datetime" => SortKind::Text,
            "number" | "money" => SortKind::Number,
            _ => return None,
        };
        Some((f, kind))
    }).collect()
}

impl Db {
    pub fn data_kind(&self, field: &str) -> String {
        let f: String = field.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if self.is_postgres() { format!("jsonb_typeof(data::jsonb -> '{f}')") }
        else { format!("json_type(data, '$.\"{f}\"')") }
    }

    pub fn sort_key(&self, field: &str, kind: SortKind) -> String {
        let e = self.data_field(field);
        match (self.is_postgres(), kind) {
            (false, SortKind::Text) => e,
            (true, SortKind::Text) => format!("{e} COLLATE \"C\""),
            (false, SortKind::Number) => format!("(CASE WHEN {} IN ('integer', 'real') THEN CAST({e} AS REAL) END)", self.data_kind(field)),
            (true, SortKind::Number) => format!("(CASE WHEN {} = 'number' THEN {e}::float8 END)", self.data_kind(field)),
        }
    }

    pub fn offkind(&self, field: &str, kind: SortKind) -> String {
        let allowed = match (self.is_postgres(), kind) {
            (false, SortKind::Text) => "'text', 'null'",
            (true, SortKind::Text) => "'string', 'null'",
            (false, SortKind::Number) => "'integer', 'real', 'null'",
            (true, SortKind::Number) => "'number', 'null'",
        };
        format!("(CASE WHEN {} NOT IN ({allowed}) THEN 1 END)", self.data_kind(field))
    }

    pub fn order_tail(&self) -> &'static str { if self.is_postgres() { "created_at, id" } else { "created_at, rowid" } }

    pub fn sort_index_name(&self, ent: &str, field: &str, suffix: &str) -> String {
        let mut name = format!("kx_{ent}_{field}~{suffix}");
        if self.is_postgres() && name.len() > 63 {
            let hash = field.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
            name = format!("kx_{ent}_{hash:016x}~{suffix}");
            name.truncate(63);
        }
        name
    }

    pub fn list_indexes(&self, ent: &str, edef: &serde_json::Value) -> Vec<(String, String)> {
        let mut out = vec![(self.sort_index_name(ent, "", "base"), if self.is_postgres() { "created_at, id" } else { "created_at, updated_at" }.into())];
        // The count index has updated_at between created_at and rowid;
        // it cannot serve the reference tie order without a temporary sort.
        if !self.is_postgres() { out.push((self.sort_index_name(ent, "", "order"), "created_at".into())); }
        for (f, kind) in sortable_fields(edef) {
            let key = self.sort_key(&f, kind);
            let tail = if self.is_postgres() { "created_at, id" } else { "created_at" };
            out.push((self.sort_index_name(ent, &f, "a"), format!("{key}, {tail}")));
            out.push((self.sort_index_name(ent, &f, "d"), format!("{key} DESC, {tail}")));
            out.push((self.sort_index_name(ent, &f, "k"), self.offkind(&f, kind)));
        }
        out
    }
}

#[cfg(test)]
mod list_index_names_tests {
    use super::*;
    struct NamesOnly;
    impl Backend for NamesOnly {
        fn dialect(&self) -> Dialect { Dialect::Postgres }
        fn execute(&self, _: &str, _: &[Param]) -> Result<usize, DbErr> { fail("names only") }
        fn execute_batch(&self, _: &str) -> Result<(), DbErr> { fail("names only") }
        fn query(&self, _: &str, _: &[Param]) -> Result<Vec<Row>, DbErr> { fail("names only") }
    }
    // T6 does not need a PostgreSQL connection.
    #[test]
    fn long_index_names_fit_postgres() {
        let db = Db::new(Box::new(NamesOnly));
        let names: Vec<String> = ["a", "d", "k"].iter().map(|s| db.sort_index_name(&"E".repeat(40), &"f".repeat(40), s)).collect();
        assert!(names.iter().all(|n| n.len() <= 63));
        assert_ne!(names[0], names[1]);
        assert_ne!(names[0], names[2]);
        assert_ne!(names[1], names[2]);
        assert_eq!(db.sort_index_name("E", "f", "a"), "kx_E_f~a");
    }
}
