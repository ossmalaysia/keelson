use crate::{backup::Scratch, backup_s3::Http, backup_server::Manager};
use keelson_core::{backups::Host, auth::{Actor, Scope}};
use serde_json::{json, Value};
use std::{fs, sync::{Arc, atomic::{AtomicBool, Ordering::Relaxed}, mpsc::{self, Receiver, Sender}}, time::Duration};

struct ResetTime;
impl Drop for ResetTime { fn drop(&mut self) { keelson_core::set_time(None); } }

fn fixture() -> (Scratch, std::sync::Arc<Manager>) {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let contract = tmp.0.join("contract.yaml");
    fs::write(&contract, "app:\n  name: test\nentities: {}\n").unwrap();
    let db = tmp.0.join("keelson.db");
    let conn = crate::backends::open(db.to_str().unwrap()).unwrap();
    keelson_core::users::ensure(&conn).unwrap();
    conn.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('admin', 'owner', '', '', 1, '2026-01-01')", keelson_core::params![]).unwrap();
    conn.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('staff', 'use', '', '', 1, '2026-01-01')", keelson_core::params![]).unwrap();
    let manager = Manager::new(contract.to_str().unwrap(), db.to_str().unwrap());
    (tmp, manager)
}
fn saved_status(tmp: &Scratch) -> Value {
    serde_json::from_slice(&fs::read(tmp.0.join("backups/status.json")).unwrap()).unwrap()
}
fn restart(tmp: &Scratch) -> Arc<Manager> {
    Manager::new(tmp.0.join("contract.yaml").to_str().unwrap(), tmp.0.join("keelson.db").to_str().unwrap())
}
fn notifications(tmp: &Scratch) -> Vec<String> {
    let db = crate::backends::open(tmp.0.join("keelson.db").to_str().unwrap()).unwrap();
    db.prepare("SELECT title FROM _notifications WHERE \"user\"='admin' ORDER BY rowid").unwrap()
        .query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}
#[test]
fn backup_settings_secrets_once_private_and_rotation() {
    let (tmp, m) = fixture();
    let setup = m.call("settings", &json!({"provider":"folder","path": tmp.0.join("copies"),"token":"secret-token", "access_key":"secret-access", "secret_key":"secret-password"})).unwrap();
    let key = setup["recovery_key"].as_str().unwrap();
    for v in [m.call("status", &json!({})).unwrap(), m.call("settings", &json!({"keep":2})).unwrap()] {
        let text = v.to_string();
        for secret in [key, "secret-token", "secret-access", "secret-password"] { assert!(!text.contains(secret)); }
    }
    let rotated = m.call("settings", &json!({"rotate_key":true})).unwrap();
    assert_ne!(rotated["recovery_key"], key);
    assert!(m.call("settings", &json!({"recovery_key":key})).is_err());
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        for name in ["settings.json", "status.json"] { assert_eq!(fs::metadata(tmp.0.join("backups").join(name)).unwrap().permissions().mode() & 0o777, 0o600); }
    }
}
#[test]
fn backup_scope_checks_and_worker_status() {
    for scope in [Scope::Use, Scope::Build, Scope::Owner] {
        let actor = Actor { via: keelson_core::auth::Via::Screen, client: Some("test".into()), owner: None, name:"test".into(), scope, all_data:false, key:true, roles:vec![] };
        keelson_core::backups::set_host(None);
        let status = keelson_core::backups::call(&actor, "status", &json!({}));
        assert_eq!(status.is_ok(), scope >= Scope::Build);
        for action in ["settings", "run", "check", "verify", "buckets", "create-bucket", "cloudflare-start", "cloudflare-finish", "cloudflare-disconnect"] {
            let err = keelson_core::backups::call(&actor, action, &json!({})).unwrap_err();
            assert_eq!(err.0, if scope == Scope::Owner {409} else {403});
        }
    }
}
#[test]
fn backup_failure_recorded_notifies_and_recovery_notifies() {
    let _reset = ResetTime;
    let (tmp, m) = fixture();
    let path = tmp.0.join("blocked"); fs::write(&path, "not a folder").unwrap();
    m.call("settings", &json!({"path": path})).unwrap();
    keelson_core::set_time(Some(1_800_000_000_000));
    for _ in 0..3 {
        assert!(m.call("run", &json!({})).is_err());
    }
    assert_eq!(notifications(&tmp), ["Backup failed"]);
    let status = m.call("status", &json!({})).unwrap();
    assert!(status["status"]["last_error"].is_string());
    // Creating the destination failed with a raw filesystem error.
    assert_eq!(status["status"]["runs"][0]["detail"], "backup failed; see backup status");
    fs::remove_file(&path).unwrap();
    m.call("run", &json!({})).unwrap();
    let status = m.call("status", &json!({})).unwrap();
    assert!(status["status"]["last_error"].is_null());
    assert!(status["status"]["runs"][0]["detail"].is_null());
    assert_eq!(status["backups"].as_array().unwrap().len(), 1);
    assert_eq!(notifications(&tmp), ["Backup failed", "Backups are working again"]);
    fs::rename(&path, tmp.0.join("copies")).unwrap();
    fs::write(&path, "not a folder").unwrap();
    assert!(m.run(false).is_err());
    assert_eq!(notifications(&tmp), ["Backup failed", "Backups are working again", "Backup failed"]);
    let db = crate::backends::open(tmp.0.join("keelson.db").to_str().unwrap()).unwrap();
    let count: i64 = db.query_row("SELECT COUNT(*) FROM _notifications WHERE \"user\"='staff'", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
}
#[test]
fn backup_status_caches_folder_list_until_a_run_settings_or_check() {
    let (tmp, m) = fixture();
    let _reset = ResetTime;
    let now = 1_796_292_000_000;
    keelson_core::set_time(Some(now));
    let path = tmp.0.join("copies");
    fs::create_dir(&path).unwrap();
    let add = |name: &str| fs::write(path.join(name), b"copy").unwrap();
    add("keelson-test-20260101-000000.kbak");
    add("keelson-other-20260101-000000.kbak");
    m.call("settings", &json!({"path":path})).unwrap();
    let backups = || m.call("status", &json!({})).unwrap()["backups"].as_array().unwrap().clone();
    assert_eq!(backups().len(), 1);
    add("keelson-test-20260102-000000.kbak");
    assert_eq!(backups().len(), 1);
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    assert_eq!(backups().len(), 1);
    m.run(false).unwrap();
    assert_eq!(backups().len(), 3);

    add("keelson-test-20260103-000000.kbak");
    m.call("settings", &json!({})).unwrap();
    assert_eq!(backups().len(), 4);
    add("keelson-test-20260104-000000.kbak");
    m.call("check", &json!({})).unwrap();
    assert_eq!(backups().len(), 5);

    let contract = tmp.0.join("contract.yaml");
    let other = Manager::new(contract.to_str().unwrap(), tmp.0.join("keelson.db").to_str().unwrap());
    keelson_core::set_time(Some(now + 1_000));
    other.run(false).unwrap();
    assert_eq!(backups().len(), 6);
    add("keelson-other-20260102-000000.kbak");
    fs::write(contract, "app:\n  name: other\nentities: {}\n").unwrap();
    let listed = backups();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["name"], "keelson-other-20260101-000000.kbak");
}

