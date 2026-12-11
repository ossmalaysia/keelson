//! Keelson on Cloudflare: the portable core compiled to WebAssembly, running
//! inside a Durable Object whose built-in SQLite database holds the workspace.
//!
//! One Durable Object is one workspace: a single, always-consistent instance,
//! which is exactly the model the native program has with its SQLite file.
//! The Worker's fetch handler only forwards each request to that object.
use keelson_core::db::{Backend, Cell, Db, DbErr, Dialect, Param, Row};
use keelson_core::files::FileStore;
use keelson_core::http::{Request as CoreRequest, Server};
use keelson_core::{auth, changes, ensure_tables, oauth, params, users, App};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use worker::*;

/// The R2 bucket binding that turns attachments on. Without it, file routes
/// answer 501 files_not_configured; the contract does not change either way.
const FILES_BINDING: &str = "FILES";

/// A file change the core asked for during one request. R2 can only be
/// reached asynchronously, so the Durable Object carries these out after the
/// core has answered and before the reply is sent.
enum FileOp {
    Put(String, Vec<u8>),
    Delete(String),
}

/// Bytes read from R2 that the core needs inside a request (assets and
/// images that a document embeds). Every stored object is written once under
/// a new id and never changed, so a copy is good for as long as it is kept.
#[derive(Default)]
struct Fetched {
    bytes: HashMap<String, Vec<u8>>,
    total: usize,
    /// Ids the core asked for that were not here. If the core refused the
    /// request for them (`fetch_needed`, before writing anything), they are
    /// fetched and the request is run again.
    wanted: Vec<String>,
    /// Ids R2 did not have when fetched: read answers that they are missing
    /// (no second fetch, no second run).
    missing: std::collections::HashSet<String>,
}

/// Keep at most this much in memory; past it the copies are dropped and fetched again when needed.
const FETCHED_MAX: usize = 32 * 1024 * 1024;

/// Uploaded files in R2, one object per file, named by the file's id.
struct R2Store(Rc<RefCell<Vec<FileOp>>>, Rc<RefCell<Fetched>>);

impl FileStore for R2Store {
    /// Bytes the core needs itself. Only what is already fetched can be
    /// answered here (R2 is asynchronous); anything else is noted, and the
    /// Durable Object fetches it and runs the request again.
    fn read(&self, id: &str) -> std::result::Result<Vec<u8>, String> {
        let mut f = self.1.borrow_mut();
        if let Some(b) = f.bytes.get(id) {
            return Ok(b.clone());
        }
        if f.missing.contains(id) {
            return Err("its stored copy is missing from file storage (R2)".to_string());
        }
        if !f.wanted.iter().any(|w| w == id) {
            f.wanted.push(id.to_string());
        }
        Err("its bytes are being fetched from R2".to_string())
    }
    fn fetching(&self, id: &str) -> bool {
        self.1.borrow().wanted.iter().any(|w| w == id)
    }
    fn put(&self, id: &str, bytes: &[u8]) -> std::result::Result<(), String> {
        self.0.borrow_mut().push(FileOp::Put(id.to_string(), bytes.to_vec()));
        Ok(())
    }
    /// Served by the Durable Object from R2, after the core's checks.
    fn get(&self, _id: &str) -> std::result::Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
    fn delete(&self, id: &str) -> std::result::Result<(), String> {
        let mut ops = self.0.borrow_mut();
        // a put this request queued (a kept document of a write that was then
        // refused) is simply dropped: nothing reaches R2
        let before = ops.len();
        ops.retain(|op| !matches!(op, FileOp::Put(p, _) if p == id));
        if ops.len() == before {
            ops.push(FileOp::Delete(id.to_string()));
        }
        Ok(())
    }
}

fn json_error(status: u16, code: &str, message: &str) -> Result<Response> {
    Ok(Response::from_json(&json!({"error": {"code": code, "message": message, "field": null}}))?.with_status(status))
}

fn db_err(e: worker::Error) -> DbErr {
    DbErr { message: e.to_string(), no_rows: false }
}

/// The core writes `?1, ?2, ...`; Durable Object SQL binds plain `?` in order.
/// Rewrite the statement and lay the values out in the order they are used.
fn positional(sql: &str, params: &[Param]) -> (String, Vec<SqlStorageValue>) {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut values = vec![];
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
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
            None if c == '?' && chars.get(i + 1).map(|d| d.is_ascii_digit()).unwrap_or(false) => {
                let mut n = 0usize;
                while let Some(d) = chars.get(i + 1).and_then(|d| d.to_digit(10)) {
                    n = n * 10 + d as usize;
                    i += 1;
                }
                out.push('?');
                values.push(match params.get(n.wrapping_sub(1)) {
                    Some(Param::Int(v)) => SqlStorageValue::Integer(*v),
                    Some(Param::Text(s)) => SqlStorageValue::String(s.clone()),
                    Some(Param::Null) | None => SqlStorageValue::Null,
                });
            }
            None => out.push(c),
        }
        i += 1;
    }
    (out, values)
}

