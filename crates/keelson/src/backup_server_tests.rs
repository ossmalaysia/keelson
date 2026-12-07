use crate::{backup::Scratch, backup_server::Manager};
use keelson_core::{backups::Host, auth::{Actor, Scope}};
use serde_json::json;
use std::fs;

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
    let (tmp, m) = fixture();
    let path = tmp.0.join("blocked"); fs::write(&path, "not a folder").unwrap();
    m.call("settings", &json!({"path": path})).unwrap();
    assert!(m.call("run", &json!({})).is_err());
    let status = m.call("status", &json!({})).unwrap();
    assert!(status["status"]["last_error"].is_string());
    fs::remove_file(&path).unwrap();
    m.call("run", &json!({})).unwrap();
    let status = m.call("status", &json!({})).unwrap();
    assert!(status["status"]["last_error"].is_null());
    assert_eq!(status["backups"].as_array().unwrap().len(), 1);
    let db = crate::backends::open(tmp.0.join("keelson.db").to_str().unwrap()).unwrap();
    let count: i64 = db.query_row("SELECT COUNT(*) FROM _notifications WHERE \"user\"='admin'", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(count, 2);
    let count: i64 = db.query_row("SELECT COUNT(*) FROM _notifications WHERE \"user\"='staff'", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
}
#[test]
fn backup_schedule_once_per_day_and_missed_day() {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { keelson_core::set_time(None); } }
    let _reset = Reset;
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