#[test]
fn backup_status_retries_a_failed_folder_list() {
    let (tmp, m) = fixture();
    let path = tmp.0.join("copies");
    m.call("settings", &json!({"path":path})).unwrap();
    let status = || m.call("status", &json!({})).unwrap();
    let failed = status();
    assert_eq!(failed["list_error"], "Cannot list backups. Check the provider connection.");
    assert!(failed.get("listed_at").is_none());
    fs::create_dir(&path).unwrap();
    fs::write(path.join("keelson-test-20260101-000000.kbak"), b"copy").unwrap();
    let listed = status();
    assert!(listed.get("list_error").is_none());
    assert_eq!(listed["backups"][0]["name"], "keelson-test-20260101-000000.kbak");
}

const LIST_WAIT: Duration = Duration::from_secs(5);
const LISTED_AT: u64 = 1_796_292_000_000;
const OLD_ARCHIVE: &str = "keelson-test-20260101-000000.kbak";
const NEW_ARCHIVE: &str = "keelson-test-20260102-000000.kbak";
type ListReply = Option<(u64, &'static str)>;

fn with_blocked_archive_lists(test: impl FnOnce(&Arc<Manager>, Receiver<Sender<ListReply>>)) {
    let (_tmp, manager) = fixture();
    let _reset = ResetTime;
    manager.call("settings", &json!({"provider":"s3","endpoint":"http://example.test","bucket":"backups",
        "access_key":"test-access","secret_key":"test-secret","path_style":true})).unwrap();
    let (requests, started) = mpsc::channel();
    let first = AtomicBool::new(true);
    Http::with_stub(Arc::new(move |method, url, _, _, _| {
        assert_eq!(method, "GET");
        assert!(url.ends_with("?list-type=2"));
        let reply = if first.swap(false, Relaxed) {
            Some((LISTED_AT, OLD_ARCHIVE))
        } else {
            let (reply, response) = mpsc::channel();
            requests.send(reply).unwrap();
            response.recv_timeout(LIST_WAIT).unwrap()
        };
        let Some((time, name)) = reply else { return Err(std::io::Error::other("test list failure").into()); };
        keelson_core::set_time(Some(time));
        let body = format!("<ListBucketResult><Contents><Key>{name}</Key><Size>4</Size></Contents><IsTruncated>false</IsTruncated></ListBucketResult>");
        Ok(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).parse().unwrap())
    }), || test(&manager, started));
}

fn backup_status(manager: &Manager) -> Value { manager.call("status", &json!({})).unwrap() }

