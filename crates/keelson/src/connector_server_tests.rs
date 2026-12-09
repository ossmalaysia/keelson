//! Connectors on the server (step 3): private settings, status kept across
//! restarts, the loop and "sync now" never overlapping, alerts, REST and MCP
//! with their scopes, the CLI, and the step 1 leftovers (the roles overview,
//! the change report, MCP descriptions, the automation check). Against the
//! stand-in for Microsoft of connector_m365_tests. Made-up data only.
use crate::backup::Scratch;
use crate::connector_m365_tests::{mailbox, stub, Stub, CONTRACT, MAILBOX, SECRET};
use crate::connector_server::{Manager, ALERT_AFTER_MS};
use keelson_core::auth::{self, Actor, Scope};
use keelson_core::connectors::service::{self, Host};
use keelson_core::http::{Request, Server};
use serde_json::{json, Value};
use std::fs;

struct Fixture {
    tmp: Scratch,
    m: Manager,
    contract: Value,
}

impl Fixture {
    fn contract_path(&self) -> String {
        self.tmp.0.join("contract.yaml").to_string_lossy().into_owned()
    }
    fn db_path(&self) -> String {
        self.tmp.0.join("keelson.db").to_string_lossy().into_owned()
    }
    fn settings_file(&self) -> std::path::PathBuf {
        self.tmp.0.join("connectors").join("Mail.json")
    }
    fn file(&self) -> Value {
        serde_json::from_slice(&fs::read(self.settings_file()).unwrap()).unwrap()
    }
    /// Points the saved settings at the stand-in (a file edit: never settable by a request).
    fn point_at(&self, s: &Stub) {
        let mut v = self.file();
        v["login_url"] = json!(s.base);
        v["graph_url"] = json!(format!("{}/v1.0", s.base));
        crate::remote_access::write_private(&self.settings_file(), &v.to_string()).unwrap();
    }
    fn set(&self, body: Value) -> Value {
        self.m.call(&self.contract, "settings", Some("Mail"), &body).unwrap()
    }
    fn status(&self) -> Value {
        self.m.call(&self.contract, "status", None, &json!({})).unwrap()["connectors"][0].clone()
    }
    fn db(&self) -> keelson_core::db::Db {
        crate::backends::open(&self.db_path()).unwrap()
    }
    fn mails(&self) -> i64 {
        self.db().query_row("SELECT COUNT(*) FROM \"Mail\"", keelson_core::params![], |r| r.get(0)).unwrap()
    }
    fn notices(&self) -> Vec<String> {
        let db = self.db();
        let _ = keelson_core::push::ensure(&db);
        db.prepare("SELECT title FROM _notifications WHERE \"user\" = 'admin' ORDER BY created_at, title")
            .unwrap()
            .query_map(keelson_core::params![], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|x| x.unwrap())
            .collect()
    }
}

fn fixture() -> Fixture {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let contract_path = tmp.0.join("contract.yaml");
    fs::write(&contract_path, CONTRACT).unwrap();
    let db = tmp.0.join("keelson.db");
    let app = crate::open_app(contract_path.to_str().unwrap(), db.to_str().unwrap()).unwrap();
    for (name, role) in [("admin", "owner"), ("staff", "use")] {
        app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, ?2, '', '', 1, '2026-01-01')", keelson_core::params![name, role]).unwrap();
    }
    let contract = app.contract.clone();
    let m = Manager::new(contract_path.to_str().unwrap(), db.to_str().unwrap());
    Fixture { tmp, m, contract }
}

fn full_settings() -> Value {
    json!({"tenant_id": "tenant-1", "client_id": "client-1", "client_secret": SECRET, "mailbox": MAILBOX, "start_date": "2026-11-01", "enabled": true})
}

/// Resets the test clock when a test ends.
struct Clock;
impl Drop for Clock {
    fn drop(&mut self) {
        keelson_core::set_time(None);
    }
}

