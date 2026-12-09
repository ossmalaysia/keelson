//! One-time upload links: the AI agent asks for a link and its code tool sends
//! the raw bytes there, so a file never has to be written out as base64. The
//! link is the permission for one file, for ten minutes; the file is a pending
//! file of whoever asked, exactly as if they had uploaded it.
use crate::documents_tests::{workspace, T};
use keelson_core::http::Request;
use keelson_core::params;
use serde_json::{json, Value};

const APP: &str = r#"
keelson: 1
app: { name: papers, title: Papers }
roles:
  sales: { title: Sales }
entities:
  Doc:
    fields:
      title: { type: text, required: true }
      file: { type: file, accept: [pdf], max_mb: 1 }
    access:
      - { roles: [sales], allow: [all] }
"#;

fn tool(t: &mut T, key: &str, name: &str, args: Value) -> (bool, Value) {
    let (c, r) = t.json(key, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}));
    assert_eq!(c, 200, "{r}");
    let text = r["result"]["content"][0]["text"].as_str().unwrap_or("").to_string();
    (r["result"]["isError"] == json!(true), serde_json::from_str(&text).unwrap_or(json!({"text": text})))
}

fn link(t: &mut T, key: &str, args: Value) -> String {
    let (err, v) = tool(t, key, "create_upload_link", args);
    assert!(!err, "{v}");
    v["url"].as_str().unwrap().to_string()
}

/// Send bytes to a link the way `curl -T` does: no sign-in at all.
fn put(t: &mut T, url: &str, method: &str, ctype: &str, body: &[u8]) -> (u16, Value) {
    let path = url.strip_prefix("http://localhost").unwrap_or(url).to_string();
    let r = t.s.handle(&Request { method: method.into(), path, query: String::new(), body: body.to_vec(), headers: vec![("Host".into(), "localhost".into()), ("Content-Type".into(), ctype.into())], peer_loopback: false, peer_ip: Some("203.0.113.9".into()) });
    (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
}

#[test]
fn a_file_sent_to_a_link_is_a_pending_upload_of_whoever_asked() {
    let mut t = workspace(APP);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let (err, v) = tool(&mut t, &sales, "create_upload_link", json!({"name": "proposal.pdf", "mime": "application/pdf"}));
    assert!(!err, "{v}");
    let url = v["url"].as_str().unwrap().to_string();
    assert!(url.starts_with("http://localhost/api/v1/uploads/ul_"), "{url}");
    assert!(v["how"].as_str().unwrap().contains("curl -sS -T 'proposal.pdf'"), "{v}");
    assert!(v["expires_at"].as_str().unwrap().ends_with('Z'));
    let (c, f) = put(&mut t, &url, "PUT", "application/octet-stream", b"%PDF-1.4 proposal");
    assert_eq!(c, 201, "{f}");
    assert_eq!((f["name"].clone(), f["mime"].clone(), f["size"].clone()), (json!("proposal.pdf"), json!("application/pdf"), json!(17)));
    let id = f["id"].as_str().unwrap().to_string();
    // only whoever asked for the link may attach it, as with any pending upload
    let (c, e) = t.json(&manager, "POST", "/api/v1/records/Doc", json!({"title": "Theirs", "file": id}));
    assert_eq!((c, e["error"]["code"].clone()), (422, json!("invalid_file")), "{e}");
    let (c, d) = t.json(&sales, "POST", "/api/v1/records/Doc", json!({"title": "Proposal", "file": id}));
    assert_eq!(c, 201, "{d}");
    assert_eq!(d["file"]["id"], json!(id));
    // the token is kept only as a hash
    let raw = url.rsplit('/').next().unwrap().to_string();
    let n: i64 = t.s.app.db.query_row("SELECT COUNT(*) FROM _upload_links WHERE hash = ?1", params![raw], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn a_link_takes_one_file_for_ten_minutes_and_says_why_it_refuses() {
    let mut t = workspace(APP);
    let sales = t.sales.clone();
    let url = link(&mut t, &sales, json!({"name": "scan.pdf"}));
    // an empty body stores nothing and leaves the link usable
    assert_eq!(put(&mut t, &url, "PUT", "application/pdf", b"").1["error"]["code"], json!("empty_file"));
    // no mime given: the upload's Content-Type
    let (c, f) = put(&mut t, &url, "POST", "application/pdf; charset=binary", b"%PDF scan");
    assert_eq!((c, f["mime"].clone()), (201, json!("application/pdf")), "{f}");
    let (c, e) = put(&mut t, &url, "PUT", "application/pdf", b"%PDF again");
    assert_eq!((c, e["error"]["code"].clone()), (409, json!("link_used")));
    // unknown, and expired
    let (c, e) = put(&mut t, "/api/v1/uploads/ul_0000", "PUT", "application/pdf", b"%PDF");
    assert_eq!((c, e["error"]["code"].clone()), (404, json!("not_found")));
    let old = link(&mut t, &sales, json!({"name": "late.pdf"}));
    t.s.app.db.execute("UPDATE _upload_links SET expires = 1 WHERE used_at IS NULL", params![]).unwrap();
    let (c, e) = put(&mut t, &old, "PUT", "application/pdf", b"%PDF");
    assert_eq!((c, e["error"]["code"].clone()), (410, json!("link_expired")));
    // over the server's upload limit: refused, nothing stored
    let big = link(&mut t, &sales, json!({"name": "big.pdf"}));
    keelson_core::files::set_upload_max(8);
    let (c, e) = put(&mut t, &big, "PUT", "application/pdf", b"%PDF more than eight bytes");
    keelson_core::files::set_upload_max(keelson_core::files::DEFAULT_UPLOAD_MAX);
    assert_eq!((c, e["error"]["code"].clone()), (413, json!("too_large")));
    assert_eq!(put(&mut t, &big, "PUT", "application/pdf", b"%PDF").0, 201, "the link still works after a refusal");
    // a page on another site cannot use a link it was shown
    let other = link(&mut t, &sales, json!({"name": "x.pdf"}));
    let path = other.strip_prefix("http://localhost").unwrap().to_string();
    let r = t.s.handle(&Request { method: "PUT".into(), path, query: String::new(), body: b"%PDF".to_vec(), headers: vec![("Host".into(), "localhost".into()), ("Origin".into(), "https://evil.example".into())], peer_loopback: false, peer_ip: None });
    assert_eq!(r.status, 403);
}

#[test]
fn the_link_points_at_the_public_address_and_takes_any_bytes() {
    let mut t = workspace(APP);
    let sales = t.sales.clone();
    // asked through a tunnel: the link uses the public name and https, as the caller reached it
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "create_upload_link", "arguments": {"name": "photo.pdf"}}}).to_string().into_bytes();
    let r = t.s.handle(&Request { method: "POST".into(), path: "/mcp".into(), query: String::new(), body, headers: vec![("Host".into(), "portal.example.com".into()), ("X-Forwarded-Proto".into(), "https".into()), ("Content-Type".into(), "application/json".into()), ("Authorization".into(), format!("Bearer {sales}"))], peer_loopback: false, peer_ip: None });
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    let made: Value = serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let url = made["url"].as_str().unwrap();
    assert!(url.starts_with("https://portal.example.com/api/v1/uploads/ul_"), "{url}");
    // binary, not text: every byte value, stored as sent
    let bytes: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
    let path = url.strip_prefix("https://portal.example.com").unwrap().to_string();
    let r = t.s.handle(&Request { method: "PUT".into(), path, query: String::new(), body: bytes.clone(), headers: vec![("Host".into(), "portal.example.com".into()), ("Content-Type".into(), "application/pdf".into())], peer_loopback: false, peer_ip: None });
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let f: Value = serde_json::from_slice(&r.body).unwrap();
    let (c, got) = (t.call(&sales, "GET", &format!("/api/v1/files/{}", f["id"].as_str().unwrap()), vec![], &[]).status, t.call(&sales, "GET", &format!("/api/v1/files/{}", f["id"].as_str().unwrap()), vec![], &[]).body);
    assert_eq!((c, got), (200, bytes));
}

