//! Remote access: who the client is behind a tunnel, the per-address sign-in
//! brake, security headers, the audit log's address, and `--tunnel` parsing.
use crate::tunnel::{self, Mode, Remote};
use keelson_core::http::{client_ip, Request, Response, Server};
use keelson_core::users::{self, Throttle, IP_MAX_FAILS, NAME_MAX_FAILS_ALL};
use keelson_core::{changes, App};
use serde_json::Value;

fn req(peer: &str, headers: &[(&str, &str)]) -> Request {
    let ip: std::net::IpAddr = peer.parse().unwrap();
    Request {
        method: "GET".into(),
        path: "/healthz".into(),
        query: String::new(),
        body: vec![],
        headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        peer_loopback: ip.is_loopback(),
        peer_ip: Some(ip.to_string()),
    }
}

fn server(public_url: &str, dev: bool, with_admin: bool) -> Server {
    let db = crate::open_db(":memory:").unwrap();
    let contract = changes::parse_and_check("app: { name: t }\nentities:\n  Note:\n    fields:\n      title: { type: text }\n").unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    if with_admin {
        users::create_first_admin(&db, "aisha", "aisha long password").unwrap();
    }
    let app = App { db, contract, contract_path: String::new(), throttle: Throttle::default(), files: None };
    Server::new(app, public_url, dev, false)
}

fn send(s: &mut Server, method: &str, path: &str, body: &str, peer: &str, headers: &[(&str, &str)]) -> Response {
    let mut r = req(peer, headers);
    r.method = method.into();
    r.path = path.into();
    r.body = body.as_bytes().to_vec();
    s.handle(&r)
}

fn header<'a>(r: &'a Response, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn json(r: &Response) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}

#[test]
fn trusted_proxy_on_this_machine_names_the_client() {
    let cf = req("127.0.0.1", &[("Cf-Connecting-Ip", "203.0.113.7"), ("X-Forwarded-For", "198.51.100.1, 127.0.0.1")]);
    assert_eq!(client_ip(&cf, true), (Some("203.0.113.7".into()), true));
    // no Cf-Connecting-Ip: the first X-Forwarded-For entry
    let xff = req("127.0.0.1", &[("X-Forwarded-For", " 198.51.100.1 , 10.0.0.1")]);
    assert_eq!(client_ip(&xff, true), (Some("198.51.100.1".into()), true));
    let v6 = req("::1", &[("Cf-Connecting-Ip", "2001:db8::5")]);
    assert_eq!(client_ip(&v6, true), (Some("2001:db8::5".into()), true));
    // garbage in the header: the peer, not reliable
    let bad = req("127.0.0.1", &[("Cf-Connecting-Ip", "not an ip"), ("X-Forwarded-For", "<script>")]);
    assert_eq!(client_ip(&bad, true), (Some("127.0.0.1".into()), false));
    // a header claiming this machine is not a stranger's address to count
    let lo = req("127.0.0.1", &[("Cf-Connecting-Ip", "127.0.0.1")]);
    assert_eq!(client_ip(&lo, true), (Some("127.0.0.1".into()), false));
}

#[test]
fn forged_headers_from_another_machine_are_ignored() {
    // a direct connection from the network writing the headers itself
    let spoof = req("192.0.2.50", &[("Cf-Connecting-Ip", "203.0.113.7"), ("X-Forwarded-For", "203.0.113.8")]);
    let (ip, reliable) = client_ip(&spoof, true);
    assert_eq!(ip.as_deref(), Some("192.0.2.50"));
    // forwarding headers from a proxy that is not trusted: clients may share its address
    assert!(!reliable);
    let direct = req("192.0.2.50", &[]);
    assert_eq!(client_ip(&direct, true), (Some("192.0.2.50".into()), true));
}

#[test]
fn without_trust_proxy_headers_are_never_believed() {
    let cf = req("127.0.0.1", &[("Cf-Connecting-Ip", "203.0.113.7")]);
    assert_eq!(client_ip(&cf, false), (Some("127.0.0.1".into()), false));
    let local = req("127.0.0.1", &[]);
    assert_eq!(client_ip(&local, false), (Some("127.0.0.1".into()), false));
    let lan = req("192.0.2.9", &[]);
    assert_eq!(client_ip(&lan, false), (Some("192.0.2.9".into()), true));
}

