//! Remote access managed by the server: who may change it (only an admin's own
//! UI session over a direct connection from this machine), the status for
//! admins (REST, MCP), the settings file, the Cloudflare setup against a fake
//! API (never the real one) and a fake cloudflared, and that no token is ever
//! returned or logged.
use crate::remote_access::{self as ra, Manager, Owned, Paths, Settings, SignIn, Transport, Zone};
use crate::tunnel::Remote;
use keelson_core::auth::{self, Scope};
use keelson_core::http::{Request, Response, Server};
use keelson_core::remote_access::{Host, Refusal};
use keelson_core::users::{self, Throttle};
use keelson_core::{changes, App};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "eyJhIjoiMDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWYiLCJ0IjoiZmFrZS10dW5uZWwiLCJzIjoiU0VDUkVUU0VDUkVUIn0";
const API_TOKEN: &str = "cf-api-token-NEVER-SHOWN-0123456789";
const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
const ZONE: &str = "fedcba9876543210fedcba9876543210";
const TUNNEL_ID: &str = "11111111-2222-3333-4444-555555555555";
const LOCAL: (&str, &str) = ("Host", "127.0.0.1:8080");

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("keelson-ra-{}-{}-{}", name, std::process::id(), ra::now_ms()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

// ------------------------------------------------------------ a host that records what it was asked

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    overridden: Option<String>,
}

impl Host for Fake {
    fn status(&self) -> Value {
        json!({"available": true, "mode": "off", "source": "none"})
    }
    fn overridden_by(&self) -> Option<String> {
        self.overridden.clone()
    }
    fn login_state(&self) -> Value {
        self.calls.lock().unwrap().push("login_state".into());
        json!({"state": "idle"})
    }
    fn change(&self, action: &str, _: &Value, by: &str) -> Result<Value, Refusal> {
        self.calls.lock().unwrap().push(format!("{} by {}", action, by));
        Ok(json!({"saved": true}))
    }
}

struct T {
    s: Server,
    host: Arc<Fake>,
    owner_cookie: String,
    builder_cookie: String,
    owner_key: String,
    builder_key: String,
}

fn send(s: &mut Server, method: &str, path: &str, body: &str, peer: &str, headers: &[(&str, &str)]) -> Response {
    let ip: std::net::IpAddr = peer.parse().unwrap();
    s.handle(&Request {
        method: method.into(),
        path: path.into(),
        query: String::new(),
        body: body.as_bytes().to_vec(),
        headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        peer_loopback: ip.is_loopback(),
        peer_ip: Some(ip.to_string()),
    })
}

fn body(r: &Response) -> Value {
    serde_json::from_slice(&r.body).unwrap_or(Value::Null)
}

fn cookie_of(s: &mut Server, name: &str, pw: &str) -> String {
    let r = send(s, "POST", "/api/v1/auth/login", &json!({"name": name, "password": pw}).to_string(), "127.0.0.1", &[LOCAL]);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Set-Cookie")).unwrap().1.split(';').next().unwrap().to_string()
}

fn setup(dev: bool, overridden: Option<&str>) -> T {
    let db = crate::open_db(":memory:").unwrap();
    let contract = changes::parse_and_check("app: { name: t }\nentities:\n  Note:\n    fields:\n      title: { type: text }\n").unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    users::create_first_admin(&db, "aisha", "aisha long password").unwrap();
    users::create(&db, "bob", "bob long password 1", Scope::Build).unwrap();
    let owner_key = auth::create(&db, "ops", Scope::Owner, &[]).unwrap();
    let builder_key = auth::create(&db, "ai", Scope::Build, &[]).unwrap();
    let app = App { db, contract, contract_path: String::new(), throttle: Throttle::default(), files: None };
    let mut s = Server::new(app, "", dev, false);
    s.trust_proxy = true;
    let host = Arc::new(Fake { overridden: overridden.map(String::from), ..Fake::default() });
    s.remote_access = Some(host.clone());
    let owner_cookie = cookie_of(&mut s, "aisha", "aisha long password");
    let builder_cookie = cookie_of(&mut s, "bob", "bob long password 1");
    T { s, host, owner_cookie, builder_cookie, owner_key, builder_key }
}

fn calls(t: &T) -> Vec<String> {
    t.host.calls.lock().unwrap().clone()
}

/// The one way in: an admin's session, a direct connection from this machine,
/// a local Host. Each refusal below differs from it in one thing only.
#[test]
fn only_an_admin_on_this_machine_can_change_remote_access() {
    let mut t = setup(false, None);
    let c = t.owner_cookie.clone();
    let ok = send(&mut t.s, "POST", "/api/v1/remote-access/quick", "{}", "127.0.0.1", &[LOCAL, ("Cookie", &c)]);
    assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(&ok.body));
    assert_eq!(calls(&t), ["quick by aisha"]);
    let st = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Cookie", &c)]);
    assert_eq!(body(&st)["can_change"], true);
    // the change is in the audit log, as an action only
    let n: i64 = t.s.app.db.query_row("SELECT COUNT(*) FROM _audit WHERE entity = '_remote_access' AND action LIKE 'remote access: turn on a quick%' AND actor = 'aisha'", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);

    let (ok_key, b_key, bc) = (format!("Bearer {}", t.owner_key), format!("Bearer {}", t.builder_key), t.builder_cookie.clone());
    let refusals: Vec<(&str, Vec<(&str, &str)>, &str, u16)> = vec![
        // relayed by the tunnel (trust-proxy is on): never "this machine", whatever the header says
        ("tunnel header claiming this machine", vec![LOCAL, ("Cookie", &c), ("Cf-Connecting-Ip", "127.0.0.1")], "127.0.0.1", 403),
        ("X-Forwarded-For", vec![LOCAL, ("Cookie", &c), ("X-Forwarded-For", "127.0.0.1")], "127.0.0.1", 403),
        ("Forwarded", vec![LOCAL, ("Cookie", &c), ("Forwarded", "for=127.0.0.1")], "127.0.0.1", 403),
        // a public name for this server (DNS rebinding, or the tunnel's own address)
        ("public Host", vec![("Host", "crm.example.com"), ("Cookie", &c)], "127.0.0.1", 403),
        // another machine on the network
        ("another machine", vec![LOCAL, ("Cookie", &c)], "192.0.2.5", 403),
        // an API key, even an owner one, even from this machine
        ("owner API key", vec![LOCAL, ("Authorization", &ok_key)], "127.0.0.1", 403),
        ("owner API key with the admin's cookie", vec![LOCAL, ("Authorization", &ok_key), ("Cookie", &c)], "127.0.0.1", 403),
        ("build API key", vec![LOCAL, ("Authorization", &b_key)], "127.0.0.1", 403),
        // a builder's session
        ("builder session", vec![LOCAL, ("Cookie", &bc)], "127.0.0.1", 403),
        // not signed in
        ("no sign-in", vec![LOCAL], "127.0.0.1", 401),
        // another web site driving the admin's browser
        ("cross-site", vec![LOCAL, ("Cookie", &c), ("Origin", "https://evil.example")], "127.0.0.1", 403),
    ];
    for (what, headers, peer, status) in &refusals {
        for action in ["login", "named", "quick", "off", "token"] {
            let r = send(&mut t.s, "POST", &format!("/api/v1/remote-access/{}", action), r#"{"token":"x","hostname":"a.example.com"}"#, peer, headers);
            assert_eq!(r.status, *status, "{} / {}: {}", what, action, String::from_utf8_lossy(&r.body));
        }
        let r = send(&mut t.s, "GET", "/api/v1/remote-access/login", "", peer, headers);
        assert!(r.status == *status || (*status == 403 && r.status == 403), "{} GET login: {}", what, r.status);
    }
    assert_eq!(calls(&t), ["quick by aisha"], "no refused request reached the host");
    // the status through the tunnel: readable by the admin, can_change false
    let r = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[("Host", "crm.example.com"), ("Cookie", &c), ("Cf-Connecting-Ip", "203.0.113.9")]);
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["can_change"], false);
    assert!(body(&r)["change_note"].as_str().unwrap().contains("computer running Keelson"));
    // an owner key reads it too, and may not change it
    let r = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Authorization", &ok_key)]);
    assert_eq!((r.status, body(&r)["can_change"].clone()), (200, json!(false)));
    // not an admin: not even the status
    let r = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Cookie", &bc)]);
    assert_eq!(r.status, 403);
    let r = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Authorization", &b_key)]);
    assert_eq!(r.status, 403);
}