#[test]
fn settings_are_private_the_secret_is_never_returned_and_test_addresses_are_ignored() {
    let f = fixture();
    let out = f.set(json!({"tenant_id": "tenant-1", "client_id": "client-1", "client_secret": SECRET, "mailbox": MAILBOX, "login_url": "http://evil.example.test", "graph_url": "http://evil.example.test"}));
    assert!(!out.to_string().contains(SECRET), "{}", out);
    assert_eq!(out["settings"]["client_secret_set"], true);
    assert_eq!(out["settings"]["interval_minutes"], 2);
    assert_eq!(out["reason"], "no start date: nothing is read until one is set");
    let file = f.file();
    assert_eq!(file["client_secret"], SECRET);
    assert!(file.get("login_url").is_none() && file.get("graph_url").is_none(), "never taken from a request: {}", file);
    // sent again without the secret (or empty): the saved one stays
    f.set(json!({"mailbox": "other@example.test", "client_secret": ""}));
    f.set(json!({"interval_minutes": 5}));
    let file = f.file();
    assert_eq!((file["client_secret"].as_str(), file["mailbox"].as_str(), file["interval_minutes"].as_u64()), (Some(SECRET), Some("other@example.test"), Some(5)));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["Mail.json", "Mail.status.json"] {
            assert_eq!(fs::metadata(f.tmp.0.join("connectors").join(name)).unwrap().permissions().mode() & 0o777, 0o600, "{}", name);
        }
    }
    for (body, want) in [
        (json!({"interval_minutes": 0}), "interval_minutes"),
        (json!({"enabled": "yes"}), "enabled"),
        (json!({"start_date": "soon"}), "start_date"),
        (json!({"colour": "red"}), "`colour` is not a connector setting"),
    ] {
        let e = f.m.call(&f.contract, "settings", Some("Mail"), &body).unwrap_err();
        assert!(e.2.contains(want), "{}", e.2);
    }
    let status = f.m.call(&f.contract, "status", None, &json!({})).unwrap();
    assert!(!status.to_string().contains(SECRET));
}

#[test]
fn nothing_syncs_without_a_start_date_or_when_turned_off() {
    let s = stub();
    mailbox(&s);
    let f = fixture();
    let mut no_start = full_settings();
    no_start.as_object_mut().unwrap().remove("start_date");
    f.set(no_start);
    f.point_at(&s);
    f.m.tick();
    let e = f.m.call(&f.contract, "sync", Some("Mail"), &json!({})).unwrap_err();
    assert_eq!((e.0, e.1), (409, "not_ready"));
    assert!(e.2.contains("no start date"), "{}", e.2);
    f.set(json!({"start_date": "2026-11-01", "enabled": false}));
    f.m.tick();
    assert!(f.m.run("Mail").unwrap_err().2.contains("turned off"));
    assert!(s.seen().is_empty(), "nothing was asked of Microsoft");
    assert_eq!(f.mails(), 0);
    // on, with a start date: the loop's turn runs it
    f.set(json!({"enabled": true}));
    f.m.tick();
    assert_eq!(f.mails(), 3);
    let st = f.status();
    assert_eq!((st["last_counts"]["created"].as_u64(), st["totals"]["created"].as_u64()), (Some(3), Some(3)), "{}", st);
    assert!(st["last_error"].is_null() && st["next_run"].is_string() && st["syncs"] == true && st["reason"].is_null(), "{}", st);
    // not due again until the interval has passed
    let asked = s.seen().len();
    f.m.tick();
    assert_eq!(s.seen().len(), asked);
}

