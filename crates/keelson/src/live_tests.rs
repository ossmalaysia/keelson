//! The live feed over the shared HTTP routes and the native socket loop.
use crate::migrate_tests::Dir;
use crate::test_support::{root, run_all};
use crate::live_stream::{Streams, Timing};
use keelson_core::{auth, http, live, params, users, App};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};

const CONTRACT: &str = r#"
app: { title: Live tests }
roles:
  sales: { title: Sales }
  ops: { title: Operations }
entities:
  Deal:
    fields:
      name: { type: text }
  Task:
    fields:
      title: { type: text }
    access:
      - { roles: [ops], allow: [all] }
automations:
  kickoff:
    run_as: ops
    when: { entity: Deal, created: true }
    do:
      - create: { entity: Task, data: { title: "'Follow up'" } }
"#;

fn request(method: &str, url: &str, headers: &[(&str, &str)], body: Value) -> http::Request {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    http::Request {
        method: method.into(), path: path.into(), query: query.into(),
        body: if body.is_null() { vec![] } else { body.to_string().into_bytes() },
        headers: headers.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        peer_loopback: true, peer_ip: Some("127.0.0.1".into()),
    }
}

pub(crate) fn test_app(dir: &Dir) -> App {
    let contract = dir.s("contract.yaml");
    std::fs::write(&contract, CONTRACT).unwrap();
    crate::open_app(&contract, &dir.s("data.db")).unwrap()
}

fn server() -> (Dir, http::Server) {
    let dir = Dir::new("live");
    let app = test_app(&dir);
    (dir, http::Server::new(app, "", false, false))
}

fn json_body(response: http::Response, status: u16) -> Value {
    let value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(response.status, status, "{value}");
    value
}

fn check(server: &mut http::Server, header: (&str, &str), since: Option<&Value>) -> Value {
    let url = since.map_or("/api/v1/live".into(), |v| format!("/api/v1/live?since={}", v["cursor"].as_str().unwrap()));
    json_body(server.handle(&request("GET", &url, &[header], Value::Null)), 200)
}

pub(crate) fn audit(db: &keelson_core::Connection, entity: &str, id: &str) {
    db.execute("INSERT INTO _audit (entity, record_id) VALUES (?1, ?2)", params![entity, id]).unwrap();
}

pub(crate) fn notify(db: &keelson_core::Connection, user: &str, id: &str) {
    db.execute("INSERT INTO _notifications (id, \"user\", title, created_at) VALUES (?1, ?2, 'Alert', '2026-01-01')", params![id, user]).unwrap();
}

#[test]
fn live_routes_authentication_and_query() {
    let (_dir, mut s) = server();
    let key = format!("Bearer {}", auth::create(&s.app.db, "key", auth::Scope::Use, &[]).unwrap());
    for path in ["/api/v1/live", "/api/v1/live/stream"] {
        assert_eq!(s.handle(&request("GET", path, &[], Value::Null)).status, 401);
        let url = format!("{path}?other=1");
        let err = json_body(s.handle(&request("GET", &url, &[("Authorization", &key)], Value::Null)), 400);
        assert_eq!(err["error"]["code"], "unknown_filter");
    }
    let unsupported = s.handle(&request("GET", "/api/v1/live/stream", &[("Authorization", &key)], Value::Null));
    assert_eq!(json_body(unsupported, 501)["error"]["code"], "stream_not_supported");
}