#[test]
fn dev_mode_and_a_flag_refuse_changes() {
    // dev mode lets this machine in without signing in: no changes at all
    let mut t = setup(true, None);
    let r = send(&mut t.s, "POST", "/api/v1/remote-access/quick", "{}", "127.0.0.1", &[LOCAL]);
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));
    let c = t.owner_cookie.clone();
    let r = send(&mut t.s, "POST", "/api/v1/remote-access/quick", "{}", "127.0.0.1", &[LOCAL, ("Cookie", &c)]);
    assert_eq!(r.status, 403);
    assert!(calls(&t).is_empty());
    // --tunnel / KEELSON_TUNNEL set it: the settings are not used, and the admin is told why
    let mut t = setup(false, Some("KEELSON_TUNNEL"));
    let c = t.owner_cookie.clone();
    let r = send(&mut t.s, "POST", "/api/v1/remote-access/off", "{}", "127.0.0.1", &[LOCAL, ("Cookie", &c)]);
    assert_eq!(r.status, 409);
    assert!(body(&r)["error"]["message"].as_str().unwrap().contains("KEELSON_TUNNEL"));
    let st = body(&send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Cookie", &c)]));
    assert_eq!((st["can_change"].clone(), st["overridden_by"].clone()), (json!(false), json!("KEELSON_TUNNEL")));
    assert!(calls(&t).is_empty());
}

#[test]
fn mcp_reads_the_status_and_cannot_change_it() {
    let mut t = setup(false, None);
    let mcp = |t: &mut T, auth: &str, msg: Value| body(&send(&mut t.s, "POST", "/mcp", &msg.to_string(), "127.0.0.1", &[LOCAL, ("Authorization", auth)]));
    let (ok_key, b_key) = (format!("Bearer {}", t.owner_key), format!("Bearer {}", t.builder_key));
    let names = |v: &Value| v["result"]["tools"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let list = mcp(&mut t, &ok_key, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let remote: Vec<String> = names(&list).into_iter().filter(|n| n.contains("remote")).collect();
    assert_eq!(remote, ["remote_access_status"], "one tool, and it only reads");
    let tool = list["result"]["tools"].as_array().unwrap().iter().find(|x| x["name"] == "remote_access_status").unwrap().clone();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    let r = mcp(&mut t, &ok_key, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "remote_access_status", "arguments": {}}}));
    assert_eq!(r["result"]["isError"], false, "{}", r);
    let st: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!((st["mode"].clone(), st["can_change"].clone()), (json!("off"), json!(false)));
    // a builder's client does not see it
    assert!(!names(&mcp(&mut t, &b_key, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}))).iter().any(|n| n.contains("remote")));
    let r = mcp(&mut t, &b_key, json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "remote_access_status", "arguments": {}}}));
    assert!(r["error"].is_object(), "{}", r);
    // no change through the core router either (what MCP and batch use)
    let actor = auth::Actor { via: keelson_core::auth::Via::Api, client: Some("ops".into()), owner: None, name: "ops".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: true };
    for (m, p) in [("POST", "/api/v1/remote-access/quick"), ("POST", "/api/v1/remote-access/off"), ("GET", "/api/v1/remote-access/login")] {
        let e = keelson_core::route(&mut t.s.app, &actor, m, p, "{}").unwrap_err();
        assert_eq!((e.0, e.1), (403, "local_only"), "{} {}", m, p);
    }
    assert!(calls(&t).is_empty());
}

// ------------------------------------------------------------ the settings file