#[test]
fn backup_status_serves_stale_archives_during_one_refresh() {
    with_blocked_archive_lists(|m, started| {
        let first = backup_status(m);
        assert_eq!(first["backups"][0]["name"], OLD_ARCHIVE);
        assert_eq!(first["listed_at"], keelson_core::iso(LISTED_AT));
        m.age_archive_list();
        assert_eq!(backup_status(m), first);
        let refresh = started.recv_timeout(LIST_WAIT).unwrap();
        for _ in 0..3 { assert_eq!(backup_status(m), first); }
        refresh.send(Some((LISTED_AT + 1_000, NEW_ARCHIVE))).unwrap();
        assert_eq!(m.wait_for_archive_listings(2), 2);
        let updated = backup_status(m);
        assert_eq!(updated["backups"][0]["name"], NEW_ARCHIVE);
        assert_eq!(updated["listed_at"], keelson_core::iso(LISTED_AT + 1_000));
    });
}

#[test]
fn backup_status_keeps_stale_archives_after_a_failed_refresh() {
    with_blocked_archive_lists(|m, started| {
        let first = backup_status(m);
        m.age_archive_list();
        assert_eq!(backup_status(m), first);
        started.recv_timeout(LIST_WAIT).unwrap().send(None).unwrap();
        assert_eq!(m.wait_for_archive_listings(2), 2);

        let failed = backup_status(m);
        assert_eq!(failed["backups"], first["backups"]);
        assert_eq!(failed["listed_at"], first["listed_at"]);
        assert_eq!(failed["list_error"], "Cannot list backups. Check the provider connection.");
        started.recv_timeout(LIST_WAIT).unwrap().send(Some((LISTED_AT + 1_000, NEW_ARCHIVE))).unwrap();
        assert_eq!(m.wait_for_archive_listings(3), 3);
        let updated = backup_status(m);
        assert_eq!(updated["backups"][0]["name"], NEW_ARCHIVE);
        assert!(updated.get("list_error").is_none());
    });
}

#[test]
fn backup_status_retries_after_an_archive_refresh_panics() {
    with_blocked_archive_lists(|m, started| {
        let first = backup_status(m);
        m.age_archive_list();
        assert_eq!(backup_status(m), first);
        // Closing the reply channel makes the fake provider panic.
        drop(started.recv_timeout(LIST_WAIT).unwrap());
        assert_eq!(m.wait_for_archive_listings(2), 2);
        let failed = backup_status(m);
        assert_eq!(failed["backups"], first["backups"]);
        assert!(failed["list_error"].is_string());
        started.recv_timeout(LIST_WAIT).unwrap().send(Some((LISTED_AT + 1_000, NEW_ARCHIVE))).unwrap();
        assert_eq!(m.wait_for_archive_listings(3), 3);
        assert_eq!(backup_status(m)["backups"][0]["name"], NEW_ARCHIVE);
    });
}

#[test]
fn backup_clear_obsoletes_an_in_flight_refresh() {
    with_blocked_archive_lists(|m, started| {
        let first = backup_status(m);
        m.age_archive_list();
        assert_eq!(backup_status(m), first);
        let obsolete = started.recv_timeout(LIST_WAIT).unwrap();
        m.call("cloudflare-disconnect", &json!({})).unwrap();

        let manager = m.clone();
        let waiting = std::thread::spawn(Http::inherit_stub(move || backup_status(&manager)));
        started.recv_timeout(LIST_WAIT).unwrap().send(Some((LISTED_AT + 1_000, NEW_ARCHIVE))).unwrap();
        assert_eq!(m.wait_for_archive_listings(2), 3);
        let current = waiting.join().unwrap();
        assert_eq!(current["backups"][0]["name"], NEW_ARCHIVE);
        m.age_archive_list();
        assert_eq!(backup_status(m), current);
        let refresh = started.recv_timeout(LIST_WAIT).unwrap();

        obsolete.send(Some((LISTED_AT + 2_000, OLD_ARCHIVE))).unwrap();
        assert_eq!(m.wait_for_archive_listings(3), 4);
        assert_eq!(backup_status(m), current);
        refresh.send(Some((LISTED_AT + 3_000, NEW_ARCHIVE))).unwrap();
        assert_eq!(m.wait_for_archive_listings(4), 4);
        assert_eq!(backup_status(m)["listed_at"], keelson_core::iso(LISTED_AT + 3_000));
    });
}

#[test]
fn backup_warming_fills_the_archive_list_before_status() {
    with_blocked_archive_lists(|m, _| {
        m.warm_in_background();
        assert_eq!(m.wait_for_archive_listings(1), 1);
        let warmed = backup_status(m);
        assert_eq!(warmed["backups"][0]["name"], OLD_ARCHIVE);
        assert_eq!(warmed["listed_at"], keelson_core::iso(LISTED_AT));
        assert_eq!(m.wait_for_archive_listings(1), 1);
    });
}