struct DurableSqlite(SqlStorage);

impl DurableSqlite {
    fn run(&self, sql: &str, params: &[Param]) -> std::result::Result<SqlCursor, DbErr> {
        let (sql, values) = positional(sql, params);
        self.0.exec(&sql, values).map_err(db_err)
    }
}

impl Backend for DurableSqlite {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }
    fn execute(&self, sql: &str, params: &[Param]) -> std::result::Result<usize, DbErr> {
        let cursor = self.run(sql, params)?;
        for row in cursor.raw() {
            row.map_err(db_err)?; // the statement runs as the cursor is read
        }
        Ok(cursor.rows_written())
    }
    fn execute_batch(&self, sql: &str) -> std::result::Result<(), DbErr> {
        self.execute(sql, &[]).map(|_| ())
    }
    fn query(&self, sql: &str, params: &[Param]) -> std::result::Result<Vec<Row>, DbErr> {
        let mut out = vec![];
        for row in self.run(sql, params)?.raw() {
            out.push(Row(row
                .map_err(db_err)?
                .into_iter()
                .map(|v| match v {
                    SqlStorageValue::Null | SqlStorageValue::Blob(_) => Cell::Null,
                    SqlStorageValue::Boolean(b) => Cell::Int(b as i64),
                    SqlStorageValue::Integer(i) => Cell::Int(i),
                    // JavaScript has one number type: whole numbers come back as floats
                    SqlStorageValue::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Cell::Int(f as i64),
                    SqlStorageValue::Float(f) => Cell::Real(f),
                    SqlStorageValue::String(s) => Cell::Text(s),
                })
                .collect()));
        }
        Ok(out)
    }
}

#[durable_object]
pub struct Workspace {
    state: State,
    env: Env,
    server: RefCell<Option<Server>>,
    file_ops: Rc<RefCell<Vec<FileOp>>>,
    fetched: Rc<RefCell<Fetched>>,
}

impl Workspace {
    /// Open the workspace the first time this object is asked for anything.
    fn open(&self) -> std::result::Result<Server, String> {
        keelson_core::documents::set_template_logger(|message| console_error!("keelson: {}", message));
        let db = Db::new(Box::new(DurableSqlite(self.state.storage().sql())));
        auth::ensure(&db)?;
        oauth::ensure(&db)?;
        users::ensure(&db)?;
        changes::ensure(&db)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS _worker_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);").map_err(|e| e.to_string())?;
        // The database is the only store here, so it is the source of truth for the contract.
        let contract = match changes::current_yaml(&db) {
            Some(yaml) => changes::parse_and_check(&yaml).map_err(|e| e.join("\n"))?,
            None => Value::Null,
        };
        ensure_tables(&db, &contract)?;
        let public_url = self.env.var("KEELSON_PUBLIC_URL").map(|v| v.to_string()).unwrap_or_default();
        // attachments are on when the Worker has an R2 bucket bound as FILES
        let files: Option<Rc<dyn FileStore>> = self.env.bucket(FILES_BINDING).ok().map(|_| Rc::new(R2Store(self.file_ops.clone(), self.fetched.clone())) as Rc<dyn FileStore>);
        let app = App { db, contract, contract_path: "contract.yaml".to_string(), throttle: users::Throttle::default(), files };
        let mut server = Server::new(app, &public_url, false, true);
        // The first admin must present a setup code, because a Worker is public
        // from the moment it is deployed. Set it yourself as the secret
        // KEELSON_SETUP_CODE, or read the generated one from the Worker's logs.
        // It is kept in the database so it survives this object being restarted.
        let fixed = self.env.secret("KEELSON_SETUP_CODE").map(|s| s.to_string()).ok().filter(|s| !s.trim().is_empty());
        let stored = server.app.db.query_row("SELECT value FROM _worker_meta WHERE key = 'setup_code'", params![], |r| r.get::<_, String>(0)).ok();
        server.setup_code = match (fixed, stored) {
            (Some(code), _) => users::normalize_setup_code(&code),
            (None, Some(code)) => code,
            (None, None) => {
                let code = server.setup_code.clone();
                let _ = server.app.db.execute("INSERT INTO _worker_meta (key, value) VALUES ('setup_code', ?1)", params![code]);
                code
            }
        };
        if users::count(&server.app.db) == 0 {
            console_log!("keelson: no admin account yet. Setup code: {}", server.setup_code);
        }
        Ok(server)
    }
}