/// The safety property: with --trust-proxy, a request relayed by a tunnel on
/// this machine is never "this machine", even when its headers claim 127.0.0.1.
#[test]
fn proxied_request_is_never_local() {
    let mut s = server("", false, false);
    s.trust_proxy = true;
    let host = ("Host", "localhost:8080");
    let direct = send(&mut s, "GET", "/api/v1/auth/state", "", "127.0.0.1", &[host]);
    assert_eq!(json(&direct)["setup_code_required"], false);
    for fwd in [("Cf-Connecting-Ip", "127.0.0.1"), ("X-Forwarded-For", "127.0.0.1"), ("Forwarded", "for=127.0.0.1")] {
        let r = send(&mut s, "GET", "/api/v1/auth/state", "", "127.0.0.1", &[host, fwd]);
        assert_eq!(json(&r)["setup_code_required"], true, "{:?}", fwd);
        // creating the first admin through the tunnel needs the setup code
        let r = send(&mut s, "POST", "/api/v1/auth/setup", r#"{"name":"eve","password":"eve long password 1"}"#, "127.0.0.1", &[host, fwd]);
        assert_eq!(r.status, 403, "{:?}", fwd);
    }
    // dev mode: no sign-in only for direct requests from this machine
    let mut d = server("", true, true);
    d.trust_proxy = true;
    assert_eq!(send(&mut d, "GET", "/api/v1/audit", "", "127.0.0.1", &[host]).status, 200);
    assert_eq!(send(&mut d, "GET", "/api/v1/audit", "", "127.0.0.1", &[host, ("Cf-Connecting-Ip", "127.0.0.1")]).status, 401);
}

#[test]
fn a_stranger_cannot_lock_out_a_user_name() {
    let t = Throttle::default();
    let now = 1_000_000;
    for _ in 0..5 {
        assert_eq!(t.locked("aisha", Some("203.0.113.66"), now), None);
        t.record_failure("aisha", Some("203.0.113.66"), now);
    }
    // the stranger's address is locked for that name ...
    assert!(t.locked("Aisha", Some("203.0.113.66"), now).is_some());
    // ... but aisha, from her own address, is not
    assert_eq!(t.locked("aisha", Some("198.51.100.20"), now), None);
    // and after a quiet minute the stranger may try again
    assert_eq!(t.locked("aisha", Some("203.0.113.66"), now + 61), None);
}

#[test]
fn one_address_is_locked_after_many_failures_on_any_names() {
    let t = Throttle::default();
    let now = 2_000_000;
    let ip = Some("203.0.113.9");
    for i in 0..IP_MAX_FAILS {
        assert_eq!(t.locked(&format!("user{}", i), ip, now), None);
        t.record_failure(&format!("user{}", i), ip, now);
    }
    // a name it never tried is locked too, for ten minutes
    assert!(t.locked("someone-new", ip, now).unwrap() > 500);
    assert!(t.locked("someone-new", ip, now + 599).is_some());
    assert_eq!(t.locked("someone-new", ip, now + 601), None);
    // other addresses are not affected
    assert_eq!(t.locked("someone-new", Some("203.0.113.10"), now), None);
    // a right password does not clear the address's count
    t.record_success("user0", ip);
    assert!(t.locked("user0", ip, now).is_some());
}

#[test]
fn guessing_from_many_addresses_still_locks_the_name() {
    let t = Throttle::default();
    let now = 3_000_000;
    for i in 0..NAME_MAX_FAILS_ALL {
        let ip = format!("203.0.113.{}", i % 250);
        t.record_failure("aisha", Some(&ip), now);
    }
    assert!(t.locked("aisha", Some("198.51.100.20"), now).is_some());
    assert_eq!(t.locked("bob", Some("198.51.100.20"), now), None);
}

#[test]
fn ipv6_addresses_count_per_64() {
    assert_eq!(users::address_block("2001:db8:1:2:aaaa::1"), "2001:db8:1:2::/64");
    assert_eq!(users::address_block("::ffff:203.0.113.5"), "203.0.113.5");
    assert_eq!(users::address_block("203.0.113.5"), "203.0.113.5");
    let t = Throttle::default();
    let now = 5_000_000;
    // rotating through one /64 is still one client
    for i in 0..IP_MAX_FAILS {
        t.record_failure(&format!("user{}", i), Some(&format!("2001:db8:1:2::{:x}", i + 1)), now);
    }
    assert!(t.locked("someone", Some("2001:db8:1:2:ffff::9"), now).is_some());
    assert_eq!(t.locked("someone", Some("2001:db8:1:3::1"), now), None);
}

#[test]
fn unknown_address_keeps_the_per_name_lock() {
    let t = Throttle::default();
    let now = 4_000_000;
    for _ in 0..5 {
        t.record_failure("aisha", None, now);
    }
    assert!(t.locked("aisha", None, now).is_some());
    // a real address is counted separately
    assert_eq!(t.locked("aisha", Some("198.51.100.20"), now), None);
    t.record_success("aisha", None);
    assert_eq!(t.locked("aisha", None, now), None);
}

#[test]
fn sign_in_through_the_tunnel_uses_the_per_address_brake() {
    let mut s = server("https://crm.example.com", false, true);
    s.trust_proxy = true;
    let h = [("Host", "crm.example.com"), ("Cf-Connecting-Ip", "203.0.113.66")];
    for _ in 0..5 {
        let r = send(&mut s, "POST", "/api/v1/auth/login", r#"{"name":"aisha","password":"wrong"}"#, "127.0.0.1", &h);
        assert_eq!(r.status, 401);
    }
    let r = send(&mut s, "POST", "/api/v1/auth/login", r#"{"name":"aisha","password":"aisha long password"}"#, "127.0.0.1", &h);
    assert_eq!(r.status, 429);
    let r = send(&mut s, "POST", "/api/v1/auth/login", r#"{"name":"aisha","password":"aisha long password"}"#, "127.0.0.1", &[("Host", "crm.example.com"), ("Cf-Connecting-Ip", "198.51.100.20")]);
    assert_eq!(r.status, 200);
}

#[test]
fn audit_entries_record_the_client_address() {
    let mut s = server("https://crm.example.com", false, false);
    s.trust_proxy = true;
    let code = s.setup_code.clone();
    let body = format!(r#"{{"name":"aisha","password":"aisha long password","setup_code":"{}"}}"#, code);
    let r = send(&mut s, "POST", "/api/v1/auth/setup", &body, "127.0.0.1", &[("Host", "crm.example.com"), ("Cf-Connecting-Ip", "203.0.113.7")]);
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let cookie = header(&r, "Set-Cookie").unwrap().split(';').next().unwrap().to_string();
    let ip: Option<String> = s.app.db.query_row("SELECT ip FROM _audit WHERE action = 'create first admin'", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(ip.as_deref(), Some("203.0.113.7"));
    // the API shows it next to the older fields
    let r = send(&mut s, "GET", "/api/v1/audit", "", "127.0.0.1", &[("Host", "crm.example.com"), ("Cf-Connecting-Ip", "203.0.113.7"), ("Cookie", &cookie)]);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let items = json(&r)["items"].clone();
    assert_eq!(items[0]["ip"], "203.0.113.7");
    assert_eq!(items[0]["actor"], "aisha");
    // nothing is left behind on the thread for the next request
    assert_eq!(keelson_core::client_ip(), None);
}

#[test]
fn every_response_has_security_headers() {
    let mut plain = server("", false, false);
    for (path, method) in [("/healthz", "GET"), ("/", "GET"), ("/api/v1/Note", "GET"), ("/nowhere", "GET"), ("/api/v1/auth/login", "POST")] {
        let r = send(&mut plain, method, path, "{}", "127.0.0.1", &[("Host", "localhost:8080")]);
        assert_eq!(header(&r, "X-Content-Type-Options"), Some("nosniff"), "{}", path);
        assert_eq!(header(&r, "Referrer-Policy"), Some("strict-origin-when-cross-origin"), "{}", path);
        assert_eq!(header(&r, "X-Frame-Options"), Some("DENY"), "{}", path);
        assert_eq!(header(&r, "Strict-Transport-Security"), None, "plain http: {}", path);
    }
    let mut public = server("https://crm.example.com", false, false);
    let r = send(&mut public, "GET", "/healthz", "", "127.0.0.1", &[("Host", "crm.example.com"), ("Cf-Connecting-Ip", "203.0.113.7")]);
    assert_eq!(header(&r, "Strict-Transport-Security"), Some("max-age=31536000"));
    // a route's own header is kept, never doubled
    let r = send(&mut public, "GET", "/oauth/authorize", "", "127.0.0.1", &[("Host", "crm.example.com")]);
    assert_eq!(header(&r, "Referrer-Policy"), Some("same-origin"));
    assert_eq!(r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Referrer-Policy")).count(), 1);
    // a quick tunnel: https from the proxy's header
    let mut quick = server("", false, false);
    let r = send(&mut quick, "GET", "/healthz", "", "127.0.0.1", &[("Host", "abc.trycloudflare.com"), ("X-Forwarded-Proto", "https")]);
    assert!(header(&r, "Strict-Transport-Security").is_some());
    // documents are shown in the UI's own frame
    let doc = keelson_core::documents::headers("q.html");
    assert!(doc.iter().any(|(k, v)| k == "X-Frame-Options" && v == "SAMEORIGIN"));
}

#[test]
fn tunnel_options() {
    let env_none = |_: &str| None;
    let args = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
    assert_eq!(Remote::from_args(&args("--port 8080"), env_none).unwrap(), Remote::default());
    let r = Remote::from_args(&args("--tunnel quick"), env_none).unwrap();
    assert_eq!(r.tunnel, Some(Mode::Quick));
    assert!(r.trust_proxy, "a tunnel implies trust-proxy");
    assert!(Remote::from_args(&args("--trust-proxy"), env_none).unwrap().trust_proxy);
    assert!(Remote::from_args(&[], |k| (k == "KEELSON_TRUST_PROXY").then(|| "1".to_string())).unwrap().trust_proxy);
    let token = "eyJhIjoiYWJjZGVmIiwidCI6IjEyMzQ1Njc4LTEyMzQiLCJzIjoiWFhYWCJ9";
    let r = Remote::from_args(&[], |k| (k == "KEELSON_TUNNEL").then(|| token.to_string())).unwrap();
    assert_eq!(r.tunnel, Some(Mode::Named(token.into())));
    // a missing value is an error, not the next flag taken as a token
    assert!(Remote::from_args(&args("--tunnel --port 8080"), env_none).is_err());
    assert!(Remote::from_args(&args("--tunnel"), env_none).is_err());
    assert!(Remote::from_args(&args("--tunnel short"), env_none).is_err());
    assert!(Remote::from_args(&args("--cloudflared"), env_none).is_err());
    // the flag wins over the environment, and `off` turns it off
    assert_eq!(Remote::from_args(&args("--tunnel off"), |k| (k == "KEELSON_TUNNEL").then(|| "quick".to_string())).unwrap().tunnel, None);

    // never in dev mode; only where cloudflared can reach the server
    let quick = Remote { trust_proxy: true, tunnel: Some(Mode::Quick), cloudflared: None, source: Some("--tunnel".into()) };
    assert!(tunnel::check(&quick, true, "127.0.0.1").unwrap_err().contains("dev mode"));
    assert!(tunnel::check(&quick, false, "192.0.2.4").is_err());
    assert!(tunnel::check(&quick, false, "127.0.0.1").is_ok());
    assert!(tunnel::check(&Remote::default(), true, "127.0.0.1").is_ok());

    // cloudflared's command lines; the token never on the command line
    let (a, e) = tunnel::command_line(&Mode::Quick, 8123);
    assert_eq!(a, ["tunnel", "--no-autoupdate", "--url", "http://127.0.0.1:8123"]);
    assert!(e.is_empty());
    let (a, e) = tunnel::command_line(&Mode::Named(token.into()), 8123);
    assert_eq!(a, ["tunnel", "--no-autoupdate", "run"]);
    assert!(!a.iter().any(|x| x.contains(token)));
    assert_eq!(e, [("TUNNEL_TOKEN".to_string(), token.to_string())]);

    let err = tunnel::find_cloudflared(Some("/nonexistent/cloudflared")).unwrap_err();
    assert!(err.contains("/nonexistent/cloudflared"), "{}", err);

    let s = tunnel::exposure_summary("127.0.0.1", 8080, "", &quick);
    assert!(s.contains("127.0.0.1:8080") && s.contains("this machine only") && s.contains("trust-proxy: on") && s.contains("tunnel: quick"), "{}", s);
    let s = tunnel::exposure_summary("0.0.0.0", 8080, "https://crm.example.com", &Remote::default());
    assert!(s.contains("every network interface") && s.contains("https://crm.example.com") && s.contains("trust-proxy: off") && s.contains("tunnel: off"), "{}", s);
}

#[test]
fn quick_tunnel_address_is_read_from_cloudflared_output() {
    let lines = [
        "2026-12-02T03:04:05Z INF |  https://shiny-cat-lake-river.trycloudflare.com                                     |",
        "2026-12-02T03:04:05Z INF +--------------------------------------------------------------------------------------------+",
        "2026-12-02T03:04:04Z INF Requesting new quick Tunnel on trycloudflare.com...",
        "2026-12-02T03:04:04Z ERR failed to request quick Tunnel: Post \"https://api.trycloudflare.com/tunnel\": dial tcp",
        "see https://developers.cloudflare.com/cloudflare-one/",
    ];
    assert_eq!(tunnel::parse_quick_url(lines[0]).as_deref(), Some("https://shiny-cat-lake-river.trycloudflare.com"));
    for l in &lines[1..] {
        assert_eq!(tunnel::parse_quick_url(l), None, "{}", l);
    }
}