#[test]
fn backup_schedule_once_per_day_and_missed_day() {
    let _reset = ResetTime;
    let (tmp, m) = fixture();
    let day = 20000 * 86400000;
    keelson_core::set_time(Some(day));
    m.call("settings", &json!({"path":tmp.0.join("copies"),"enabled":true,"time":"02:00"})).unwrap();
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    keelson_core::set_time(Some(day + 7200000));
    assert!(m.run(true).unwrap()["name"].is_string());
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    keelson_core::set_time(Some(day + 86400000 * 2));
    assert!(m.run(true).unwrap()["name"].is_string(), "catch up before today's scheduled time");
    keelson_core::set_time(Some(day + 86400000 * 2 + 7200000));
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    keelson_core::set_time(Some(day + 86400000 * 3));
    assert_eq!(m.run(true).unwrap()["skipped"], true, "yesterday's early catch-up counts for that day");
}

const MINUTE: u64 = 60_000;
const DAY: u64 = 24 * 60 * MINUTE;
const SLOT: u64 = 20_000 * DAY + 120 * MINUTE;

#[test]
fn backup_schedule_backs_off_resumes_after_restart_and_resets_at_the_daily_slot() {
    let _reset = ResetTime;
    let (tmp, m) = fixture();
    keelson_core::set_time(Some(SLOT));
    let path = tmp.0.join("blocked"); fs::write(&path, "not a folder").unwrap();
    m.call("settings", &json!({"path":path,"enabled":true,"time":"02:00"})).unwrap();
    let mut at = SLOT;
    for (i, minutes) in [5, 15, 30, 60, 60].into_iter().enumerate() {
        keelson_core::set_time(Some(at));
        assert!(m.run(true).is_err());
        at += minutes * MINUTE;
        let saved = saved_status(&tmp);
        assert_eq!(saved["failures"], i + 1);
        assert_eq!(saved["next_run"], keelson_core::iso(at));
        assert_eq!(backup_status(&m)["status"]["next_run"], keelson_core::iso(at));
        keelson_core::set_time(Some(at - 1));
        assert_eq!(m.run(true).unwrap()["skipped"], true);
        if i == 0 {
            let m = restart(&tmp);
            assert_eq!(m.run(true).unwrap()["skipped"], true);
            assert!(m.run(false).is_err());
            assert_eq!(saved_status(&tmp)["failures"], 1);
            assert_eq!(saved_status(&tmp)["next_run"], keelson_core::iso(at));
        }
    }
    keelson_core::set_time(Some(SLOT + DAY - 2 * MINUTE));
    assert!(m.run(true).is_err());
    assert_eq!(saved_status(&tmp)["next_run"], keelson_core::iso(SLOT + DAY));
    keelson_core::set_time(Some(SLOT + DAY - 1));
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    keelson_core::set_time(Some(SLOT + DAY));
    assert!(m.run(true).is_err());
    assert_eq!(saved_status(&tmp)["failures"], 1);
    assert_eq!(saved_status(&tmp)["next_run"], keelson_core::iso(SLOT + DAY + 5 * MINUTE));
    assert_eq!(notifications(&tmp), ["Backup failed"]);

    m.call("settings", &json!({"keep":10})).unwrap();
    assert!(saved_status(&tmp)["retry_at"].is_null());
    assert!(m.run(true).is_err(), "saving settings clears the wait");
    assert_eq!(notifications(&tmp), ["Backup failed"]);
    keelson_core::set_time(Some(SLOT + DAY + MINUTE));
    fs::remove_file(&path).unwrap();
    assert!(m.run(false).unwrap()["name"].is_string());
    let saved = saved_status(&tmp);
    assert_eq!(saved["failures"], 0);
    assert!(saved["retry_at"].is_null());
    assert_eq!(saved["next_run"], keelson_core::iso(SLOT + 2 * DAY));
}

#[test]
fn backup_schedule_measures_failed_wait_from_end_and_interrupted_wait_from_start() {
    let _reset = ResetTime;
    let (tmp, m) = fixture();
    keelson_core::set_time(Some(SLOT));
    m.call("settings", &json!({"provider":"s3","endpoint":"http://example.test","bucket":"backups","access_key":"access",
        "secret_key":"secret","enabled":true})).unwrap();
    Http::with_stub(Arc::new(|method, _, _, _, _| {
        assert_eq!(method, "PUT");
        keelson_core::set_time(Some(SLOT + 2 * MINUTE));
        ureq::Response::new(503, "Test", "<Error><Code>SlowDown</Code><Message>Try again</Message></Error>")
    }), || {
        let err = m.run(true).unwrap_err();
        assert_eq!(err.to_string(), "backup failed; see backup status");
        let detail = "check upload: HTTP 503: SlowDown Try again";
        assert_eq!(crate::backup::detail(&err), Some(detail));
        let saved = saved_status(&tmp);
        assert_eq!(saved["runs"][0]["detail"], detail);
        assert_eq!(saved["next_run"], keelson_core::iso(SLOT + 7 * MINUTE));
    });
    keelson_core::set_time(Some(SLOT + 7 * MINUTE));
    let interrupted = Http::with_stub(Arc::new(|_, _, _, _, _| panic!("simulated crash during upload")),
        || std::panic::catch_unwind(|| m.run(true)));
    assert!(interrupted.is_err());
    let saved = saved_status(&tmp);
    assert_eq!(saved["last_error"], "Backup interrupted before completion.");
    assert_eq!(saved["next_run"], keelson_core::iso(SLOT + 22 * MINUTE));
    let m = restart(&tmp);
    keelson_core::set_time(Some(SLOT + 8 * MINUTE));
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    let saved = saved_status(&tmp);
    assert_eq!(saved["last_error"], "Backup was interrupted. Check the server and run again.");
    assert_eq!(saved["next_run"], keelson_core::iso(SLOT + 22 * MINUTE));
    assert_eq!(notifications(&tmp), ["Backup failed"]);
}