impl Workspace {
    /// Reads objects from R2 into memory for the core (see `Fetched`).
    async fn fetch_into_memory(&self, ids: Vec<String>) {
        let missing: Vec<String> = ids.into_iter().filter(|id| !self.fetched.borrow().bytes.contains_key(id)).collect();
        if missing.is_empty() {
            return;
        }
        let Ok(bucket) = self.env.bucket(FILES_BINDING) else { return };
        for id in missing {
            let got = match bucket.get(&id).execute().await {
                Ok(Some(obj)) => match obj.body() {
                    Some(body) => body.bytes().await.ok(),
                    None => None,
                },
                _ => None,
            };
            let Some(bytes) = got else {
                console_error!("keelson: object {} is missing from the R2 bucket (or could not be read); a document that needs it will say so", id);
                self.fetched.borrow_mut().missing.insert(id);
                continue;
            };
            let mut f = self.fetched.borrow_mut();
            if f.total + bytes.len() > FETCHED_MAX {
                f.bytes.clear();
                f.total = 0;
            }
            f.total += bytes.len();
            f.bytes.insert(id, bytes);
        }
    }
}

impl Workspace {
    /// Opens the workspace if this object has not yet.
    fn ensure_open(&self) -> std::result::Result<(), String> {
        let mut slot = self.server.borrow_mut();
        if slot.is_none() {
            *slot = Some(self.open()?);
        }
        Ok(())
    }

    /// Carries out the file changes the core asked for, in R2. The database
    /// has already committed: a put that fails is repaired there
    /// (`forget_unstored`) so no row points at a missing object. Returns the
    /// error to report when an upload or asset version had to be removed; a
    /// kept document is moved into its database row and the write stands.
    async fn apply_file_ops(&self, bucket: &Bucket, ops: Vec<FileOp>) -> Option<String> {
        let mut failed: Option<String> = None;
        for op in ops {
            match op {
                FileOp::Put(id, bytes) => {
                    if let Err(e) = bucket.put(&id, bytes.clone()).execute().await {
                        let what = self.server.borrow().as_ref().map(|s| keelson_core::files::forget_unstored(&s.app.db, &id, &bytes));
                        console_error!("keelson: could not store object {} in R2 ({}): {:?}", id, e, what);
                        if !matches!(what, Some(keelson_core::files::Unstored::Document)) && failed.is_none() {
                            failed = Some(format!("could not store the file: {}", e));
                        }
                    }
                }
                FileOp::Delete(id) => {
                    let _ = bucket.delete(&id).await;
                }
            }
        }
        failed
    }

    /// Sets the alarm to when the earliest queued automation run is due.
    async fn schedule_automations(&self) {
        let next = self.server.borrow().as_ref().and_then(|s| keelson_core::automations::next_due(&s.app.db, &s.app.contract));
        if let Some(at) = next {
            let offset = (at as i64 - keelson_core::unix_millis() as i64).max(0);
            if let Err(e) = self.state.storage().set_alarm(offset).await {
                console_error!("keelson: could not set the automation alarm: {}", e);
            }
        }
    }
}

impl DurableObject for Workspace {
    fn new(state: State, env: Env) -> Self {
        Workspace { state, env, server: RefCell::new(None), file_ops: Rc::new(RefCell::new(Vec::new())), fetched: Rc::new(RefCell::new(Fetched::default())) }
    }