#[test]
fn asking_for_a_link_needs_a_name_a_signed_in_caller_and_has_a_limit() {
    let mut t = workspace(APP);
    let sales = t.sales.clone();
    // the same over REST
    let (c, v) = t.json(&sales, "POST", "/api/v1/uploads", json!({"name": "a.pdf"}));
    assert_eq!(c, 201, "{v}");
    assert!(v["url"].as_str().unwrap().contains("/api/v1/uploads/ul_"));
    let (c, e) = t.json(&sales, "POST", "/api/v1/uploads", json!({"name": " "}));
    assert_eq!((c, e["error"]["code"].clone()), (422, json!("required")));
    let (c, e) = t.json(&sales, "POST", "/api/v1/uploads", json!({"name": "a.pdf", "folder": "/etc"}));
    assert_eq!((c, e["error"]["code"].clone()), (400, json!("bad_request")));
    let (c, _) = t.json("not-a-key", "POST", "/api/v1/uploads", json!({"name": "a.pdf"}));
    assert_eq!(c, 401);
    for _ in 1..keelson_core::uploadlink::MAX_OPEN {
        assert_eq!(t.json(&sales, "POST", "/api/v1/uploads", json!({"name": "a.pdf"})).0, 201);
    }
    let (c, e) = t.json(&sales, "POST", "/api/v1/uploads", json!({"name": "a.pdf"}));
    assert_eq!((c, e["error"]["code"].clone()), (429, json!("too_many_links")), "{e}");
    let (err, e) = tool(&mut t, &sales, "create_upload_link", json!({"name": "a.pdf"}));
    assert!(err && e["code"] == json!("too_many_links"), "{e}");
}