#[test]
fn backup_loads_status_with_only_the_original_fields() {
    let _reset = ResetTime;
    let (tmp, m) = fixture();
    keelson_core::set_time(Some(SLOT));
    m.call("settings", &json!({"path":tmp.0.join("copies")})).unwrap();
    let legacy = json!({"last_attempt": keelson_core::iso(SLOT), "last_success": null, "last_error": "Backup failed.",
        "size": 0, "duration_ms": 40, "next_run": null, "success_ms": null,
        "runs": [{"created_at": keelson_core::iso(SLOT), "size": null, "duration_ms": 40, "error": "Backup failed."}],
        "pending_notification": "Backup failed"});
    crate::remote_access::write_private(&tmp.0.join("backups/status.json"), &legacy.to_string()).unwrap();
    let m = restart(&tmp);
    assert_eq!(backup_status(&m)["status"]["last_error"], legacy["last_error"]);
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    assert_eq!(notifications(&tmp), ["Backup failed"]);
    assert_eq!(saved_status(&tmp)["outage"], true);
    assert_eq!(saved_status(&tmp)["failures"], 0);
    assert!(saved_status(&tmp)["retry_at"].is_null());
    keelson_core::set_time(Some(SLOT + MINUTE));
    m.run(false).unwrap();
    assert_eq!(notifications(&tmp), ["Backup failed", "Backups are working again"]);
}

#[test]
fn backup_retries_pending_notifications_during_the_wait() {
    let _reset = ResetTime;
    let (tmp, m) = fixture();
    keelson_core::set_time(Some(SLOT));
    let path = tmp.0.join("blocked"); fs::write(&path, "not a folder").unwrap();
    m.call("settings", &json!({"path":path,"enabled":true})).unwrap();
    let db = crate::backends::open(tmp.0.join("keelson.db").to_str().unwrap()).unwrap();
    keelson_core::push::ensure(&db).unwrap();
    db.execute_batch("CREATE TRIGGER block_notification BEFORE INSERT ON _notifications BEGIN SELECT RAISE(FAIL, 'blocked'); END;").unwrap();
    assert!(m.run(true).is_err());
    assert!(notifications(&tmp).is_empty());
    assert_eq!(saved_status(&tmp)["pending_notification"], "Backup failed");
    db.execute_batch("DROP TRIGGER block_notification").unwrap();
    keelson_core::set_time(Some(SLOT + MINUTE));
    let m = restart(&tmp);
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    assert_eq!(notifications(&tmp), ["Backup failed"]);
    assert!(saved_status(&tmp)["pending_notification"].is_null());
}

#[test]
fn backup_write_queue_only_exempts_single_backup_mcp_calls_and_backup_routes() {
    use keelson_core::http::Request;
    let call = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"backup_now"}}"#;
    let queued = |method: &str, path: &str, body: &str| crate::needs_write_queue(&Request {
        method: method.into(), path: path.into(), query: String::new(), body: body.as_bytes().into(),
        headers: vec![], peer_loopback: true, peer_ip: None,
    });
    for (method, path, body) in [("GET", "/api/v1/things", ""), ("HEAD", "/", ""), ("POST", "/api/v1/remote-access/quick", "{}"),
        ("POST", "/api/v1/backups/run", "{}"), ("PUT", "/api/v1/backups/settings", "{}"), ("POST", "/mcp", call)] {
        assert!(!queued(method, path, body), "{method} {path}");
    }
    for (method, path, body) in [("POST", "/api/v1/things", call), ("POST", "/api/v1/backups-other/run", "{}"),
        ("PUT", "/mcp", call), ("POST", "/mcp", &format!("[{call}]")), ("POST", "/mcp", "not json"),
        ("POST", "/mcp", &call.replace("backup_now", "create_record")), ("POST", "/mcp", &call.replace("tools/call", "tools/list"))] {
        assert!(queued(method, path, body), "{method} {path} {body}");
    }
}