    /// Automations: one slice of the queued runs that are due (about 200 ms or
    /// 100 runs), then the alarm is set again for the next one due. A run that
    /// needs file bytes (a document it issues) waits while they are fetched.
    async fn alarm(&self) -> Result<Response> {
        if let Err(e) = self.ensure_open() {
            return Response::error(format!("Keelson could not open its workspace: {}", e), 500);
        }
        // The file changes a slice asks for are taken at once, before anything
        // is awaited: while this waits, a request may run and clear the
        // shared list.
        let mut ops: Vec<FileOp> = vec![];
        for _ in 0..2 {
            let _ = keelson_core::files::take_fetch_refused();
            let slice = self.server.borrow_mut().as_mut().map(|s| s.run_automations(100, 200)).unwrap_or_default();
            ops.append(&mut self.file_ops.borrow_mut());
            let wanted = std::mem::take(&mut self.fetched.borrow_mut().wanted);
            if !(slice.fetch && !wanted.is_empty()) {
                break;
            }
            self.fetch_into_memory(wanted).await;
        }
        if let (false, Ok(bucket)) = (ops.is_empty(), self.env.bucket(FILES_BINDING)) {
            if let Some(e) = self.apply_file_ops(&bucket, ops).await {
                console_error!("keelson: an automation's file was not stored: {}", e);
            }
        }
        self.schedule_automations().await;
        Response::ok("")
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        if let Err(e) = self.ensure_open() {
            return Response::error(format!("Keelson could not open its workspace: {}", e), 500);
        }
        // the same cap on request bodies, uploads included, as the native
        // program; a font asset may be larger (`assets::body_limit`). The
        // body, the core's copy and the R2 put each hold it once: a 20 MB
        // font is about 60 MB of the Worker's 128 MB while it is uploaded.
        let url = req.url()?;
        let max_mb = self.env.var("KEELSON_MAX_UPLOAD_MB").ok().and_then(|v| v.to_string().trim().parse::<f64>().ok()).filter(|n| *n > 0.0).unwrap_or(10.0);
        let host_max = (max_mb * 1024.0 * 1024.0) as u64;
        keelson_core::files::set_upload_max(host_max);
        let limit = self.server.borrow().as_ref().map(|s| keelson_core::assets::body_limit(&s.app.contract, &req.method().to_string(), url.path(), host_max)).unwrap_or(host_max);
        let max = limit as usize;
        let too_large = || json_error(413, "too_large", &keelson_core::assets::too_large_message(limit, host_max, max_mb));
        if req.headers().get("Content-Length")?.and_then(|v| v.trim().parse::<usize>().ok()).map(|n| n > max).unwrap_or(false) {
            return too_large();
        }
        let body = req.bytes().await.unwrap_or_default();
        if body.len() > max {
            return too_large();
        }
        let mut headers: Vec<(String, String)> = req.headers().entries().collect();
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("x-forwarded-proto")) {
            headers.push(("X-Forwarded-Proto".to_string(), url.scheme().to_string()));
        }
        let request = CoreRequest {
            method: req.method().to_string(),
            path: url.path().to_string(),
            query: url.query().unwrap_or("").to_string(),
            body,
            headers,
            // nothing reaches a Worker "from this machine"
            peer_loopback: false,
            // set by Cloudflare itself on a Worker, for the audit log
            peer_ip: req.headers().get("CF-Connecting-IP").ok().flatten(),
        };
        // A write may issue a document, which embeds its assets: fetch those
        // first (only the assets of documents this write may keep, a font
        // only when a layout uses it), so the write does not have to run twice.
        if request.method != "GET" && request.method != "HEAD" {
            let ids = self.server.borrow().as_ref().map(|s| keelson_core::documents::prefetch_file_ids(&s.app.db, &s.app.contract, &request.path)).unwrap_or_default();
            self.fetch_into_memory(ids).await;
        }
        let _ = keelson_core::files::take_fetch_refused();
        let mut out = self.server.borrow_mut().as_mut().unwrap().handle(&request);
        // The core needed bytes it did not have (a document's images) and
        // refused the request with `fetch_needed` before writing anything, a
        // document number included (`documents::prepare` runs first): fetch
        // them and run it once more. A request that was not refused that way is
        // never run again (it may have written), whatever it asked for.
        let wanted = std::mem::take(&mut self.fetched.borrow_mut().wanted);
        if keelson_core::files::take_fetch_refused() && !wanted.is_empty() {
            self.file_ops.borrow_mut().clear();
            self.fetch_into_memory(wanted).await;
            out = self.server.borrow_mut().as_mut().unwrap().handle(&request);
            let _ = keelson_core::files::take_fetch_refused();
        }
        self.fetched.borrow_mut().wanted.clear();
        // No borrow of the server is held from here on: other requests may run
        // while R2 is awaited.
        let ops: Vec<FileOp> = std::mem::take(&mut *self.file_ops.borrow_mut());
        // a write that queued automation runs: the alarm runs them
        if keelson_core::automations::take_queued() {
            self.schedule_automations().await;
        }
        if !ops.is_empty() || out.serve_file.is_some() {
            let bucket = self.env.bucket(FILES_BINDING)?;
            if let Some(msg) = self.apply_file_ops(&bucket, ops).await {
                return json_error(500, "file_store_error", &msg);
            }
            if let Some(id) = out.serve_file.take() {
                let body = match bucket.get(&id).execute().await? {
                    Some(obj) => match obj.body() {
                        Some(b) => b.bytes().await?,
                        None => Vec::new(),
                    },
                    None => {
                        console_error!("keelson: object {} is recorded but missing from the R2 bucket", id);
                        return json_error(500, "file_missing", &format!("the stored copy of `{}` is missing from file storage (R2); it may not have been stored. See the Worker's logs.", id));
                    }
                };
                out.body = body;
            }
        }
        let mut resp = if out.body.is_empty() { Response::empty()? } else { Response::from_bytes(out.body)? }.with_status(out.status);
        let h = resp.headers_mut();
        h.set("Content-Type", &out.content_type)?;
        for (k, v) in out.headers {
            h.append(&k, &v)?;
        }
        Ok(resp)
    }
}

/// Every request goes to the one Durable Object that is this workspace.
#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let workspace = env.durable_object("WORKSPACE")?.id_from_name("workspace")?.get_stub()?;
    workspace.fetch_with_request(req).await
}