#[test]
fn the_loop_sync_now_and_ingest_never_overlap() {
    let s = stub();
    mailbox(&s);
    let f = fixture();
    f.set(full_settings());
    f.point_at(&s);
    let held = f.m.guard("Mail").unwrap();
    let e = f.m.call(&f.contract, "sync", Some("Mail"), &json!({})).unwrap_err();
    assert_eq!((e.0, e.1), (409, "sync_running"));
    assert_eq!(f.m.run("Mail").unwrap_err().1, "sync_running");
    f.m.tick();
    assert!(s.seen().is_empty(), "the loop leaves a running sync alone");
    assert_eq!(f.status()["running"], true);
    // another process (a second manager on the same files) is kept out by the lock file
    let other = Manager::new(&f.contract_path(), &f.db_path());
    assert_eq!(other.run("Mail").unwrap_err().1, "sync_running");
    // and so is `keelson connector ingest`
    fs::write(f.tmp.0.join("c.json"), json!([{"id": "x-1", "facts": {"subject": "x", "at": "2026-11-30T00:00:00Z", "direction": "IN", "has_attachments": false, "auto_reply": false, "list_mail": false}}]).to_string()).unwrap();
    let args: Vec<String> = ["ingest", "Mail", f.tmp.0.join("c.json").to_str().unwrap(), "--contract", &f.contract_path(), "--db", &f.db_path()].iter().map(|s| s.to_string()).collect();
    assert!(crate::connector_cli::run(&args).unwrap_err().contains("a sync of Mail is running"));
    drop(held);
    assert_eq!(f.status()["running"], false);
    assert!(crate::connector_cli::run(&args).is_ok());
    // sync now runs in the background; its result shows in the status
    let started = f.m.call(&f.contract, "sync", Some("Mail"), &json!({})).unwrap();
    assert_eq!(started["started"], true);
    for _ in 0..200 {
        if f.status()["last_run"].is_string() && f.status()["running"] == false {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(f.mails(), 4);
}

#[test]
fn alerts_once_on_failure_once_on_recovery_and_once_for_the_first_failed_item() {
    let _clock = Clock;
    let s = stub();
    mailbox(&s);
    let f = fixture();
    f.set(full_settings());
    f.point_at(&s);
    let t0 = 1_796_000_000_000u64;
    keelson_core::set_time(Some(t0));
    s.w().token_error = Some(json!({"error": "invalid_client", "error_codes": [7000215], "error_description": format!("AADSTS7000215: {}", SECRET)}));
    let e = f.m.run("Mail").unwrap_err();
    assert!(e.2.contains("client secret is wrong") && !e.2.contains(SECRET), "{}", e.2);
    assert!(f.notices().is_empty(), "not yet: failing for less than 15 minutes");
    keelson_core::set_time(Some(t0 + ALERT_AFTER_MS));
    f.m.run("Mail").unwrap_err();
    keelson_core::set_time(Some(t0 + ALERT_AFTER_MS + 60_000));
    f.m.run("Mail").unwrap_err();
    assert_eq!(f.notices(), vec!["Mail sync failing for 15 minutes"]);
    let st = f.status();
    assert!(st["last_error"].as_str().unwrap().contains("sign-in failed") && !st.to_string().contains(SECRET), "{}", st);
    // fixed: one notice that it works again
    s.w().token_error = None;
    keelson_core::set_time(Some(t0 + ALERT_AFTER_MS + 120_000));
    f.m.run("Mail").unwrap();
    assert_eq!(f.notices(), vec!["Mail sync failing for 15 minutes", "Mail sync is working again"]);
    assert!(f.status()["last_error"].is_null());
    // a mail that cannot be read: one notice the first time there are failed items
    let mut m4 = s.message("m-4", "inbox", "Files");
    m4["hasAttachments"] = json!(true);
    s.w().messages.get_mut("m-4").unwrap()["hasAttachments"] = json!(true);
    s.w().attachments.insert("m-4".into(), vec![crate::connector_m365_tests::attachment("a-1", "fileAttachment", "po.txt", 7, false, Some("made-up"))]);
    s.w().fail_attachments = true;
    s.page("inbox-d1", vec![m4], None, Some("inbox-d2"));
    s.page("inbox-d2", vec![], None, Some("inbox-d3"));
    s.page("sent-d2", vec![], None, Some("sent-d3"));
    keelson_core::set_time(Some(t0 + ALERT_AFTER_MS + 300_000));
    f.m.run("Mail").unwrap();
    keelson_core::set_time(Some(t0 + ALERT_AFTER_MS + 600_000));
    f.m.run("Mail").unwrap();
    let notices = f.notices();
    assert_eq!(notices.iter().filter(|n| n.contains("could not be synced")).count(), 1, "{:?}", notices);
    let st = f.status();
    assert_eq!(st["failed_count"], 1);
    assert_eq!(st["failed_items"][0]["id"], "m-4");
    assert!(st["last_error"].is_null(), "failed items alone are not a failing sync");
    // only admins are told
    let staff: i64 = f.db().query_row("SELECT COUNT(*) FROM _notifications WHERE \"user\" = 'staff'", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(staff, 0);
}

#[test]
fn the_status_survives_a_restart() {
    let s = stub();
    mailbox(&s);
    let f = fixture();
    f.set(full_settings());
    f.point_at(&s);
    f.m.run("Mail").unwrap();
    let before = f.status();
    let again = Manager::new(&f.contract_path(), &f.db_path());
    let after = again.call(&f.contract, "status", None, &json!({})).unwrap()["connectors"][0].clone();
    for k in ["last_run", "last_success", "last_counts", "totals", "next_run", "settings"] {
        assert_eq!(before[k], after[k], "{}", k);
    }
    assert_eq!(after["totals"]["created"], 3);
}

#[test]
fn check_connection_through_the_service() {
    let s = stub();
    let f = fixture();
    f.set(full_settings());
    f.point_at(&s);
    let ok = f.m.call(&f.contract, "check", Some("Mail"), &json!({})).unwrap();
    assert_eq!(ok["ok"], true, "{}", ok);
    s.w().mailbox_status = Some(404);
    let bad = f.m.call(&f.contract, "check", Some("Mail"), &json!({})).unwrap();
    assert_eq!(bad["ok"], false);
    assert!(bad["message"].as_str().unwrap().contains("was not found") && !bad.to_string().contains(SECRET));
}

#[test]
fn rest_and_mcp_check_scopes_and_never_show_the_secret() {
    let s = stub();
    let f = fixture();
    // off, so "sync now" is refused rather than started; checked against the stand-in, never Microsoft
    let mut off = full_settings();
    off["enabled"] = json!(false);
    f.set(off);
    f.point_at(&s);
    let mut app = crate::open_app(&f.contract_path(), &f.db_path()).unwrap();
    app.files = None;
    let mut server = Server::new(app, "", false, false);
    server.connectors = Some(std::sync::Arc::new(f.m.clone()));
    for scope in [Scope::Use, Scope::Build, Scope::Owner] {
        let token = auth::create(&server.app.db, &format!("k{}", scope.as_str()), scope, &[]).unwrap();
        for (method, path, body) in [
            ("GET", "/api/v1/connectors", "{}"),
            ("PUT", "/api/v1/connectors/Mail/settings", r#"{"interval_minutes": 3, "graph_url": "http://evil.example.test"}"#),
            ("POST", "/api/v1/connectors/Mail/check", "{}"),
            ("POST", "/api/v1/connectors/Mail/sync", "{}"),
        ] {
            let r = server.handle(&Request { method: method.into(), path: path.into(), query: String::new(), body: body.as_bytes().into(), headers: vec![("Authorization".into(), format!("Bearer {token}"))], peer_loopback: true, peer_ip: Some("127.0.0.1".into()) });
            let allowed = scope >= if method == "GET" { Scope::Build } else { Scope::Owner };
            assert_eq!(r.status == 403, !allowed, "{scope:?} {method} {path}: {}", r.status);
            let text = String::from_utf8(r.body).unwrap();
            assert!(!text.contains(SECRET), "{}", text);
        }
        let actor = Actor { via: keelson_core::auth::Via::Api, client: Some("test".into()), owner: None, name: "test".into(), scope, all_data: false, key: true, roles: vec![] };
        service::set_host(server.connectors.clone());
        let tools = keelson_core::mcp::handle(&mut server.app, &actor, &json!({"id": 1, "method": "tools/list"})).unwrap();
        let names: Vec<String> = tools["result"]["tools"].as_array().unwrap().iter().filter_map(|v| v["name"].as_str().map(String::from)).collect();
        assert_eq!(names.contains(&"connector_status".to_string()), scope >= Scope::Build);
        assert_eq!(names.contains(&"connector_sync_now".to_string()), scope == Scope::Owner);
        let reply = keelson_core::mcp::handle(&mut server.app, &actor, &json!({"id": 2, "method": "tools/call", "params": {"name": "connector_status", "arguments": {}}})).unwrap();
        assert_eq!(reply.get("error").is_some(), scope == Scope::Use);
        assert!(!reply.to_string().contains(SECRET));
        if scope == Scope::Owner {
            assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("\"client_secret_set\": true"));
            let reply = keelson_core::mcp::handle(&mut server.app, &actor, &json!({"id": 3, "method": "tools/call", "params": {"name": "connector_sync_now", "arguments": {"entity": "Customer"}}})).unwrap();
            assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("not_a_connector_entity"), "{}", reply);
        }
        service::set_host(None);
    }
    assert_eq!(f.file()["graph_url"], json!(format!("{}/v1.0", s.base)), "a request cannot change it");
    assert_eq!(f.file()["interval_minutes"], 3);
    assert!(s.seen().iter().all(|r| !r.url.contains("evil")));
    // OpenAPI lists the routes
    let api = keelson_core::openapi::build(&f.contract, "http://localhost", 1);
    for p in ["/api/v1/connectors", "/api/v1/connectors/{entity}/settings", "/api/v1/connectors/{entity}/check", "/api/v1/connectors/{entity}/sync"] {
        assert!(api["paths"].get(p).is_some(), "{}", p);
    }
}

#[test]
fn background_jobs_status_and_restart_require_admin_in_rest_and_mcp() {
    let f = fixture();
    let app = crate::open_app(&f.contract_path(), &f.db_path()).unwrap();
    let mut server = Server::new(app, "", false, false);
    server.connectors = Some(std::sync::Arc::new(f.m.clone()));
    let admin = crate::test_support::root();
    let actor_for = |scope| Actor { scope, key: true, all_data: false, ..admin.clone() };

    for scope in [Scope::Use, Scope::Build, Scope::Owner] {
        let is_admin = scope == Scope::Owner;
        let token = auth::create(&server.app.db, &format!("jobs-{}", scope.as_str()), scope, &[]).unwrap();
        let mut request = |method: &str, path: &str| server.handle(&Request {
            method: method.into(), path: path.into(), query: String::new(), body: vec![],
            headers: vec![("Authorization".into(), format!("Bearer {token}"))],
            peer_loopback: true, peer_ip: Some("127.0.0.1".into()),
        });
        let status = request("GET", "/api/v1/connectors");
        assert_eq!(status.status, if scope == Scope::Use { 403 } else { 200 });
        let body: Value = serde_json::from_slice(&status.body).unwrap();
        assert_eq!(body.get("jobs").is_some(), is_admin);
        let jobs = request("GET", "/api/v1/connectors/jobs");
        assert_eq!(jobs.status, if is_admin { 200 } else { 403 });
        if is_admin {
            let jobs: Value = serde_json::from_slice(&jobs.body).unwrap();
            assert_eq!(jobs["state"], "not_started");
            assert_eq!(jobs["rows"][0]["entity"], "Mail");
            assert_eq!(jobs["queue"]["waiting"], 0);
        }
        let restart = request("POST", "/api/v1/connectors/jobs/restart");
        assert_eq!(restart.status, if is_admin { 409 } else { 403 });

        service::set_host(server.connectors.clone());
        let mcp = |app: &mut _, tool| keelson_core::mcp::handle(app, &actor_for(scope),
            &json!({"id": 1, "method": "tools/call", "params": {"name": tool}})).unwrap();
        let status = mcp(&mut server.app, "connector_status");
        assert_eq!(status.get("error").is_some(), scope == Scope::Use);
        if let Some(text) = status["result"]["content"][0]["text"].as_str() {
            let status: Value = serde_json::from_str(text).unwrap();
            assert_eq!(status.get("jobs").is_some(), is_admin);
        }
        let restart = mcp(&mut server.app, "connector_restart_jobs");
        assert_eq!(restart.get("error").is_some(), !is_admin);
        if is_admin { assert!(restart.to_string().contains("jobs_not_started")); }
        service::set_host(None);
    }

    // A signed-in admin's Build grant can read worker health. Restart needs owner scope.
    let admin = Actor { scope: Scope::Build, via: keelson_core::auth::Via::Mcp, ..admin };
    service::set_host(server.connectors.clone());
    let status = keelson_core::mcp::handle(&mut server.app, &admin, &json!({
        "id": 1, "method": "tools/call", "params": {"name": "connector_status"}
    })).unwrap();
    assert!(status["result"]["content"][0]["text"].as_str().unwrap().contains("\"jobs\""));
    let restart = keelson_core::mcp::handle(&mut server.app, &admin, &json!({
        "id": 2, "method": "tools/call", "params": {"name": "connector_restart_jobs"}
    })).unwrap();
    let denied = keelson_core::route(&mut server.app, &admin, "POST", "/api/v1/connectors/jobs/restart", "").unwrap_err();
    assert_eq!(denied.0, 403);
    let admin_use = Actor { scope: Scope::Use, ..admin };
    let denied = keelson_core::route(&mut server.app, &admin_use, "GET", "/api/v1/connectors/jobs", "").unwrap_err();
    assert_eq!(denied.0, 403);
    service::set_host(None);
    assert!(restart.get("error").is_some());

    let api = keelson_core::openapi::build(&f.contract, "http://localhost", 1);
    for path in ["/api/v1/connectors/jobs", "/api/v1/connectors/jobs/restart"] {
        assert!(api["paths"].get(path).is_some());
    }
}

#[test]
fn without_the_native_host_the_status_says_so() {
    let f = fixture();
    service::set_host(None);
    let owner = Actor { via: keelson_core::auth::Via::Api, client: Some("o".into()), owner: None, name: "o".into(), scope: Scope::Owner, all_data: true, key: true, roles: vec![] };
    let st = service::call(&owner, &f.contract, "status", None, &json!({})).unwrap();
    assert_eq!((st["available"].as_bool(), st["connectors"][0]["entity"].as_str(), st["connectors"][0]["syncs"].as_bool()), (Some(false), Some("Mail"), Some(false)));
    assert_eq!(service::call(&owner, &f.contract, "sync", Some("Mail"), &json!({})).unwrap_err().0, 409);
    assert_eq!(service::call(&owner, &f.contract, "sync", Some("Nope"), &json!({})).unwrap_err().0, 404);
}

#[test]
fn the_cli_shows_the_status_and_syncs() {
    let s = stub();
    mailbox(&s);
    let f = fixture();
    f.set(full_settings());
    f.point_at(&s);
    let args = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).chain(["--contract".into(), f.contract_path(), "--db".into(), f.db_path()]).collect() };
    let out = crate::connector_cli::run(&args(&["sync", "Mail"])).unwrap();
    assert!(out.contains("\"created\": 3"), "{}", out);
    let out = crate::connector_cli::run(&args(&["status"])).unwrap();
    assert!(out.contains("\"entity\": \"Mail\"") && !out.contains(SECRET), "{}", out);
    assert!(crate::help::command("connector").unwrap().contains("keelson connector sync <Entity>"));
}