#[test]
fn backup_rest_and_mcp_share_scopes_and_redaction() {
    use keelson_core::{auth, http::{Request, Server}, App, users::Throttle};
    let (tmp, manager) = fixture();
    let setup = manager.call("settings", &json!({"path":tmp.0.join("copies"),"secret_key":"never-return-this"})).unwrap();
    let key = setup["recovery_key"].as_str().unwrap();
    let db = crate::open_db(":memory:").unwrap();
    let contract = json!({"app":{"name":"test"},"entities":{}});
    keelson_core::ensure_tables(&db, &contract).unwrap();
    let app = App { db, contract, contract_path:String::new(), throttle:Throttle::default(), files:None };
    let mut server = Server::new(app, "", false, false);
    server.backups = Some(manager);
    for scope in [Scope::Use, Scope::Build, Scope::Owner] {
        let token = auth::create(&server.app.db, scope.as_str(), scope, &[]).unwrap();
        for (method, path, body) in [("GET","/api/v1/backups","{}"), ("PUT","/api/v1/backups/settings",r#"{"keep":5}"#), ("POST","/api/v1/backups/check","{}"), ("POST","/api/v1/backups/r2/verify","{}"), ("POST","/api/v1/backups/run","{}")] {
            let response = server.handle(&Request { method:method.into(), path:path.into(), query:String::new(), body:body.as_bytes().into(), headers:vec![("Authorization".into(),format!("Bearer {token}"))], peer_loopback:true, peer_ip:Some("127.0.0.1".into()) });
            let allowed = scope >= if method == "GET" {Scope::Build} else {Scope::Owner};
            assert_eq!(response.status == 403, !allowed, "{scope:?} {method} {path}: {}", response.status);
            let text = String::from_utf8(response.body).unwrap();
            assert!(!text.contains(key) && !text.contains("never-return-this"));
        }
        let actor = Actor { via: keelson_core::auth::Via::Screen, client: Some("test".into()), owner: None, name:"test".into(), scope, all_data:false, key:true, roles:vec![] };
        keelson_core::backups::set_host(server.backups.clone());
        let tools = keelson_core::mcp::handle(&mut server.app, &actor, &json!({"id":1,"method":"tools/list"})).unwrap();
        let names: Vec<_> = tools["result"]["tools"].as_array().unwrap().iter().filter_map(|v| v["name"].as_str()).collect();
        assert_eq!(names.contains(&"backup_status"), scope >= Scope::Build);
        assert_eq!(names.contains(&"backup_now"), scope == Scope::Owner);
        let reply = keelson_core::mcp::handle(&mut server.app, &actor, &json!({"id":2,"method":"tools/call","params":{"name":"backup_status","arguments":{}}})).unwrap();
        assert_eq!(reply.get("error").is_some(), scope == Scope::Use);
        assert!(!reply.to_string().contains(key) && !reply.to_string().contains("never-return-this"));
        keelson_core::backups::set_host(None);
    }
}

#[cfg(unix)]
#[test]
fn backup_private_files_and_run_lock_refuse_unsafe_changes() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (tmp, m) = fixture();
    m.call("settings", &json!({"path":tmp.0.join("copies")})).unwrap();
    let guard = crate::remote_access::file_lock(&tmp.0.join("backups/run.lock"), true).unwrap();
    assert!(m.run(false).is_err());
    assert!(m.call("settings", &json!({"rotate_key":true})).is_err());
    drop(guard);
    let path = tmp.0.join("backups/settings.json");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(m.call("status", &json!({})).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&path, tmp.0.join("saved")).unwrap();
    symlink(tmp.0.join("saved"), &path).unwrap();
    assert!(m.call("settings", &json!({"keep":2})).is_err());
}