#[test]
fn live_types_and_unread_are_scoped() {
    let (_dir, mut s) = server();
    users::create(&s.app.db, "sue", "some secret password", auth::Scope::Use).unwrap();
    users::set_roles(&s.app.db, "sue", &["sales".into()]).unwrap();
    let cookie = format!("{}={}", users::COOKIE, users::start_session(&s.app.db, "sue").unwrap());
    let limited = ("Cookie", cookie.as_str());
    let key = format!("Bearer {}", auth::create(&s.app.db, "sue", auth::Scope::Use, &["sales".into()]).unwrap());
    let narrowed = ("Authorization", key.as_str());
    let baseline = check(&mut s, limited, None);
    for entity in ["Task", "_user", "_key", "_change", "_file", "Removed"] {
        audit(&s.app.db, entity, "private-id");
    }
    let hidden = check(&mut s, limited, Some(&baseline));
    let quiet = check(&mut s, limited, Some(&hidden));
    assert_ne!(hidden["cursor"], baseline["cursor"]);
    assert_eq!(hidden, quiet);
    assert_eq!(hidden["types"], json!([]));
    for id in ["first", "second"] { audit(&s.app.db, "Deal", id); }
    notify(&s.app.db, "sue", "mine");
    notify(&s.app.db, "other", "theirs");
    let changed = check(&mut s, limited, Some(&baseline));
    assert_eq!(changed["types"], json!(["Deal"]));
    assert_eq!(changed.as_object().unwrap().len(), 6);
    assert_eq!(changed["unread"], 1);
    assert_eq!(json_body(s.handle(&request("GET", "/api/v1/notifications", &[limited], Value::Null)), 200)["unread"], changed["unread"]);
    let ident = json_body(s.handle(&request("GET", "/api/v1/whoami", &[limited], Value::Null)), 200);
    assert_eq!(changed["contract_version"], ident["contract_version"]);
    assert_eq!(changed["build"], ident["build"]);
    let changed = check(&mut s, narrowed, Some(&baseline));
    assert_eq!(changed["types"], json!(["Deal"]));
    assert_eq!(changed["unread"], 0);
    assert_eq!(json_body(s.handle(&request("GET", "/api/v1/notifications", &[narrowed], Value::Null)), 200)["unread"], changed["unread"]);
    // An OAuth grant acts for the person and sees their current roles and inbox.
    use sha2::{Digest, Sha256};
    let token = "kat_live_test";
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    s.app.db.execute("INSERT INTO _oauth_tokens (hash, kind, actor, scope, expires) VALUES (?1, 'access', 'sue', 'use', 9999999999)", params![hash]).unwrap();
    let oauth = check(&mut s, ("Authorization", &format!("Bearer {token}")), Some(&baseline));
    assert_eq!(oauth["types"], json!(["Deal"]));
    assert_eq!(oauth["unread"], 1);
    let owner = format!("Bearer {}", auth::create(&s.app.db, "owner", auth::Scope::Owner, &[]).unwrap());
    assert_eq!(check(&mut s, ("Authorization", &owner), Some(&baseline))["types"], json!(["Deal", "Task"]));
}

#[test]
fn live_cursor_resets_on_invalid_or_restored_log_and_resumes_from_empty() {
    let (_dir, mut s) = server();
    let key = format!("Bearer {}", auth::create(&s.app.db, "key", auth::Scope::Owner, &[]).unwrap());
    let header = ("Authorization", key.as_str());
    let empty = check(&mut s, header, None);
    assert_eq!(empty["reset"], true);
    assert_eq!(check(&mut s, header, Some(&empty))["reset"], false);
    assert_eq!(check(&mut s, header, Some(&json!({"cursor": "broken"})))["reset"], true);
    audit(&s.app.db, "Deal", "first");
    let first = check(&mut s, header, Some(&empty));
    assert_eq!(first["types"], json!(["Deal"]));
    audit(&s.app.db, "Task", "second");
    let second = check(&mut s, header, Some(&first));
    assert_eq!(second["types"], json!(["Task"]));
    assert_eq!(check(&mut s, header, Some(&second))["types"], json!([]));
    s.app.db.execute("DELETE FROM _audit WHERE rowid = 2", []).unwrap();
    let shorter = check(&mut s, header, Some(&second));
    assert_eq!(shorter["reset"], true);
    assert_eq!(shorter["cursor"], first["cursor"]);
    audit(&s.app.db, "Task", "from-restored-database");
    let replaced = check(&mut s, header, Some(&second));
    assert_eq!(replaced["reset"], true);
    assert_ne!(replaced["cursor"], second["cursor"]);
}

#[test]
fn live_sees_mcp_automation_and_approved_contract() {
    let (_dir, mut s) = server();
    let key = format!("Bearer {}", auth::create(&s.app.db, "key", auth::Scope::Owner, &[]).unwrap());
    let header = ("Authorization", key.as_str());
    let before = check(&mut s, header, None);
    let result = json_body(s.handle(&request("POST", "/mcp", &[header], json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "create_record", "arguments": {"entity": "Deal", "data": {"name": "Deal from MCP"}}}
    }))), 200);
    assert_ne!(result["result"]["isError"], true, "{result}");
    let mcp = check(&mut s, header, Some(&before));
    assert_eq!(mcp["types"], json!(["Deal"]));
    run_all(&s.app);
    let automation = check(&mut s, header, Some(&mcp));
    assert_eq!(automation["types"], json!(["Task"]));
    approve(&mut s.app);
    let approved = check(&mut s, header, Some(&automation));
    assert_eq!(approved["types"], json!([]));
    assert_eq!(approved["contract_version"], 2);
}