#[test]
fn settings_file_is_private_and_the_token_never_shows() {
    ra::capture_logs();
    let d = tmp("settings");
    let p = Paths { dir: d.clone() };
    let s = Settings { mode: "off".into(), ..Settings::default() }.with_token(TOKEN, Some("crm.example.com".into()), "aisha").unwrap();
    s.save(&p.settings()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(p.settings()).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let back = Settings::load(&p.settings()).unwrap();
    assert_eq!(back, s);
    assert!(!format!("{:?}", back).contains(TOKEN));
    assert!(!format!("{:?}", back.tunnel_mode()).contains(TOKEN));
    // a bad token is refused, a bad hostname too
    assert_eq!(Settings::default().with_token("short", None, "x").unwrap_err().1, "invalid_token");
    assert_eq!(Settings::default().with_token(TOKEN, Some("not a host".into()), "x").unwrap_err().1, "invalid_hostname");
    // the file says, the status does not repeat the token
    let st = ra::offline_status(&p);
    assert_eq!((st["mode"].clone(), st["public_url"].clone()), (json!("named"), json!("https://crm.example.com")));
    assert!(!st.to_string().contains(TOKEN));
    assert!(ra::redact(&format!("x {} y", TOKEN)).contains("<redacted>"));
}

// ------------------------------------------------------------ a fake Cloudflare API

type Handler = dyn Fn(&str, &str, Option<&Value>) -> (u16, Value) + Send + Sync;

struct FakeApi {
    calls: Mutex<Vec<(String, String)>>,
    handler: Box<Handler>,
}

impl FakeApi {
    fn new(h: impl Fn(&str, &str, Option<&Value>) -> (u16, Value) + Send + Sync + 'static) -> FakeApi {
        FakeApi { calls: Mutex::new(vec![]), handler: Box::new(h) }
    }
    fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Transport for FakeApi {
    fn send(&self, method: &str, url: &str, bearer: &str, body: Option<&Value>) -> Result<(u16, String), String> {
        let path = url.strip_prefix("https://api.cloudflare.com/client/v4").expect("only Cloudflare's API").to_string();
        assert_eq!(bearer, API_TOKEN);
        // a DNS record is only ever created: never changed or deleted
        assert!(!(path.contains("/dns_records") && matches!(method, "PUT" | "PATCH" | "DELETE")), "{} {}", method, path);
        self.calls.lock().unwrap().push((method.to_string(), path.clone()));
        let (status, result) = (self.handler)(method, &path, body);
        let env = if (200..300).contains(&status) { json!({"success": true, "result": result, "errors": []}) } else { json!({"success": false, "errors": [{"code": 1000, "message": "secret detail"}]}) };
        Ok((status, env.to_string()))
    }
}

fn zone_json() -> Value {
    json!({"id": ZONE, "name": "example.com", "status": "active", "account": {"id": ACCOUNT, "name": "Acme"}})
}

/// A Cloudflare account with example.com, no tunnels, and `records` for crm.example.com.
fn cloudflare(records: Value) -> FakeApi {
    let made = Mutex::new(false);
    FakeApi::new(move |m, p, b| match (m, p) {
        ("GET", p) if p == format!("/zones/{}", ZONE) => (200, zone_json()),
        ("GET", p) if p.starts_with("/zones?") => (200, json!([zone_json()])),
        ("GET", p) if p.starts_with(&format!("/zones/{}/dns_records?name=crm.example.com", ZONE)) => (200, records.clone()),
        ("GET", p) if p.starts_with(&format!("/accounts/{}/cfd_tunnel?name=", ACCOUNT)) => (200, json!([])),
        ("POST", p) if p == format!("/accounts/{}/cfd_tunnel", ACCOUNT) => {
            *made.lock().unwrap() = true;
            (200, json!({"id": TUNNEL_ID, "name": b.unwrap()["name"], "config_src": "cloudflare", "deleted_at": null}))
        }
        ("GET", p) if p == format!("/accounts/{}/cfd_tunnel/{}", ACCOUNT, TUNNEL_ID) => (200, json!({"id": TUNNEL_ID, "name": "keelson", "config_src": "cloudflare", "deleted_at": null})),
        ("GET", p) if p == format!("/accounts/{}/cfd_tunnel/{}/token", ACCOUNT, TUNNEL_ID) => (200, json!(TOKEN)),
        ("POST", p) if p == format!("/zones/{}/dns_records", ZONE) => {
            let b = b.unwrap();
            (200, json!({"id": "r1", "name": b["name"], "type": b["type"], "content": b["content"], "proxied": b["proxied"]}))
        }
        ("PUT", p) if p == format!("/accounts/{}/cfd_tunnel/{}/configurations", ACCOUNT, TUNNEL_ID) => (200, json!({"config": b.unwrap()["config"]})),
        _ => (404, json!(null)),
    })
}

fn signin() -> SignIn {
    ra::secret(API_TOKEN);
    SignIn { creds: ra::Creds { account_id: ACCOUNT.into(), zone_id: ZONE.into(), api_token: API_TOKEN.into() }, zones: vec![Zone { id: ZONE.into(), name: "example.com".into() }], at: ra::now_ms() }
}

fn ours() -> Value {
    json!({"id": "r1", "name": "crm.example.com", "type": "CNAME", "content": format!("{}.cfargotunnel.com", TUNNEL_ID), "proxied": true})
}

#[test]
fn named_setup_makes_the_tunnel_address_and_token() {
    ra::capture_logs();
    let api = cloudflare(json!([]));
    let mut saved: Vec<Owned> = vec![];
    let made = ra::provision(&api, &signin(), &[], "CRM.example.com", "keelson", 8123, &mut |o| {
        saved.push(o);
        Ok(())
    })
    .unwrap();
    assert_eq!((made.hostname.as_str(), made.tunnel_id.as_str(), made.token.as_str()), ("crm.example.com", TUNNEL_ID, TOKEN));
    assert_eq!(saved, [Owned { id: TUNNEL_ID.into(), account_id: ACCOUNT.into(), name: "keelson".into() }], "the tunnel is remembered as soon as it exists");
    let calls = api.calls();
    let posts: Vec<&str> = calls.iter().filter(|(m, _)| m != "GET").map(|(_, p)| p.as_str()).collect();
    assert_eq!(posts, [format!("/accounts/{}/cfd_tunnel", ACCOUNT), format!("/zones/{}/dns_records", ZONE), format!("/accounts/{}/cfd_tunnel/{}/configurations", ACCOUNT, TUNNEL_ID)]);
    // again with the same name, the record now ours: reused, nothing new made
    let api = cloudflare(json!([ours()]));
    let made2 = ra::provision(&api, &signin(), &saved, "crm.example.com", "keelson", 8123, &mut |_| panic!("nothing new is made")).unwrap();
    assert_eq!(made2.tunnel_id, TUNNEL_ID);
    assert!(!api.calls().iter().any(|(m, _)| m == "POST"), "{:?}", p_list(&api));
    // an address outside the signed-in domains
    let e = ra::provision(&cloudflare(json!([])), &signin(), &[], "crm.other.org", "keelson", 8123, &mut |_| Ok(())).unwrap_err();
    assert_eq!(e.1, "unknown_domain");
    for l in ra::logged() {
        assert!(!l.contains(TOKEN) && !l.contains(API_TOKEN) && !l.contains("secret detail"), "{}", l);
    }
}

fn p_list(api: &FakeApi) -> Vec<String> {
    api.calls().into_iter().map(|(m, p)| format!("{} {}", m, p)).collect()
}

#[test]
fn an_address_in_use_is_never_replaced() {
    let other = [
        json!([{"id": "a1", "name": "crm.example.com", "type": "A", "content": "203.0.113.10", "proxied": true}]),
        json!([{"id": "c1", "name": "crm.example.com", "type": "CNAME", "content": "someone-else.example.net", "proxied": true}]),
        // our tunnel's name but not proxied: not something this server made
        json!([{"id": "c2", "name": "crm.example.com", "type": "CNAME", "content": format!("{}.cfargotunnel.com", TUNNEL_ID), "proxied": false}]),
        // ours plus another
        json!([ours(), {"id": "t1", "name": "crm.example.com", "type": "TXT", "content": "v=spf1", "proxied": false}]),
    ];
    let owned = [Owned { id: TUNNEL_ID.into(), account_id: ACCOUNT.into(), name: "keelson".into() }];
    for (i, records) in other.iter().enumerate() {
        for mine in [&[][..], &owned[..]] {
            let api = cloudflare(records.clone());
            let e = ra::provision(&api, &signin(), mine, "crm.example.com", "keelson", 8123, &mut |_| Ok(())).unwrap_err();
            assert_eq!((e.0, e.1), (409, "address_in_use"), "case {}", i);
            assert!(e.2.contains("left unchanged"), "{}", e.2);
            assert!(!api.calls().iter().any(|(m, _)| m != "GET"), "nothing was created or changed: {:?}", p_list(&api));
        }
    }
    // a record ours, under a tunnel that is not ours: refused too
    let api = cloudflare(json!([ours()]));
    assert_eq!(ra::provision(&api, &signin(), &[], "crm.example.com", "keelson", 8123, &mut |_| Ok(())).unwrap_err().1, "address_in_use");
    // a tunnel name used by a tunnel this server did not make
    let api = FakeApi::new(|m, p, _| match (m, p) {
        ("GET", p) if p.starts_with(&format!("/accounts/{}/cfd_tunnel?name=", ACCOUNT)) => (200, json!([{"id": "99999999-2222-3333-4444-555555555555", "name": "keelson"}])),
        ("GET", p) if p.contains("/dns_records") => (200, json!([])),
        ("GET", _) => (200, zone_json()),
        _ => (404, json!(null)),
    });
    let e = ra::provision(&api, &signin(), &[], "crm.example.com", "keelson", 8123, &mut |_| Ok(())).unwrap_err();
    assert_eq!(e.1, "tunnel_name_in_use");
    assert!(e.2.contains("delete the unused tunnel in the Cloudflare dashboard"));
    assert!(!api.calls().iter().any(|(m, _)| m != "GET"));
    // Cloudflare's own error text never reaches the admin
    let api = FakeApi::new(|_, _, _| (403, json!(null)));
    let e = ra::provision(&api, &signin(), &[], "crm.example.com", "keelson", 8123, &mut |_| Ok(())).unwrap_err();
    assert_eq!(e.0, 502);
    assert!(!e.2.contains("secret detail") && e.2.contains("Sign in to Cloudflare again"), "{}", e.2);
}

// ------------------------------------------------------------ sign-in

fn cert(account: &str, zone: &str, token: &str) -> String {
    let b = keelson_core::assets::base64(json!({"zoneID": zone, "accountID": account, "apiToken": token}).to_string().as_bytes());
    format!("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n-----BEGIN ARGO TUNNEL TOKEN-----\n{}\n{}\n-----END ARGO TUNNEL TOKEN-----\n", &b[..20], &b[20..])
}

#[test]
fn approval_link_and_certificate_are_read() {
    let line = "2026-12-02T01:02:03Z INF Please open the following URL and log in with your Cloudflare account:\n";
    assert_eq!(ra::login_url(line), None);
    let u = "https://dash.cloudflare.com/argotunnel?aud=&callback=https%3A%2F%2Flogin.cloudflareaccess.org%2FAbC123";
    assert_eq!(ra::login_url(u).as_deref(), Some(u));
    assert_eq!(ra::login_url(&format!("  {}  ", u)).as_deref(), Some(u));
    assert_eq!(ra::login_url(&format!("<a href=\"{}\">", u)).as_deref(), Some(u));
    for bad in ["https://dash.cloudflare.com.evil.example/argotunnel?x=1", "https://dash.cloudflare.com/argotunnel?", "http://dash.cloudflare.com/argotunnel?a=1", "https://user@dash.cloudflare.com/argotunnel?a=1"] {
        assert_eq!(ra::login_url(bad), None, "{}", bad);
    }
    let c = ra::decode_cert(&cert(ACCOUNT, ZONE, API_TOKEN)).unwrap();
    assert_eq!((c.account_id.as_str(), c.zone_id.as_str(), c.api_token.as_str()), (ACCOUNT, ZONE, API_TOKEN));
    assert!(ra::decode_cert(&cert("not-an-id", ZONE, API_TOKEN)).is_err());
    assert!(ra::decode_cert("-----BEGIN ARGO TUNNEL TOKEN-----\n!!!\n-----END ARGO TUNNEL TOKEN-----").is_err());
    let twice = format!("{}{}", cert(ACCOUNT, ZONE, API_TOKEN), cert(ACCOUNT, ZONE, API_TOKEN));
    assert!(ra::decode_cert(&twice).is_err());
}

/// A fake `cloudflared`: `tunnel ... login` prints the approval link, writes
/// the certificate in its home and notes where that home was; `tunnel run`
/// says it connected and waits.
#[cfg(unix)]
fn fake_cloudflared(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let pem = cert(ACCOUNT, ZONE, API_TOKEN);
    let seen = dir.join("seen.txt");
    let pid = dir.join("cloudflared.pid");
    let script = format!(
        "#!/bin/sh\n\
         echo $$ > '{pid}'\n\
         echo \"args=$*\" >> '{seen}'\n\
         echo \"home=$HOME path=$PATH token=${{TUNNEL_TOKEN:-none}}\" >> '{seen}'\n\
         case \"$*\" in\n\
         *login*)\n\
           echo 'Please open the following URL and log in with your Cloudflare account:' >&2\n\
           echo 'https://dash.cloudflare.com/argotunnel?aud=&callback=https%3A%2F%2Flogin.example%2Fabc' >&2\n\
           /bin/mkdir -p \"$HOME/.cloudflared\"\n\
           /bin/cat > \"$HOME/.cloudflared/cert.pem\" <<'PEM'\n{pem}PEM\n\
           exit 0 ;;\n\
         *)\n\
           echo '2026-12-02T01:02:03Z INF Registered tunnel connection connIndex=0' >&2\n\
           exec /bin/sleep 30 ;;\n\
         esac\n",
        seen = seen.display(),
        pid = pid.display(),
        pem = pem
    );
    let exe = dir.join("cloudflared");
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    exe
}

#[cfg(unix)]
#[test]
fn sign_in_runs_cloudflared_in_a_folder_of_its_own() {
    ra::capture_logs();
    let d = tmp("login");
    let exe = fake_cloudflared(&d);
    let root = d.join("data").join("remote-access-login");
    let api = cloudflare(json!([]));
    let got = Mutex::new(None::<String>);
    let s = ra::run_login(&exe, &root, &api, &|u| *got.lock().unwrap() = Some(u.to_string()), &|| false).unwrap();
    assert_eq!(got.lock().unwrap().as_deref(), Some("https://dash.cloudflare.com/argotunnel?aud=&callback=https%3A%2F%2Flogin.example%2Fabc"));
    assert_eq!(s.zones, [Zone { id: ZONE.into(), name: "example.com".into() }]);
    let seen = std::fs::read_to_string(d.join("seen.txt")).unwrap();
    assert!(seen.contains("args=tunnel --config= --no-autoupdate login"), "{}", seen);
    // its home and PATH were the sign-in's own folder, not the user's
    let home = seen.lines().find_map(|l| l.strip_prefix("home=")).unwrap().split(' ').next().unwrap().to_string();
    assert!(Path::new(&home).starts_with(std::fs::canonicalize(&root).unwrap()), "{}", home);
    assert!(seen.contains(&format!("path={}", home)), "{}", seen);
    if let Some(real) = std::env::var_os("HOME") {
        assert_ne!(Path::new(&home), Path::new(&real));
    }
    // and that folder (with the certificate) is gone
    assert!(!Path::new(&home).exists());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    for l in ra::logged() {
        assert!(!l.contains(API_TOKEN), "{}", l);
    }
}

// ------------------------------------------------------------ the whole flow, through the server

#[cfg(unix)]
#[test]
fn the_server_follows_the_settings_without_a_restart() {
    ra::capture_logs();
    let d = tmp("flow");
    let exe = fake_cloudflared(&d);
    let data = d.join("data");
    std::fs::create_dir_all(&data).unwrap();
    // a sign-in left behind by a crash is removed at start
    std::fs::create_dir_all(data.join("remote-access-login").join("login-old").join(".cloudflared")).unwrap();
    drop(ra::file_lock(&data.join("remote-access-login/login-old/attempt.lock"), false).unwrap());
    ra::write_private(&data.join("remote-access-login/login-old/attempt.json"), &json!({"kind":"keelson-login","pid":1,"at":1}).to_string()).unwrap();
    let paths = Paths { dir: data.clone() };
    let remote = Remote { cloudflared: Some(exe.to_string_lossy().to_string()), ..Remote::default() };
    let api = Arc::new(cloudflare(json!([])));
    let mgr = Manager::new(paths.clone(), 8123, false, "127.0.0.1", &remote, api.clone());
    assert!(!data.join("remote-access-login").join("login-old").exists());
    mgr.start();
    let mut t = setup(false, None);
    t.s.remote_access = Some(mgr.clone());
    let c = t.owner_cookie.clone();
    let post = |t: &mut T, action: &str, b: Value| send(&mut t.s, "POST", &format!("/api/v1/remote-access/{}", action), &b.to_string(), "127.0.0.1", &[LOCAL, ("Cookie", &c)]);
    let wait = |mgr: &Arc<Manager>, f: &dyn Fn(&Value) -> bool| {
        for _ in 0..100 {
            if f(&mgr.status_value()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("status never matched: {}", mgr.status_value());
    };
    let mut every_body = String::new();

    // advanced: a pasted token
    let r = post(&mut t, "token", json!({"token": TOKEN, "hostname": "crm.example.com"}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    every_body.push_str(&String::from_utf8_lossy(&r.body));
    wait(&mgr, &|v| v["connected"] == true);
    assert!(mgr.trust_proxy(), "a running tunnel turns trust-proxy on");
    let st = body(&send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Cookie", &c)]));
    assert_eq!((st["mode"].clone(), st["source"].clone(), st["public_url"].clone(), st["healthy"].clone()), (json!("named"), json!("settings"), json!("https://crm.example.com"), json!(true)));
    assert!(st["last_restart"].is_string());
    every_body.push_str(&st.to_string());
    let seen = std::fs::read_to_string(d.join("seen.txt")).unwrap();
    assert!(seen.contains("args=tunnel --no-autoupdate run") && !seen.contains(&format!("args=tunnel --no-autoupdate run {}", TOKEN)), "the token goes in the environment, not the command line");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(paths.settings()).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(paths.state()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // off: cloudflared stops, the server keeps answering
    let r = post(&mut t, "off", json!({}));
    assert_eq!(r.status, 200);
    every_body.push_str(&String::from_utf8_lossy(&r.body));
    wait(&mgr, &|v| v["running"] == false && v["mode"] == "off");
    assert!(!mgr.trust_proxy());
    assert!(Settings::load(&paths.settings()).unwrap().token.is_none(), "turned off, the token is not kept");

    // your domain: sign in (fake cloudflared), then create and connect
    let r = post(&mut t, "login", json!({}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let l = body(&r);
    assert!(l["approval_url"].as_str().map(|u| u.starts_with("https://dash.cloudflare.com/argotunnel?")).unwrap_or(false) || l["state"] == "approved", "{}", l);
    let mut zones = Value::Null;
    for _ in 0..100 {
        let l = body(&send(&mut t.s, "GET", "/api/v1/remote-access/login", "", "127.0.0.1", &[LOCAL, ("Cookie", &c)]));
        every_body.push_str(&l.to_string());
        if l["state"] == "approved" {
            zones = l["zones"].clone();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(zones, json!([{"id": ZONE, "name": "example.com"}]));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(paths.signin()).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let r = post(&mut t, "named", json!({"hostname": "crm.example.com", "tunnel_name": "keelson"}));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    every_body.push_str(&String::from_utf8_lossy(&r.body));
    wait(&mgr, &|v| v["connected"] == true && v["tunnel_id"] == TUNNEL_ID);
    assert!(!paths.signin().exists(), "the sign-in's API token is not kept once used");
    let saved = Settings::load(&paths.settings()).unwrap();
    assert_eq!((saved.how.as_deref(), saved.owned.len()), (Some("setup"), 1));

    // quick replaces it, without restarting the server
    let r = post(&mut t, "quick", json!({}));
    assert_eq!(r.status, 200);
    wait(&mgr, &|v| v["mode"] == "quick" && v["running"] == true);

    // a change written by `keelson remote-access` (the file) is picked up too
    Settings::load(&paths.settings()).unwrap().off("cli").save(&paths.settings()).unwrap();
    wait(&mgr, &|v| v["mode"] == "off" && v["running"] == false);
    let state = std::fs::read_to_string(paths.state()).unwrap_or_default();
    every_body.push_str(&state);

    for secret in [TOKEN, API_TOKEN] {
        assert!(!every_body.contains(secret), "a response or the state file held a secret");
        for l in ra::logged() {
            assert!(!l.contains(secret), "logged: {}", l);
        }
    }
    let audit: Vec<String> = {
        let mut st = t.s.app.db.prepare("SELECT action FROM _audit WHERE entity = '_remote_access' ORDER BY rowid").unwrap();
        let rows = st.query_map(keelson_core::params![], |r| r.get::<_, String>(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    assert!(audit.iter().all(|a| !a.contains(TOKEN)));
    assert_eq!(audit.len(), 5, "{:?}", audit);
}

// ------------------------------------------------------------ a sign-in gate in front (informational)

const GATE_JWT: &str = "eyJhbGciOiJSUzI1NiJ9.GATE-MARKER-never-shown.c2ln";
const PUBLIC: (&str, &str) = ("Host", "crm.example.com");
const VIA_TUNNEL: (&str, &str) = ("X-Forwarded-For", "203.0.113.7");

fn gate_of(t: &mut T) -> Value {
    let c = t.owner_cookie.clone();
    let st = body(&send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Cookie", &c)]));
    st["gate"].clone()
}

/// `seen` only for a signed-in request that came through the tunnel carrying
/// the gate's header: not for a stranger who adds the header, not for a direct
/// connection, not for an empty header.
#[test]
fn remote_gate_seen_only_through_the_tunnel_and_signed_in() {
    let mut t = setup(false, None);
    let g = gate_of(&mut t);
    assert_eq!((g["seen"].clone(), g["kind"].clone(), g["last_seen_at"].clone()), (json!(false), Value::Null, Value::Null), "{}", g);
    assert!(g["watching_since"].is_string() && g["note"].as_str().unwrap().contains("Informational"), "{}", g);
    let c = t.owner_cookie.clone();
    // a stranger through the tunnel, with the header: not seen
    send(&mut t.s, "GET", "/api/v1/auth/state", "", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cf-Access-Jwt-Assertion", GATE_JWT)]);
    // signed in, but a direct connection: not seen
    send(&mut t.s, "GET", "/api/v1/whoami", "", "127.0.0.1", &[LOCAL, ("Cookie", &c), ("Cf-Access-Jwt-Assertion", GATE_JWT)]);
    // signed in through the tunnel, the header empty: not seen
    send(&mut t.s, "GET", "/api/v1/whoami", "", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cookie", &c), ("cf-access-jwt-assertion", "  ")]);
    assert_eq!(gate_of(&mut t)["seen"], false);
    // signed in through the tunnel with the header: seen, at that time
    keelson_core::set_time(Some(1_796_000_000_000));
    send(&mut t.s, "GET", "/api/v1/whoami", "", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cookie", &c), ("cf-access-jwt-assertion", GATE_JWT)]);
    keelson_core::set_time(None);
    let g = gate_of(&mut t);
    assert_eq!((g["seen"].clone(), g["kind"].clone(), g["last_seen_at"].clone()), (json!(true), json!("cloudflare-access"), json!(keelson_core::iso(1_796_000_000_000))), "{}", g);
    // the threads of one server share what was seen
    let db = crate::open_db(":memory:").unwrap();
    let app = App { db, contract: t.s.app.contract.clone(), contract_path: String::new(), throttle: Throttle::default(), files: None };
    let mut other = Server::new(app, "", false, false);
    other.gate = t.s.gate.clone();
    assert_eq!(other.gate.status()["seen"], true);
}

/// The header's value is never returned (REST, MCP), never written to the audit
/// log and never used for sign-in: alone it does not let anyone in.
#[test]
fn remote_gate_header_value_is_never_returned_or_trusted() {
    let mut t = setup(false, None);
    let c = t.owner_cookie.clone();
    send(&mut t.s, "GET", "/api/v1/whoami", "", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cookie", &c), ("Cf-Access-Jwt-Assertion", GATE_JWT)]);
    // the header is no sign-in: without Keelson's own, refused
    for (m, p) in [("GET", "/api/v1/whoami"), ("GET", "/api/v1/remote-access"), ("POST", "/mcp")] {
        let r = send(&mut t.s, m, p, "{}", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cf-Access-Jwt-Assertion", GATE_JWT), ("Cookie", "CF_Authorization=x")]);
        assert_eq!(r.status, 401, "{} {}", m, p);
    }
    let rest = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cookie", &c), ("Cf-Access-Jwt-Assertion", GATE_JWT)]);
    assert_eq!(body(&rest)["gate"]["seen"], true);
    let key = format!("Bearer {}", t.owner_key);
    let r = send(&mut t.s, "POST", "/mcp", &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "remote_access_status", "arguments": {}}}).to_string(), "127.0.0.1", &[LOCAL, ("Authorization", &key)]);
    let text = String::from_utf8_lossy(&r.body).to_string();
    assert!(text.contains("cloudflare-access"), "{}", text);
    let mut audit = String::new();
    let mut st = t.s.app.db.prepare("SELECT COALESCE(entity,'') || COALESCE(record_id,'') || COALESCE(action,'') || COALESCE(actor,'') || COALESCE(ip,'') FROM _audit").unwrap();
    for row in st.query_map(keelson_core::params![], |r| r.get::<_, String>(0)).unwrap() {
        audit.push_str(&row.unwrap());
    }
    for out in [String::from_utf8_lossy(&rest.body).to_string(), text, audit] {
        assert!(!out.contains("GATE-MARKER") && !out.contains(GATE_JWT), "{}", out);
    }
}

/// AI clients past the gate: a request to /mcp, /oauth/token or /oauth/register
/// through the tunnel without the gate's header. Not a direct one, not one
/// with the header, not another path.
#[test]
fn remote_gate_notes_ai_clients_past_the_gate() {
    let mut t = setup(false, None);
    let c = t.owner_cookie.clone();
    send(&mut t.s, "POST", "/mcp", "{}", "127.0.0.1", &[LOCAL]);
    send(&mut t.s, "POST", "/mcp", "{}", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cookie", &c), ("Cf-Access-Jwt-Assertion", GATE_JWT)]);
    send(&mut t.s, "GET", "/api/v1/whoami", "", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cookie", &c)]);
    send(&mut t.s, "GET", "/oauth/authorize", "", "127.0.0.1", &[PUBLIC, VIA_TUNNEL]);
    assert_eq!(gate_of(&mut t)["ai_paths_open_last_at"], Value::Null);
    for (i, p) in ["/mcp", "/oauth/token", "/oauth/register"].iter().enumerate() {
        let at = 1_796_000_000_000 + i as u64 * 1000;
        keelson_core::set_time(Some(at));
        send(&mut t.s, "POST", p, "{}", "127.0.0.1", &[PUBLIC, ("Cf-Connecting-Ip", "203.0.113.9")]);
        keelson_core::set_time(None);
        assert_eq!(gate_of(&mut t)["ai_paths_open_last_at"], json!(keelson_core::iso(at)), "{}", p);
    }
}

/// `gate` is part of the remote-access status, so only those who see that status
/// see it: an admin (session, admin key, admin's AI client), not a builder.
#[test]
fn remote_gate_only_for_who_sees_remote_access_status() {
    let mut t = setup(false, None);
    let (bc, bk, ok) = (t.builder_cookie.clone(), format!("Bearer {}", t.builder_key), format!("Bearer {}", t.owner_key));
    let r = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[PUBLIC, VIA_TUNNEL, ("Cookie", &bc)]);
    assert_eq!(r.status, 403);
    assert!(body(&r)["gate"].is_null());
    let r = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Authorization", &bk)]);
    assert_eq!(r.status, 403);
    assert!(!String::from_utf8_lossy(&r.body).contains("gate"));
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "remote_access_status", "arguments": {}}}).to_string();
    let r = body(&send(&mut t.s, "POST", "/mcp", &call, "127.0.0.1", &[LOCAL, ("Authorization", &bk)]));
    assert!(r["error"].is_object() && !r.to_string().contains("watching_since"), "{}", r);
    // an admin key: REST and MCP both carry it
    let r = send(&mut t.s, "GET", "/api/v1/remote-access", "", "127.0.0.1", &[LOCAL, ("Authorization", &ok)]);
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["gate"]["seen"], false);
    let r = body(&send(&mut t.s, "POST", "/mcp", &call, "127.0.0.1", &[LOCAL, ("Authorization", &ok)]));
    let st: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(st["gate"].is_object() && st["gate"]["watching_since"].is_string(), "{}", st);
    // stdio MCP and other answers outside the web server: no notes, still a `gate` part
    keelson_core::remote_access::set_gate(None);
    let actor = auth::Actor { via: keelson_core::auth::Via::Api, client: None, owner: None, name: "local".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false };
    let st = keelson_core::remote_access::status(&actor, false).unwrap();
    assert_eq!((st["gate"]["seen"].clone(), st["gate"]["watching_since"].clone()), (json!(false), Value::Null));
}

#[test]
fn ui_has_the_remote_access_page() {
    let ui = include_str!("../../../ui/index.html");
    for text in ["remotePage", "/remote-access/login", "Create and connect", "Use a temporary link", "Turn off"] {
        assert!(ui.contains(text), "missing {}", text);
    }
    assert!(ui.to_lowercase().contains("changes can only be made on the computer running keelson"));
    let page = ui.split("async function remotePage()").nth(1).unwrap().split("async function settingsPage()").next().unwrap();
    assert!(!page.contains("console.log("));
    assert!(page.contains("token.value=''"));
    // the sign-in gate card: plain words, no header names, the guide linked
    for text in ["Sign-in gate", "No sign-in gate seen", "AI clients", "a-sign-in-gate-in-front-cloudflare-access"] {
        assert!(page.contains(text), "missing {}", text);
    }
    assert!(!page.to_lowercase().contains("cf-access") && !page.contains("CF_Authorization"));
}

#[test]
fn help_and_skill_name_remote_access() {
    assert!(crate::help::command("remote-access").unwrap().contains("named --hostname"));
    assert!(crate::help::command("remote-access").unwrap().contains("remote-access/remote-access.json"));
    let skill = include_str!("../../../skills/keelson/SKILL.md");
    assert!(skill.contains("remote_access_status"));
    assert!(skill.contains("keelson remote-access"));
}

#[cfg(unix)]
#[test]
fn remote_private_write_rejects_unsafe_dirs_and_predictable_symlinks() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let d = tmp("private-security");
    let target = d.join("victim");
    std::fs::write(&target, "untouched").unwrap();
    let path = d.join("secret.json");
    symlink(&target, path.with_extension(format!("tmp{}", std::process::id()))).unwrap();
    ra::write_private(&path, API_TOKEN).unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(ra::write_private(&path, "bad").unwrap_err().contains("group/world-writable"));
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
    let link = d.join("link");
    symlink(&d, &link).unwrap();
    assert!(ra::write_private(&link.join("secret"), "bad").is_err());
}

#[cfg(unix)]
#[test]
fn remote_sweep_preserves_unmarked_symlinked_and_live_attempts() {
    use std::os::unix::fs::symlink;
    let d = tmp("sweep-security");
    let root = d.join("root");
    std::fs::create_dir(&root).unwrap();
    let mark = |name: &str| {
        let p = root.join(name);
        std::fs::create_dir(&p).unwrap();
        ra::write_private(&p.join("attempt.json"), &json!({"kind":"keelson-login","pid":1,"at":1}).to_string()).unwrap();
        drop(ra::file_lock(&p.join("attempt.lock"), false).unwrap());
        p
    };
    let dead = mark("login-dead");
    let live = mark("login-live");
    let guard = ra::file_lock(&live.join("attempt.lock"), false).unwrap();
    let foreign = root.join("login-unmarked");
    std::fs::create_dir(&foreign).unwrap();
    symlink(&foreign, root.join("login-link")).unwrap();
    let alias = d.join("alias");
    symlink(&root, &alias).unwrap();
    ra::sweep_login_dirs(&alias);
    assert!(dead.exists());
    ra::sweep_login_dirs(&root);
    assert!(!dead.exists());
    assert!(live.exists() && foreign.exists());
    assert!(std::fs::symlink_metadata(root.join("login-link")).unwrap().file_type().is_symlink());
    drop(guard);
    ra::sweep_login_dirs(&root);
    assert!(!live.exists());
}

#[test]
fn remote_state_publications_are_serial_and_report_failures() {
    let paths = Paths { dir: tmp("publication") };
    let mgr = Manager::new(paths.clone(), 8123, false, "127.0.0.1", &Remote::default(), Arc::new(cloudflare(json!([]))));
    let threads: Vec<_> = (0..8).map(|_| {
        let mgr = mgr.clone();
        std::thread::spawn(move || for _ in 0..30 { mgr.write_state(); })
    }).collect();
    for t in threads { t.join().unwrap(); }
    let v: Value = serde_json::from_str(&std::fs::read_to_string(paths.state()).unwrap()).unwrap();
    assert_eq!(v["revision"], 240);
    ra::capture_logs();
    std::fs::remove_file(paths.state()).unwrap();
    std::fs::create_dir(paths.state()).unwrap();
    mgr.write_state();
    assert!(ra::logged().iter().any(|s| s.contains("state publication failed")));
}

#[cfg(unix)]
#[test]
fn remote_off_during_slow_load_zones_never_restores_credentials() {
    let paths = Paths { dir: tmp("cancel-zones") };
    let exe = fake_cloudflared(&paths.dir);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let api = FakeApi::new(move |_, p, _| {
        if p.starts_with("/zones?") {
            entered_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
            (200, json!([zone_json()]))
        } else { (200, zone_json()) }
    });
    let remote = Remote { cloudflared: Some(exe.to_string_lossy().into()), ..Remote::default() };
    let mgr = Manager::new(paths.clone(), 8123, false, "127.0.0.1", &remote, Arc::new(api));
    mgr.change("login", &json!({}), "test").unwrap();
    entered_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    mgr.change("off", &json!({}), "test").unwrap();
    release_tx.send(()).unwrap();
    mgr.wait_for_login_workers();
    assert!(!paths.signin().exists());
    assert_eq!(mgr.login_state()["state"], "idle");
}

#[test]
fn remote_cli_off_child() {
    if let Some(dir) = std::env::var_os("KEELSON_TEST_OFF_DIR") {
        assert_eq!(crate::remote_access_cli::main(&["off".into(), "--db".into(), PathBuf::from(dir).join("keelson.db").to_string_lossy().into()]), 0);
    }
}

#[test]
fn remote_cli_off_invalidates_inflight_server_provision() {
    let paths = Paths { dir: tmp("process-revision") };
    signin().save(&paths.signin()).unwrap();
    let p = paths.clone();
    let underlying = cloudflare(json!([]));
    let api = FakeApi::new(move |m, url, b| {
        if url.ends_with("/token") {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "remote_setup_tests::remote_cli_off_child", "--nocapture"])
                .env("KEELSON_TEST_OFF_DIR", &p.dir).status().unwrap();
            assert!(status.success());
        }
        (underlying.handler)(m, url, b)
    });
    let mgr = Manager::new(paths.clone(), 8123, false, "127.0.0.1", &Remote::default(), Arc::new(api));
    let err = mgr.change("named", &json!({"hostname":"crm.example.com"}), "test").unwrap_err();
    assert!(err.2.contains("changed meanwhile, try again"));
    assert_eq!(Settings::load(&paths.settings()).unwrap().mode, "off");
    assert!(!paths.signin().exists());
    assert_eq!(Settings::load(&paths.settings()).unwrap().owned.len(), 1);
}

#[cfg(unix)]
#[test]
fn remote_login_resolves_relative_home_and_executable() {
    // Relative to cwd without changing the process-wide cwd of parallel tests.
    let d = std::env::current_dir().unwrap().join(format!(".remote-path-test-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let exe = fake_cloudflared(&d);
    let relative = d.strip_prefix(std::env::current_dir().unwrap()).unwrap();
    let found = crate::tunnel::find_cloudflared(Some(relative.join("cloudflared").to_str().unwrap())).unwrap();
    assert!(found.is_absolute());
    ra::run_login(&exe.strip_prefix(std::env::current_dir().unwrap()).unwrap(), &relative.join("data/remote-access-login"), &cloudflare(json!([])), &|_| {}, &|| false).unwrap();
    let seen = std::fs::read_to_string(d.join("seen.txt")).unwrap();
    let home = seen.lines().find_map(|l| l.strip_prefix("home=")).unwrap().split(' ').next().unwrap();
    assert!(Path::new(home).is_absolute());
    std::fs::remove_dir_all(d).unwrap();
}

#[cfg(unix)]
#[test]
fn remote_corrupt_settings_off_rest_cli_and_reconcile_stop_tunnel() {
    let paths = Paths { dir: tmp("corrupt-off") };
    let exe = fake_cloudflared(&paths.dir);
    let remote = Remote { cloudflared: Some(exe.to_string_lossy().into()), ..Remote::default() };
    let mgr = Manager::new(paths.clone(), 8123, false, "127.0.0.1", &remote, Arc::new(cloudflare(json!([]))));
    let mut t = setup(false, None);
    t.s.remote_access = Some(mgr.clone());
    let cookie = t.owner_cookie.clone();
    for how in ["rest", "cli", "reconcile"] {
        mgr.change("quick", &json!({}), "test").unwrap();
        for _ in 0..100 {
            if mgr.status_value()["connected"] == true { break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(mgr.status_value()["connected"], true);
        let pid: i32 = std::fs::read_to_string(paths.dir.join("cloudflared.pid")).unwrap().trim().parse().unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        ra::write_private(&paths.settings(), "{broken").unwrap();
        match how {
            "rest" => {
                let r = send(&mut t.s, "POST", "/api/v1/remote-access/off", "{}", "127.0.0.1", &[LOCAL, ("Cookie", &cookie)]);
                assert_eq!(r.status, 200);
            }
            "cli" => {
                // Avoid waiting for a server state report: this test drives reconcile itself.
                std::fs::remove_file(paths.state()).unwrap();
                assert_eq!(crate::remote_access_cli::main(&["off".into(), "--db".into(), paths.dir.join("keelson.db").to_string_lossy().into()]), 0);
                mgr.reconcile(false);
            }
            _ => mgr.reconcile(false),
        }
        assert_eq!(mgr.status_value()["running"], false, "{how}");
        assert!(!mgr.trust_proxy());
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "cloudflared survived {how}");
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        if how != "reconcile" { assert_eq!(Settings::load(&paths.settings()).unwrap().mode, "off"); }
    }
    ra::write_private(&paths.settings(), &json!({"mode":"invalid","owned_tunnels":[{"id":TUNNEL_ID,"account_id":ACCOUNT,"name":"keelson"}]}).to_string()).unwrap();
    mgr.change("off", &json!({}), "test").unwrap();
    assert_eq!(Settings::load(&paths.settings()).unwrap().owned.len(), 1);
}

#[cfg(unix)]
#[test]
fn remote_private_subfolder_and_legacy_migration() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let paths = Paths { dir: tmp("private-subfolder") };
    Settings::default().quick("legacy").save(&paths.dir.join("remote-access.json")).unwrap();
    std::fs::set_permissions(&paths.dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    paths.prepare().unwrap();
    assert_eq!(paths.settings(), paths.dir.join("remote-access/remote-access.json"));
    assert_eq!(std::fs::metadata(paths.root()).unwrap().permissions().mode() & 0o777, 0o700);
    assert!(!paths.dir.join("remote-access.json").exists());
    assert_eq!(Settings::load(&paths.settings()).unwrap().mode, "quick");
    paths.prepare().unwrap();
    let tx = ra::Mutation::begin(&paths).unwrap();
    tx.commit(|| Settings::default().off("test").save(&paths.settings())).unwrap();
    for name in ["remote-access.lock", "remote-access-revision"] { assert!(paths.root().join(name).exists()); }
    std::fs::set_permissions(&paths.dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(paths.prepare().is_err());
    std::fs::set_permissions(&paths.dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    std::fs::set_permissions(paths.root(), std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(paths.prepare().is_err());
    let linked = Paths { dir: tmp("linked-subfolder") };
    symlink(paths.root(), linked.root()).unwrap();
    assert!(linked.prepare().is_err());
}

fn abandoned_login(paths: &Paths) -> PathBuf {
    let p = paths.login_root().join("login-abandoned");
    std::fs::create_dir_all(p.join(".cloudflared")).unwrap();
    ra::write_private(&p.join("attempt.json"), &json!({"kind":"keelson-login","pid":1,"at":1}).to_string()).unwrap();
    drop(ra::file_lock(&p.join("attempt.lock"), false).unwrap());
    ra::write_private(&p.join(".cloudflared/cert.pem"), API_TOKEN).unwrap();
    p
}

#[cfg(unix)]
#[test]
fn remote_watcher_and_cli_start_expire_signin_and_sweep_login() {
    for cli in [false, true] {
        let paths = Paths { dir: tmp(if cli { "cli-sweep" } else { "watch-sweep" }) };
        let mgr = Manager::new(paths.clone(), 8123, false, "127.0.0.1", &Remote::default(), Arc::new(cloudflare(json!([]))));
        mgr.start();
        let mut old = signin(); old.at = 1;
        old.save(&paths.signin()).unwrap();
        let abandoned = abandoned_login(&paths);
        if cli {
            assert_eq!(crate::remote_access_cli::main(&["status".into(), "--db".into(), paths.dir.join("keelson.db").to_string_lossy().into()]), 0);
        } else {
            // No sign-in/status read: only the background watcher does cleanup.
            for _ in 0..80 {
                if !paths.signin().exists() && !abandoned.exists() { break; }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        assert!(!paths.signin().exists());
        assert!(!abandoned.exists());
        let fresh = signin(); fresh.save(&paths.signin()).unwrap();
        assert!(SignIn::load(&paths.signin()).is_some());
        old.save(&paths.signin()).unwrap();
        assert!(SignIn::load(&paths.signin()).is_none());
    }
}

#[test]
fn remote_dns_recheck_keeps_new_record_and_remembers_tunnel() {
    let count = Mutex::new(0);
    let underlying = cloudflare(json!([]));
    let api = FakeApi::new(move |m, p, b| {
        if m == "GET" && p.contains("/dns_records") {
            let mut n = count.lock().unwrap(); *n += 1;
            if *n == 2 { return (200, json!([{"type":"A","name":"crm.example.com","content":"192.0.2.1"}])); }
        }
        (underlying.handler)(m, p, b)
    });
    let mut saved = vec![];
    let e = ra::provision(&api, &signin(), &[], "crm.example.com", "keelson", 8123, &mut |o| { saved.push(o); Ok(()) }).unwrap_err();
    assert_eq!(e.1, "address_in_use");
    assert_eq!(saved[0].id, TUNNEL_ID);
    assert_eq!(api.calls().iter().filter(|(m, _)| m != "GET").count(), 1);
}

#[test]
fn remote_off_during_creation_preserves_owned_tunnel() {
    let paths = Paths { dir: tmp("orphan") };
    signin().save(&paths.signin()).unwrap();
    let p = paths.clone();
    let underlying = cloudflare(json!([]));
    let api = FakeApi::new(move |m, url, b| {
        if m == "POST" && url.ends_with("/cfd_tunnel") {
            let tx = ra::Mutation::begin(&p).unwrap();
            tx.commit(|| Settings::default().off("concurrent off").save(&p.settings())).unwrap();
        }
        (underlying.handler)(m, url, b)
    });
    let mgr = Manager::new(paths.clone(), 8123, false, "127.0.0.1", &Remote::default(), Arc::new(api));
    assert!(mgr.change("named", &json!({"hostname":"crm.example.com"}), "test").is_err());
    let saved = Settings::load(&paths.settings()).unwrap();
    assert_eq!(saved.mode, "off");
    assert_eq!(saved.owned[0].id, TUNNEL_ID);
}

#[test]
fn remote_same_size_same_mtime_rewrite_is_detected() {
    let paths = Paths { dir: tmp("same-stat") };
    let mgr = Manager::new(paths.clone(), 8123, false, "127.0.0.1", &Remote::default(), Arc::new(cloudflare(json!([]))));
    let a = Settings::default().with_token(TOKEN, Some("one.example.com".into()), "test").unwrap();
    a.save(&paths.settings()).unwrap();
    mgr.reconcile(true);
    let time = std::fs::metadata(paths.settings()).unwrap().modified().unwrap();
    let mut b = a; b.hostname = Some("two.example.com".into());
    b.save(&paths.settings()).unwrap();
    std::fs::File::options().write(true).open(paths.settings()).unwrap().set_modified(time).unwrap();
    mgr.reconcile(false);
    assert_eq!(mgr.status_value()["hostname"], "two.example.com");
    mgr.change("off", &json!({}), "test").unwrap();
}

#[test]
fn remote_status_path_is_relative_and_manager_refuses_dev_changes() {
    let paths = Paths { dir: tmp("dev-direct") };
    let mgr = Manager::new(paths.clone(), 8123, true, "127.0.0.1", &Remote::default(), Arc::new(cloudflare(json!([]))));
    for action in ["login", "named", "quick", "off", "token"] {
        assert_eq!(mgr.change(action, &json!({}), "test").unwrap_err().1, "dev_mode");
    }
    for v in [mgr.status_value(), ra::offline_status(&paths)] {
        assert_eq!(v["settings_file"], "remote-access/remote-access.json");
        assert!(!v.to_string().contains(paths.dir.to_str().unwrap()));
    }
}

#[test]
fn remote_cloudflare_client_pins_origin_and_disables_redirects() {
    let config = format!("{:?}", ra::Ureq::agent());
    assert!(config.contains("redirects: 0"), "{config}");
    for url in ["http://api.cloudflare.com/client/v4/zones", "https://api.cloudflare.com.evil/client/v4/zones", "https://api.cloudflare.com/client/v4evil/zones", "https://api.cloudflare.com@evil/client/v4/zones"] {
        assert_eq!(ra::Ureq.send("GET", url, API_TOKEN, None).unwrap_err(), "not Cloudflare's API");
    }
}

#[test]
fn remote_review_ui_and_docs() {
    let ui = include_str!("../../../ui/index.html");
    assert!(ui.contains("ttl.textContent=n==='Remote'?'Remote access':"));
    assert!(ui.contains("token=ui.input({type:'password',autocomplete:'new-password'})"));
    let docs = include_str!("../../../docs/remote-access.md");
    for s in ["remote-access/", "0700", "0775", "remote-access.lock", "remote-access-revision", "until you revoke it there"] { assert!(docs.contains(s), "{s}"); }
    assert!(!include_str!("../../../LEARNING.md").contains("Remote-access verification in this sandbox"));
}

#[test]
fn remote_oauth_and_cross_site_changes_are_refused() {
    use sha2::{Digest, Sha256};
    let mut t = setup(false, None);
    let token = "kat_remote_regression";
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    t.s.app.db.execute("INSERT INTO _oauth_tokens (hash, kind, client_id, actor, scope, expires) VALUES (?1, 'access', 'test', 'aisha', 'owner', ?2)", keelson_core::params![hash, (ra::now_ms()/1000 + 3600) as i64]).unwrap();
    assert!(keelson_core::oauth::lookup(&t.s.app.db, token).is_some());
    let bearer = format!("Bearer {token}");
    let c = t.owner_cookie.clone();
    for headers in [
        vec![LOCAL, ("Authorization", bearer.as_str())],
        vec![LOCAL, ("Cookie", &c), ("Authorization", bearer.as_str())],
        vec![LOCAL, ("Cookie", &c), ("Sec-Fetch-Site", "cross-site")],
        vec![LOCAL, ("Cookie", &c), ("Origin", "null")],
    ] {
        for action in ["login", "named", "quick", "off", "token"] {
            let r = send(&mut t.s, "POST", &format!("/api/v1/remote-access/{action}"), "{}", "127.0.0.1", &headers);
            assert_eq!(r.status, 403, "{headers:?}: {action}");
        }
    }
    assert!(calls(&t).is_empty());
}

#[test]
fn remote_created_id_is_saved_before_response_validation() {
    let underlying = cloudflare(json!([]));
    let api = FakeApi::new(move |m, p, b| {
        if m == "POST" && p.ends_with("/cfd_tunnel") {
            return (200, json!({"id":TUNNEL_ID,"name":"unexpected","config_src":"local"}));
        }
        (underlying.handler)(m, p, b)
    });
    let mut owned = vec![];
    assert!(ra::provision(&api, &signin(), &[], "crm.example.com", "keelson", 8123, &mut |o| { owned.push(o); Ok(()) }).is_err());
    assert_eq!(owned[0].id, TUNNEL_ID);
}

#[test]
fn remote_off_recovers_non_object_settings_and_preserves_late_ownership() {
    let paths = Paths { dir: tmp("off-recovery") };
    paths.prepare().unwrap();
    for corrupt in ["[1]", "\"text\"", "null", "{broken"] {
        ra::write_private(&paths.settings(), corrupt).unwrap();
        let off = Settings::load_for_off(&paths.settings()).off("test");
        assert_eq!(off.mode, "off");
        assert!(off.owned.is_empty());
    }
    let tx = ra::Mutation::begin(&paths).unwrap();
    let off = Settings::load_for_off(&paths.settings()).off("test");
    ra::remember_owned(&paths, Owned { id: TUNNEL_ID.into(), account_id: ACCOUNT.into(), name: "keelson".into() }).unwrap();
    tx.commit(|| off.save_preserving_owned(&paths.settings())).unwrap();
    let saved = Settings::load(&paths.settings()).unwrap();
    assert_eq!(saved.mode, "off");
    assert_eq!(saved.owned[0].id, TUNNEL_ID);
}