#[test]
fn backup_interrupted_run_notifies_even_with_schedule_off() {
    let (tmp, m) = fixture();
    m.call("settings", &json!({"path":tmp.0.join("copies")})).unwrap();
    let path = tmp.0.join("backups/status.json");
    let mut status: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    status["last_attempt"] = json!("2026-12-01T01:00:00.000Z");
    status["last_error"] = json!("Backup interrupted before completion.");
    status.as_object_mut().unwrap().remove("outage");
    crate::remote_access::write_private(&path, &status.to_string()).unwrap();
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    assert_eq!(m.run(true).unwrap()["skipped"], true);
    let db = crate::backends::open(tmp.0.join("keelson.db").to_str().unwrap()).unwrap();
    let count: i64 = db.query_row("SELECT COUNT(*) FROM _notifications", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
}

#[test]
fn backup_cli_saved_settings_uses_the_saved_recovery_key() {
    let (tmp, m) = fixture();
    let setup = m.call("settings", &json!({"path":tmp.0.join("copies")})).unwrap();
    let args = vec!["--to".into(), "settings".into(), "--db".into(), tmp.0.join("keelson.db").to_str().unwrap().into(), "--contract".into(), tmp.0.join("contract.yaml").to_str().unwrap().into()];
    crate::backup_cli::run(&args, false).unwrap();
    let status = m.call("status", &json!({})).unwrap();
    assert!(status["status"]["last_success"].is_string());
    let name = status["backups"][0]["name"].as_str().unwrap();
    let key = crate::backup::parse_key(setup["recovery_key"].as_str().unwrap()).unwrap();
    crate::backup::restore(&tmp.0.join("copies").join(name), &key, &tmp.0.join("restored")).unwrap();
    assert!(tmp.0.join("restored/keelson.db").is_file());
    let mut invalid = args;
    invalid.extend(["--out".into(), tmp.0.join("unused").to_str().unwrap().into()]);
    assert!(crate::backup_cli::run(&invalid, false).is_err());
}

#[test]
fn backup_cloudflare_sign_in_settings_need_a_sign_in_and_keep_no_keys() {
    let (tmp, m) = fixture();
    let account = "0123456789abcdef0123456789abcdef";
    let signin = json!({"provider":"r2","auth":"signin","account":account,"bucket":"app-backups"});
    let e = m.call("settings", &signin).unwrap_err();
    assert_eq!(e.2, "sign in to Cloudflare first");
    let status = m.call("status", &json!({})).unwrap();
    assert_eq!(status["cloudflare_signin"]["connected"], false);
    assert_eq!(status["cloudflare_signin"]["callback_path"], "/connect/callback");
    // without KEELSON_CLOUDFLARE_CLIENT_ID this server offers no sign-in
    if std::env::var("KEELSON_CLOUDFLARE_CLIENT_ID").is_err() {
        assert_eq!(status["cloudflare_signin"]["available"], false);
        assert_eq!(m.call("cloudflare-start", &json!({"origin":"https://app.test"})).unwrap_err().2, "Cloudflare sign-in is not set up on this server");
    }
    assert_eq!(m.call("cloudflare-finish", &json!({"state":"made-up","code":"x"})).unwrap_err().2, "this sign-in has expired; start again");
    let grant = tmp.0.join("backups").join("cloudflare.json");
    crate::remote_access::write_private(&grant, &json!({"client_id":"c","access_token":"secret-access-token","refresh_token":"secret-refresh","expires_ms": u64::MAX / 2}).to_string()).unwrap();
    let saved = m.call("settings", &json!({"provider":"r2","auth":"signin","account":account,"bucket":"app-backups","token":"secret-pasted","access_key":"k","secret_key":"s"})).unwrap();
    assert_eq!(saved["settings"]["auth"], "signin");
    assert_eq!(saved["settings"]["endpoint"], format!("https://{account}.r2.cloudflarestorage.com"));
    let stored = fs::read_to_string(tmp.0.join("backups").join("settings.json")).unwrap();
    for gone in ["secret-pasted", "\"access_key\":\"k\"", "\"secret_key\":\"s\""] { assert!(!stored.contains(gone), "{gone}"); }
    let status = m.call("status", &json!({})).unwrap();
    assert_eq!(status["cloudflare_signin"]["connected"], true);
    let text = status.to_string();
    for secret in ["secret-access-token", "secret-refresh"] { assert!(!text.contains(secret)); }
    // a bad account is refused; a bucket name is checked when the provider is built
    assert_eq!(m.call("settings", &json!({"account":"nope"})).unwrap_err().2, "invalid account");
    // switching to a folder drops the sign-in mode
    let folder = m.call("settings", &json!({"provider":"folder","path": tmp.0.join("copies")})).unwrap();
    assert_eq!(folder["settings"]["auth"], "token");
    m.call("cloudflare-disconnect", &json!({})).unwrap();
    assert!(!grant.exists());
    m.call("cloudflare-disconnect", &json!({})).unwrap();
}

#[cfg(unix)]
#[test]
fn backup_wrangler_login_settings_check_wrangler_and_keep_no_keys() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, _) = fixture();
    let account = "0123456789abcdef0123456789abcdef";
    let program = tmp.0.join("wrangler");
    let managed = |program: &std::path::Path| Manager::with_wrangler(tmp.0.join("contract.yaml").to_str().unwrap(), tmp.0.join("keelson.db").to_str().unwrap(), program.to_str().unwrap().into());
    let m = managed(&program);
    let logged_in = |yes: bool| {
        let body = if yes { r#"echo '{"type":"oauth","token":"cf-wrangler-secret"}'"# } else { "exit 1" };
        fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    };
    let settings = json!({"provider":"r2","auth":"wrangler","account":account,"bucket":"app-backups","token":"secret-pasted","access_key":"k","secret_key":"s"});
    logged_in(false);
    assert_eq!(m.call("status", &json!({})).unwrap()["wrangler"]["available"], true);
    assert_eq!(m.call("settings", &settings).unwrap_err().2, "run wrangler login on this server first");
    logged_in(true);
    let saved = m.call("settings", &settings).unwrap();
    assert_eq!(saved["settings"]["auth"], "wrangler");
    let stored = fs::read_to_string(tmp.0.join("backups").join("settings.json")).unwrap();
    for gone in ["secret-pasted", "cf-wrangler-secret", "\"access_key\":\"k\"", "\"secret_key\":\"s\""] { assert!(!stored.contains(gone), "{gone}"); }
    assert!(!m.call("status", &json!({})).unwrap().to_string().contains("cf-wrangler-secret"));
    let m = managed(&tmp.0.join("missing"));
    assert_eq!(m.call("status", &json!({})).unwrap()["wrangler"]["available"], false);
    assert_eq!(m.call("buckets", &json!({"wrangler":true,"account":account})).unwrap_err().2, "Wrangler is not installed on this server");
}