// ---- the step 1 leftovers

#[test]
fn the_roles_overview_the_change_report_and_mcp_say_what_a_connector_entity_allows() {
    let f = fixture();
    let with_role = CONTRACT.replace("entities:", "roles:\n  sales: { title: Sales }\nentities:");
    let c = keelson_core::changes::parse_and_check(&with_role).unwrap();
    let overview = keelson_core::access::summary(&c);
    let mail = &overview["roles"]["sales"]["entities"]["Mail"];
    assert!(mail["create"].as_str().unwrap().starts_with("no (records come from the connector `microsoft365.mail`)"), "{}", mail);
    assert!(mail["delete"].as_str().unwrap().starts_with("no"));
    assert!(mail["read_only_fields"].as_array().unwrap().contains(&json!("subject")));
    assert!(!mail["read_only_fields"].as_array().unwrap().contains(&json!("customer")));
    // the change report
    let db = f.db();
    let without = CONTRACT.replace("    source: { connector: microsoft365.mail, folders: [inbox, sent] }\n", "").replace(", from: subject", "");
    let plain: Value = serde_yaml::from_str(&without).unwrap();
    let report = keelson_core::changes::report(&db, &plain, &f.contract).to_string();
    assert!(report.contains("Fill Mail from the connector microsoft365.mail"), "{}", report);
    let folders = CONTRACT.replace("folders: [inbox, sent]", "folders: [inbox]");
    let report = keelson_core::changes::report(&db, &f.contract, &serde_yaml::from_str::<Value>(&folders).unwrap()).to_string();
    assert!(report.contains("Change the source of Mail records"), "{}", report);
    let fewer = CONTRACT.replace(", from: cc", "");
    let report = keelson_core::changes::report(&db, &f.contract, &serde_yaml::from_str::<Value>(&fewer).unwrap()).to_string();
    assert!(report.contains("Change which fields of Mail come from its connector"), "{}", report);
    // the generic MCP tools
    let mut app = crate::open_app(&f.contract_path(), &f.db_path()).unwrap();
    let tools = keelson_core::mcp::handle(&mut app, &crate::test_support::root(), &json!({"id": 1, "method": "tools/list"})).unwrap();
    for name in ["create_record", "delete_record"] {
        let t = tools["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == name).unwrap();
        assert!(t["description"].as_str().unwrap().contains("Not for Mail: those records come from a connector"), "{}", t);
    }
}

#[test]
fn an_automation_may_not_create_a_connector_record_or_set_a_from_field() {
    let autos = r#"
automations:
  retitle:
    when: { entity: Mail, created: true }
    do:
      - update: { set: { subject: "'changed'" } }
  make_mail:
    when: { entity: Customer, created: true }
    do:
      - create: { entity: Mail, data: { subject: "'x'" } }
  file_it:
    when: { entity: Mail, created: true }
    do:
      - update: { set: { customer: "customer" } }
"#;
    let errs = keelson_core::changes::parse_and_check(&format!("{}{}", CONTRACT, autos)).unwrap_err().join("\n");
    assert!(errs.contains("automations.retitle.do[0].update.set.subject: Mail.subject comes from the connector `microsoft365.mail`; an automation cannot set it"), "{}", errs);
    assert!(errs.contains("automations.make_mail.do[0].create.entity: Mail records come from the connector `microsoft365.mail`; an automation cannot create them"), "{}", errs);
    assert!(!errs.contains("file_it.do"), "ordinary fields stay settable: {}", errs);
}

#[test]
fn read_again_refreshes_items_without_counting_them_as_failed_or_alerting() {
    let _clock = Clock;
    let s = stub();
    mailbox(&s);
    s.page("inbox-d2", vec![], None, Some("inbox-d3"));
    s.page("sent-d2", vec![], None, Some("sent-d3"));
    s.page("inbox-d3", vec![], None, Some("inbox-d4"));
    s.page("sent-d3", vec![], None, Some("sent-d4"));
    let f = fixture();
    f.set(full_settings());
    f.point_at(&s);
    let t0 = 1_796_000_000_000u64;
    keelson_core::set_time(Some(t0));
    f.m.run("Mail").unwrap();
    assert_eq!(f.mails(), 3);
    assert_eq!(f.status()["rereading"], 0);
    // the source has more to say now (a connector fix would show it the same way)
    s.w().messages.get_mut("m-1").unwrap()["subject"] = json!("Quote request (revised)");
    // only the owner may mark; `since` must be a date
    let mut app = crate::open_app(&f.contract_path(), &f.db_path()).unwrap();
    app.files = None;
    let mut server = Server::new(app, "", false, false);
    server.connectors = Some(std::sync::Arc::new(f.m.clone()));
    let mut post = |scope: Scope, body: &str| {
        let token = auth::create(&server.app.db, &format!("r{}{}", scope.as_str(), body.len()), scope, &[]).unwrap();
        let r = server.handle(&Request { method: "POST".into(), path: "/api/v1/connectors/Mail/reread".into(), query: String::new(), body: body.as_bytes().into(), headers: vec![("Authorization".into(), format!("Bearer {token}"))], peer_loopback: true, peer_ip: Some("127.0.0.1".into()) });
        (r.status, serde_json::from_slice::<Value>(&r.body).unwrap_or(Value::Null))
    };
    assert_eq!(post(Scope::Use, "{}").0, 403);
    assert_eq!(post(Scope::Build, "{}").0, 403);
    assert_eq!(post(Scope::Owner, r#"{"since": "soon"}"#).0, 400);
    assert_eq!(f.status()["rereading"], 0, "nothing marked by a refused call");
    let far = keelson_core::iso(t0 + 86_400_000);
    let (code, body) = post(Scope::Owner, &json!({"since": &far[..10]}).to_string());
    assert_eq!((code, body["marked"].clone()), (200, json!(0)), "{}", body);
    let (code, body) = post(Scope::Owner, "");
    assert_eq!((code, body["marked"].clone(), body["rereading"].clone()), (200, json!(3), json!(3)), "{}", body);
    let st = f.status();
    assert_eq!((st["rereading"].clone(), st["failed_count"].clone()), (json!(3), json!(0)), "{}", st);
    // the next run reads them again: the record is updated, nothing is failed, nobody is alerted
    keelson_core::set_time(Some(t0 + 300_000));
    let out = f.m.run("Mail").unwrap();
    assert_eq!(out["report"]["failed"], json!([]), "{}", out);
    let db = f.db();
    let rid = keelson_core::connectors::item(&db, "Mail", "m-1").unwrap().unwrap().record_id.unwrap();
    assert_eq!(keelson_core::get_one(&db, "Mail", &rid).unwrap()["subject"], "Quote request (revised)");
    let st = f.status();
    assert_eq!((st["rereading"].clone(), st["failed_count"].clone(), st["totals"]["failed"].clone()), (json!(0), json!(0), json!(0)), "{}", st);
    assert!(st["failed_items"].as_array().unwrap().is_empty());
    assert!(f.notices().iter().all(|n| !n.contains("could not be synced")), "{:?}", f.notices());
    // one that cannot be read again becomes an ordinary failed item (the CLI marks this time)
    s.w().messages.get_mut("m-2").unwrap()["hasAttachments"] = json!(true);
    s.w().attachments.insert("m-2".into(), vec![crate::connector_m365_tests::attachment("a-1", "fileAttachment", "po.txt", 7, false, Some("made-up"))]);
    s.w().fail_attachments = true;
    let args: Vec<String> = ["reread", "Mail", "--contract", &f.contract_path(), "--db", &f.db_path()].iter().map(|x| x.to_string()).collect();
    let printed = crate::connector_cli::run(&args).unwrap();
    assert!(printed.contains("\"marked\": 3"), "{}", printed);
    keelson_core::set_time(Some(t0 + 600_000));
    f.m.run("Mail").unwrap();
    let st = f.status();
    assert_eq!((st["rereading"].clone(), st["failed_count"].clone()), (json!(0), json!(1)), "{}", st);
    assert_eq!(st["failed_items"][0]["id"], "m-2");
    assert_eq!(f.notices().iter().filter(|n| n.contains("could not be synced")).count(), 1);
    // MCP: owner only, and the same call
    for scope in [Scope::Build, Scope::Owner] {
        let actor = Actor { via: keelson_core::auth::Via::Api, client: Some("test".into()), owner: None, name: "test".into(), scope, all_data: false, key: true, roles: vec![] };
        service::set_host(server.connectors.clone());
        let tools = keelson_core::mcp::handle(&mut server.app, &actor, &json!({"id": 1, "method": "tools/list"})).unwrap();
        let has = tools["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "connector_reread");
        assert_eq!(has, scope == Scope::Owner);
        let reply = keelson_core::mcp::handle(&mut server.app, &actor, &json!({"id": 2, "method": "tools/call", "params": {"name": "connector_reread", "arguments": {"entity": "Mail", "since": "2020-01-01"}}})).unwrap();
        let text = reply.to_string();
        if scope == Scope::Owner {
            assert!(text.contains("marked"), "{}", text);
        } else {
            assert!(!text.contains("\\\"marked\\\""), "{}", text);
        }
        service::set_host(None);
    }
    let api = keelson_core::openapi::build(&f.contract, "http://localhost", 1);
    assert!(api["paths"].get("/api/v1/connectors/{entity}/reread").is_some());
}
