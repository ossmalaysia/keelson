//! Connecting an AI client through the sign-in page, as a browser submits it.
//!
//! Locks two rules that pull against each other: the server refuses
//! `Origin: null` (sandboxed iframes and data: pages on any site), and its own
//! sign-in page must therefore never use `Referrer-Policy: no-referrer`, under
//! which browsers send `Origin: null` with the page's own form. v0.0.6 broke
//! this: clicking Allow returned `cross_site`.
use keelson_core::http::{Request, Response, Server};
use keelson_core::{changes, users, App};
use serde_json::Value;

const HOST: &str = "keelson.example";
const CB: &str = "https://claude.ai/api/mcp/auth_callback";

fn server() -> Server {
    let db = crate::open_db(":memory:").unwrap(); // with the sign-in and OAuth tables
    let contract = changes::parse_and_check("app: { name: t }\nentities:\n  Note:\n    fields:\n      title: { type: text }\n").unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    users::create_first_admin(&db, "aisha", "aisha long password").unwrap();
    let app = App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None };
    Server::new(app, &format!("https://{}", HOST), false, false)
}

fn send(s: &mut Server, method: &str, path: &str, query: &str, body: &str, headers: &[(&str, &str)]) -> Response {
    let mut h: Vec<(String, String)> = vec![("Host".into(), HOST.into())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    s.handle(&Request { method: method.into(), path: path.into(), query: query.into(), body: body.as_bytes().to_vec(), headers: h, peer_loopback: false, peer_ip: None })
}

fn header<'a>(r: &'a Response, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect()
}

/// A registered client and the authorize query it sends.
fn client(s: &mut Server) -> String {
    let r = send(s, "POST", "/oauth/register", "", &format!(r#"{{"client_name":"Claude","redirect_uris":["{}"]}}"#, CB), &[("Content-Type", "application/json")]);
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let id = serde_json::from_slice::<Value>(&r.body).unwrap()["client_id"].as_str().unwrap().to_string();
    let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    format!("response_type=code&client_id={}&redirect_uri={}&state=s1&code_challenge={}&code_challenge_method=S256", enc(&id), enc(CB), challenge)
}

/// The `Origin` a browser puts on a form submitted from a page with this
/// `Referrer-Policy` back to the page's own server (Fetch: "serializing a
/// request origin" gives "null" under no-referrer).
fn browser_origin(policy: Option<&str>) -> String {
    match policy.map(|p| p.rsplit(',').next().unwrap_or("").trim().to_ascii_lowercase()) {
        Some(p) if p == "no-referrer" => "null".into(),
        _ => format!("https://{}", HOST),
    }
}

#[test]
fn sign_in_page_never_uses_no_referrer() {
    let mut s = server();
    let q = client(&mut s);
    let page = send(&mut s, "GET", "/oauth/authorize", &q, "", &[]);
    assert_eq!(page.status, 200);
    let policy = header(&page, "Referrer-Policy");
    assert!(
        matches!(policy, Some("same-origin") | Some("strict-origin") | Some("strict-origin-when-cross-origin")),
        "the sign-in page's Referrer-Policy is {:?}: under no-referrer (or none set to it) the browser sends `Origin: null` with the page's own form and the cross-site check refuses Allow",
        policy
    );
}

#[test]
fn allow_on_the_sign_in_page_reaches_the_client() {
    let mut s = server();
    let q = client(&mut s);
    let page = send(&mut s, "GET", "/oauth/authorize", &q, "", &[]);
    let origin = browser_origin(header(&page, "Referrer-Policy"));
    let form = format!("{}&username=aisha&password={}&grant_scope=use&action=allow", q, enc("aisha long password"));
    let r = send(&mut s, "POST", "/oauth/authorize", "", &form, &[
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("Origin", &origin),
        ("Sec-Fetch-Site", "same-origin"),
    ]);
    assert_eq!(r.status, 302, "Allow was refused: {}", String::from_utf8_lossy(&r.body));
    assert!(header(&r, "Location").unwrap_or("").starts_with(CB));
}

#[test]
fn a_form_from_another_site_or_a_sandbox_is_still_refused() {
    for origin in ["null", "https://evil.example"] {
        let mut s = server();
        let q = client(&mut s);
        let form = format!("{}&username=aisha&password={}&grant_scope=use&action=allow", q, enc("aisha long password"));
        let r = send(&mut s, "POST", "/oauth/authorize", "", &form, &[("Content-Type", "application/x-www-form-urlencoded"), ("Origin", origin)]);
        assert_eq!(r.status, 403, "Origin {} was let through", origin);
        assert!(header(&r, "Location").is_none());
    }
}