#[cfg(unix)]
#[test]
fn backup_status_caches_wrangler_token_and_r2_list() {
    use std::{os::unix::fs::PermissionsExt, sync::{Mutex, atomic::AtomicUsize}};
    let (tmp, _) = fixture();
    let program = tmp.0.join("wrangler");
    fs::write(&program, r#"#!/bin/sh
echo x >> "$0.count"
cat "$0.token"
"#).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let token = tmp.0.join("wrangler.token");
    let log_in = || fs::write(&token, r#"{"type":"oauth","token":"cf-wrangler"}"#).unwrap();
    log_in();
    let count = || fs::read_to_string(tmp.0.join("wrangler.count")).unwrap().lines().count();
    let m = Manager::with_wrangler(tmp.0.join("contract.yaml").to_str().unwrap(), tmp.0.join("keelson.db").to_str().unwrap(), program.to_str().unwrap().into());
    let lists = Arc::new(AtomicUsize::new(0));
    let fail_list = Arc::new(AtomicBool::new(false));
    let (requests, fail) = (lists.clone(), fail_list.clone());
    let (uploading, upload_started) = mpsc::channel();
    let (release_upload, wait_upload) = mpsc::channel();
    let wait_upload = Mutex::new(wait_upload);
    Http::with_stub(Arc::new(move |method, url, headers, _, _| {
        assert_eq!(headers[0], ("Authorization", "Bearer cf-wrangler"));
        let (status, body) = match method {
            "GET" if url.ends_with("/objects?per_page=1000") => {
                requests.fetch_add(1, Relaxed);
                let status = if fail.swap(false, Relaxed) { 503 } else { 200 };
                (status, r#"{"success":true,"result":[{"key":"keelson-test-20260101-000000.kbak","size":4}]}"#)
            }
            "GET" if url.contains("/objects/.keelson-check-") => (200, "Keelson backup check"),
            "PUT" if url.contains("/objects/keelson-test-") => {
                uploading.send(()).unwrap();
                wait_upload.lock().unwrap().recv_timeout(LIST_WAIT).unwrap();
                (200, r#"{"success":true,"result":{}}"#)
            }
            "PUT" | "DELETE" if url.contains("/objects/") => (200, r#"{"success":true,"result":{}}"#),
            _ => panic!("unexpected request {method} {url}"),
        };
        Ok(format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n\r\n{body}", body.len()).parse().unwrap())
    }), || {
        let list_count = || lists.load(Relaxed);
        let status = || m.call("status", &json!({})).unwrap();
        let listed = || assert_eq!(status()["backups"][0]["name"], "keelson-test-20260101-000000.kbak");
        m.call("settings", &json!({"provider":"r2","auth":"wrangler","account":"0123456789abcdef0123456789abcdef","bucket":"app-backups"})).unwrap();
        let setup = count();
        listed();
        listed();
        assert_eq!((count() - setup, list_count()), (1, 1));

        m.call("check", &json!({})).unwrap();
        assert_eq!(count() - setup, 2);
        listed();
        assert_eq!((count() - setup, list_count()), (2, 2));
        m.call("settings", &json!({})).unwrap();
        let updated = count();
        listed();
        assert_eq!((count() - updated, list_count()), (1, 3));

        assert_eq!(m.run(true).unwrap()["skipped"], true);
        listed();
        assert_eq!((count() - updated, list_count()), (1, 3));
        let runner = m.clone();
        let run = std::thread::spawn(Http::inherit_stub(move || runner.run(false)));
        upload_started.recv_timeout(LIST_WAIT).unwrap();
        let running = status();
        assert_eq!(running["running"], true);
        assert_eq!(running["backups"][0]["name"], "keelson-test-20260101-000000.kbak");
        assert_eq!(list_count(), 3);
        release_upload.send(()).unwrap();
        run.join().unwrap().unwrap();
        listed();
        assert_eq!((count() - updated, list_count()), (2, 5));

        m.call("cloudflare-disconnect", &json!({})).unwrap();
        fail_list.store(true, Relaxed);
        assert_eq!(status()["list_error"], "Cannot list backups. Check the provider connection.");
        assert_eq!((count() - updated, list_count()), (2, 6));
        fs::remove_file(&token).unwrap();
        assert!(status()["list_error"].is_string());
        assert_eq!((count() - updated, list_count()), (3, 6));
        log_in();
        listed();
        assert_eq!((count() - updated, list_count()), (4, 7));

        m.age_archive_list();
        fail_list.store(true, Relaxed);
        listed();
        assert_eq!(m.wait_for_archive_listings(8), 8);
        assert_eq!((count() - updated, list_count()), (4, 8));
        assert!(status()["list_error"].is_string());
        assert_eq!(m.wait_for_archive_listings(9), 9);
        assert_eq!((count() - updated, list_count()), (5, 9));
        assert!(status().get("list_error").is_none());
    });
}