pub(crate) fn approve(app: &mut App) {
    let yaml = CONTRACT.replace("Live tests", "Approved live tests").replace("roles: [ops]", "roles: [ops, sales]");
    let (_, proposed) = keelson_core::route(app, &root(), "POST", "/api/v1/changes", &json!({"summary": "Open tasks to Sales", "contract": yaml}).to_string()).unwrap();
    let id = proposed["id"].as_str().unwrap();
    keelson_core::route(app, &root(), "POST", &format!("/api/v1/changes/{id}/approve"), "{}").unwrap();
}

#[test]
fn live_walks_a_large_backlog_without_skipping() {
    let (_dir, mut s) = server();
    let key = format!("Bearer {}", auth::create(&s.app.db, "key", auth::Scope::Owner, &[]).unwrap());
    let header = ("Authorization", key.as_str());
    let before = check(&mut s, header, None);
    s.app.db.execute_batch("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 4096)
                            INSERT INTO _audit (entity, record_id) SELECT 'Deal', i FROM n;").unwrap();
    audit(&s.app.db, "Task", "after page");
    let first = check(&mut s, header, Some(&before));
    assert_eq!(first["types"], json!(["Deal"]));
    let second = check(&mut s, header, Some(&first));
    assert_eq!(second["types"], json!(["Task"]));
    assert_eq!(check(&mut s, header, Some(&second))["types"], json!([]));
}

#[test]
fn live_postgres_sees_late_commits_in_the_overlap() {
    let Some(pg) = crate::migrate_tests::PgDb::new("live") else {
        crate::migrate_tests::skip_note("live_postgres");
        return;
    };
    let db = crate::backends::open(&pg.url).unwrap();
    let contract = keelson_core::changes::parse_and_check(CONTRACT).unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    let check = |cursor: Option<&str>| db.read_snapshot(|| live::delta(&db, cursor)).unwrap().unwrap();
    let mut writer = crate::backends::pg_connect(&pg.url).unwrap();
    let mut late = writer.transaction().unwrap();
    late.execute("INSERT INTO _audit (entity) VALUES ('Task')", &[]).unwrap();
    let empty = check(None);
    audit(&db, "Deal", "commits first");
    let first = check(Some(&empty.cursor));
    assert_eq!(first.visible_types(&contract, &root()), ["Deal"]);
    late.commit().unwrap();
    let second = check(Some(&first.cursor));
    assert_eq!(second.visible_types(&contract, &root()), ["Task"]);
    assert!(check(Some(&second.cursor)).visible_types(&contract, &root()).is_empty());
}

struct SocketServer {
    app: App,
    addr: SocketAddr,
    streams: Arc<Streams>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
    _dir: Dir,
}

impl SocketServer {
    fn start(dev: bool) -> Self {
        let dir = Dir::new("live-socket");
        let app = test_app(&dir);
        let streams = Streams::start(&dir.s("data.db"), Timing { poll: Duration::from_millis(40), heartbeat: Duration::from_millis(180) }).unwrap();
        let server = tiny_http::Server::http_with_handoff("127.0.0.1:0", live::STREAM_PATH).unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (stop_worker, worker_streams, db_path) = (stop.clone(), streams.clone(), dir.s("data.db"));
        let worker = std::thread::spawn(move || {
            let db = crate::backends::open(&db_path).unwrap();
            let contract = keelson_core::changes::parse_and_check(CONTRACT).unwrap();
            let app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
            let mut core = http::Server::new(app, "", dev, false);
            core.trust_proxy = true;
            while !stop_worker.load(Ordering::Relaxed) {
                if let Some(req) = server.recv_timeout(Duration::from_millis(40)).unwrap() {
                    crate::answer(req, &mut core, 1024 * 1024, 1.0, None, &crate::Runner::Inline, &worker_streams);
                }
            }
        });
        Self { app, addr, streams, stop, worker: Some(worker), _dir: dir }
    }

    fn key(&self, name: &str) -> String {
        format!("Bearer {}", auth::create(&self.app.db, name, auth::Scope::Use, &["sales".into()]).unwrap())
    }

    fn open(&self, authorization: &str) -> Wire {
        Wire::open(self.addr, "GET", live::STREAM_PATH, "1.1", &[("Authorization", authorization)])
    }
}

impl Drop for SocketServer {
    fn drop(&mut self) {
        self.streams.stop();
        self.stop.store(true, Ordering::Relaxed);
        self.worker.take().unwrap().join().unwrap();
    }
}

struct Wire {
    reader: BufReader<TcpStream>,
    status: u16,
    headers: HashMap<String, String>,
}

impl Wire {
    fn open(addr: SocketAddr, method: &str, url: &str, version: &str, headers: &[(&str, &str)]) -> Self {
        let mut socket = TcpStream::connect(addr).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        write!(socket, "{method} {url} HTTP/{version}\r\nHost: localhost\r\n").unwrap();
        for (k, v) in headers { write!(socket, "{k}: {v}\r\n").unwrap(); }
        socket.write_all(b"\r\n").unwrap();
        let mut reader = BufReader::new(socket);
        let status = Self::line(&mut reader).split_whitespace().nth(1).unwrap().parse().unwrap();
        let mut response = HashMap::new();
        loop {
            let line = Self::line(&mut reader);
            if line == "\r\n" { break; }
            let (key, val) = line.split_once(':').unwrap();
            response.insert(key.to_ascii_lowercase(), val.trim().into());
        }
        Self { reader, status, headers: response }
    }

    fn line(reader: &mut BufReader<TcpStream>) -> String {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line
    }

    fn frame(&mut self) -> Option<String> {
        if self.headers.contains_key("transfer-encoding") {
            let line = Self::line(&mut self.reader);
            let size = usize::from_str_radix(line.trim_end_matches("\r\n"), 16).unwrap();
            let mut bytes = vec![0; size];
            self.reader.read_exact(&mut bytes).unwrap();
            assert_eq!(Self::line(&mut self.reader), "\r\n");
            (size > 0).then(|| String::from_utf8(bytes).unwrap())
        } else {
            let mut text = String::new();
            loop {
                let line = Self::line(&mut self.reader);
                if line.is_empty() { return None; }
                text.push_str(&line);
                if line == "\n" { return Some(text); }
            }
        }
    }

    fn next_live(&mut self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let frame = self.frame().unwrap();
            if frame == ": hb\n\n" {
                assert!(Instant::now() < deadline, "no live event within 3 seconds");
                continue;
            }
            let mut lines = frame.lines();
            assert_eq!(lines.next(), Some("event: live"), "{frame}");
            let id = lines.next().unwrap().strip_prefix("id: ").unwrap();
            let data: Value = serde_json::from_str(lines.next().unwrap().strip_prefix("data: ").unwrap()).unwrap();
            assert_eq!(data["cursor"], id);
            assert_eq!(lines.next(), Some(""));
            return data;
        }
    }

    fn end(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match self.frame().as_deref() {
                Some(": hb\n\n") => assert!(Instant::now() < deadline, "stream did not close"),
                Some("event: end\ndata: {}\n\n") => break,
                frame => panic!("expected end event, got {frame:?}"),
            }
        }
        assert!(self.frame().is_none());
        assert_eq!(self.reader.read(&mut [0]).unwrap(), 0);
    }

    fn body(mut self) -> Value {
        let mut bytes = vec![0; self.headers["content-length"].parse().unwrap()];
        self.reader.read_exact(&mut bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[test]
fn live_stream_framing_catchup_heartbeats_and_proxy_security() {
    let s = SocketServer::start(false);
    let auth = s.key("limited");
    let header = ("Authorization", auth.as_str());
    let baseline = Wire::open(s.addr, "GET", "/api/v1/live", "1.1", &[header]).body();
    audit(&s.app.db, "Deal", "catch-up");
    let mut wire = Wire::open(s.addr, "GET", "/api/v1/live/stream?since=broken", "1.1",
        &[header, ("Last-Event-ID", baseline["cursor"].as_str().unwrap()), ("X-Forwarded-For", "203.0.113.7"), ("X-Forwarded-Proto", "https")]);
    assert_eq!(wire.status, 200);
    for (name, value) in [("content-type", "text/event-stream"), ("cache-control", "no-store, no-transform"),
        ("x-accel-buffering", "no"), ("transfer-encoding", "chunked"), ("connection", "close"),
        ("x-content-type-options", "nosniff"), ("x-frame-options", "DENY"), ("strict-transport-security", "max-age=31536000")] {
        assert_eq!(wire.headers[name], value);
    }
    let first = wire.next_live();
    assert_eq!(first["reset"], false);
    assert_eq!(first["types"], json!(["Deal"]));
    for entity in ["Task", "_key", "_change", "_file"] { audit(&s.app.db, entity, "hidden"); }
    for _ in 0..2 { assert_eq!(wire.frame().as_deref(), Some(": hb\n\n")); }
    audit(&s.app.db, "Deal", "arrives live");
    assert_eq!(wire.next_live()["types"], json!(["Deal"]));
    let head = Wire::open(s.addr, "HEAD", live::STREAM_PATH, "1.1", &[header]);
    assert_eq!(head.status, 200);
    assert_eq!(head.headers["content-type"], "text/event-stream");
    let post = Wire::open(s.addr, "POST", live::STREAM_PATH, "1.1", &[header]);
    assert_eq!(post.status, 405);
    assert_eq!(post.headers["allow"], "GET, HEAD");
    let mut old = Wire::open(s.addr, "GET", live::STREAM_PATH, "1.0", &[header, ("Connection", "keep-alive")]);
    assert_eq!(old.status, 200);
    assert_eq!(old.headers["connection"], "close");
    assert!(!old.headers.contains_key("transfer-encoding"));
    assert_eq!(old.next_live()["reset"], true);
    s.streams.stop();
    wire.end();
    old.end();
}

#[test]
fn live_stream_rechecks_sessions_keys_and_roles_and_follows_approval() {
    let mut s = SocketServer::start(false);
    for url in ["/api/v1/live", live::STREAM_PATH] {
        assert_eq!(Wire::open(s.addr, "GET", url, "1.1", &[]).status, 401);
    }
    users::create(&s.app.db, "sue", "some secret password", auth::Scope::Use).unwrap();
    let token = users::start_session(&s.app.db, "sue").unwrap();
    let cookie = format!("{}={token}", users::COOKIE);
    let mut session = Wire::open(s.addr, "GET", live::STREAM_PATH, "1.1", &[("Cookie", &cookie)]);
    assert_eq!(session.next_live()["unread"], 0);
    let auth = s.key("robot");
    let mut key = s.open(&auth);
    assert_eq!(key.next_live()["contract_version"], 1);
    notify(&s.app.db, "other", "theirs");
    assert_eq!(session.frame().as_deref(), Some(": hb\n\n"));
    notify(&s.app.db, "sue", "mine");
    assert_eq!(session.next_live()["unread"], 1);
    approve(&mut s.app);
    assert_eq!(session.next_live()["contract_version"], 2);
    assert_eq!(key.next_live()["contract_version"], 2);
    users::set_roles(&s.app.db, "sue", &["sales".into()]).unwrap();
    audit(&s.app.db, "Task", "newly visible");
    assert_eq!(session.next_live()["types"], json!(["Task"]));
    assert_eq!(key.next_live()["types"], json!(["Task"]));
    assert_eq!(Wire::open(s.addr, "POST", "/api/v1/auth/logout", "1.1", &[("Cookie", &cookie)]).status, 200);
    auth::revoke(&s.app.db, "robot");
    session.end();
    key.end();
}

#[test]
fn live_streams_leave_a_single_worker_free_and_release_slots() {
    let s = SocketServer::start(true);
    assert_eq!(Wire::open(s.addr, "GET", live::STREAM_PATH, "1.1", &[("X-Forwarded-For", "203.0.113.7")]).status, 401);
    let mut dev = Wire::open(s.addr, "GET", live::STREAM_PATH, "1.1", &[]);
    assert_eq!(dev.next_live()["reset"], true);
    let key = s.key("first");
    let other = s.key("other");
    let mut many: Vec<_> = (0..10).map(|i| s.open(if i < 6 { &key } else { &other })).collect();
    for wire in &mut many { assert_eq!(wire.next_live()["reset"], true); }
    let denied = s.open(&key);
    assert_eq!(denied.status, 429);
    assert_eq!(denied.body()["error"]["code"], "too_many_streams");
    let response = Wire::open(s.addr, "GET", "/api/v1/records/Deal", "1.1", &[("Authorization", &key)]);
    assert_eq!(response.status, 200);
    drop(many.remove(0));
    let start = Instant::now();
    loop {
        let mut wire = s.open(&key);
        if wire.status == 200 {
            assert_eq!(wire.next_live()["reset"], true);
            break;
        }
        assert_eq!(wire.status, 429);
        assert!(start.elapsed() < Duration::from_secs(3));
        std::thread::sleep(Duration::from_millis(50));
    }
    // Reserve the remaining slots with separate principals without creating
    // hundreds of writer threads in the everyday test suite.
    let limit_probe = s.key("total-limit");
    let socket = TcpStream::connect(s.addr).unwrap();
    let mut reservations = Vec::new();
    for i in 0..200 {
        let mut actor = root();
        actor.owner = Some(format!("person-{i}"));
        let sub = live::Subscription { actor, credentials: live::Credentials::Dev, since: None };
        match s.streams.admit(sub, Some(socket.try_clone().unwrap())) {
            Ok(slot) => reservations.push(slot),
            Err((429, "too_many_streams", _, _)) => break,
            Err(error) => panic!("{error:?}"),
        }
    }
    assert!(reservations.len() >= 189);
    let denied = s.open(&limit_probe);
    assert_eq!(denied.status, 429);
    assert_eq!(denied.body()["error"]["code"], "too_many_streams");
}
