//! Provider sign-in (OAuth + PKCE) and R2 over the Cloudflare REST API.
//! Requests are answered in process; tests never reach Cloudflare.
use crate::backup::{Provider, Scratch};
use crate::backup_r2::{Rest, REST_MAX};
use crate::signin::{self, Client, Grant, Signins};
use std::{collections::VecDeque, fs, sync::{Arc, Mutex}};

#[derive(Clone, Debug)]
struct Seen { method: String, url: String, headers: Vec<(String, String)>, body: Vec<u8> }
impl Seen {
    fn header(&self, name: &str) -> String { self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).unwrap_or_default() }
    fn form(&self) -> Vec<(String, String)> {
        String::from_utf8(self.body.clone()).unwrap().split('&').filter(|s| !s.is_empty()).map(|kv| {
            let (k, v) = kv.split_once('=').unwrap();
            (k.to_string(), decode(v))
        }).collect()
    }
}
fn decode(s: &str) -> String {
    let b = s.as_bytes(); let mut out = Vec::new(); let mut i = 0;
    while i < b.len() { if b[i] == b'%' { out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap()); i += 3 } else { out.push(b[i]); i += 1 } }
    String::from_utf8(out).unwrap()
}
struct Stub { replies: Arc<Mutex<VecDeque<(u16, String)>>>, seen: Arc<Mutex<Vec<Seen>>> }
impl Stub {
    fn new(replies: Vec<(u16, &str)>) -> Self {
        Self { replies: Arc::new(Mutex::new(replies.into_iter().map(|(s, b)| (s, b.to_string())).collect())), seen: Arc::new(Mutex::new(Vec::new())) }
    }
    fn http(&self) -> crate::backup_s3::Http {
        let (replies, seen) = (self.replies.clone(), self.seen.clone());
        crate::backup_s3::Http::stub(Arc::new(move |method, url, headers, body, timeout| {
            assert_eq!(timeout, crate::backup_s3::REQUEST_TIMEOUT);
            let (status, text) = replies.lock().unwrap().pop_front().expect("unexpected HTTP request");
            seen.lock().unwrap().push(Seen { method: method.into(), url: url.into(), headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), body: body.to_vec() });
            Ok(format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n\r\n{text}", text.len()).parse::<ureq::Response>().unwrap())
        }))
    }
    fn finish(self) -> Vec<Seen> { assert!(self.replies.lock().unwrap().is_empty(), "missing HTTP request"); self.seen.lock().unwrap().clone() }
}
fn client(secret: &str) -> Client {
    Client { provider: "cloudflare", authorize: "https://auth.test/oauth2/auth".into(), token: "https://auth.test/oauth2/token".into(),
        revoke: "https://auth.test/oauth2/revoke".into(), id: "client-1".into(), secret: secret.into(), scopes: signin::CLOUDFLARE_SCOPES.into() }
}
fn query(url: &str) -> Vec<(String, String)> {
    url.split_once('?').unwrap().1.split('&').map(|kv| { let (k, v) = kv.split_once('=').unwrap(); (k.into(), decode(v)) }).collect()
}
fn get<'a>(pairs: &'a [(String, String)], k: &str) -> Option<&'a str> { pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()) }

#[test]
fn cloudflare_client_comes_from_the_environment() {
    assert_eq!(signin::cloudflare_from(|_| None), None);
    assert_eq!(signin::cloudflare_from(|k| (k == "KEELSON_CLOUDFLARE_CLIENT_ID").then(|| "  ".into())), None);
    let c = signin::cloudflare_from(|k| match k { "KEELSON_CLOUDFLARE_CLIENT_ID" => Some(" abc ".into()), "KEELSON_CLOUDFLARE_SCOPES" => Some(" a  b ".into()), _ => None }).unwrap();
    assert_eq!((c.id.as_str(), c.secret.as_str(), c.scopes.as_str()), ("abc", "", "a b"));
    assert_eq!(c.authorize, "https://dash.cloudflare.com/oauth2/auth");
    let d = signin::cloudflare_from(|k| (k == "KEELSON_CLOUDFLARE_CLIENT_ID").then(|| "abc".into())).unwrap();
    assert_eq!(d.scopes, "account-settings.read workers-r2.write offline_access");
}
#[test]
fn the_redirect_is_this_servers_fixed_callback() {
    assert_eq!(signin::redirect_for("https://sales.example.com").unwrap(), "https://sales.example.com/connect/callback");
    assert_eq!(signin::redirect_for("http://localhost:8080/").unwrap(), "http://localhost:8080/connect/callback");
    for bad in ["", "javascript:alert(1)", "https://", "https://a.example/evil", "https://user@a.example", "https://a.example?x=1", "ftp://a.example"] {
        assert!(signin::redirect_for(bad).is_err(), "{bad}");
    }
}
#[test]
fn a_sign_in_uses_pkce_and_its_state_once() {
    let signins = Signins::default();
    let url = signins.start(&client(""), "https://app.test/connect/callback".into(), 1_000).unwrap();
    assert!(url.starts_with("https://auth.test/oauth2/auth?"));
    let q = query(&url);
    assert_eq!(get(&q, "response_type"), Some("code"));
    assert_eq!(get(&q, "client_id"), Some("client-1"));
    assert_eq!(get(&q, "redirect_uri"), Some("https://app.test/connect/callback"));
    assert_eq!(get(&q, "scope"), Some("account-settings.read workers-r2.write offline_access"));
    assert_eq!(get(&q, "code_challenge_method"), Some("S256"));
    let state = get(&q, "state").unwrap().to_string();
    let challenge = get(&q, "code_challenge").unwrap().to_string();
    assert_eq!(state.len(), 32);

    let stub = Stub::new(vec![(200, r#"{"access_token":"cfoat_access","token_type":"bearer","expires_in":3600,"refresh_token":"cfort_refresh"}"#)]);
    let (c, grant) = signins.finish(&stub.http(), &state, "the-code", 2_000).unwrap();
    assert_eq!(c.id, "client-1");
    assert_eq!(grant, Grant { access: "cfoat_access".into(), refresh: "cfort_refresh".into(), expires_ms: 2_000 + 3_600_000 });
    let req = &stub.finish()[0];
    assert_eq!((req.method.as_str(), req.url.as_str()), ("POST", "https://auth.test/oauth2/token"));
    assert_eq!(req.header("Content-Type"), "application/x-www-form-urlencoded");
    assert_eq!(req.header("Authorization"), "", "a public client sends no secret");
    let form = req.form();
    assert_eq!(get(&form, "grant_type"), Some("authorization_code"));
    assert_eq!(get(&form, "code"), Some("the-code"));
    assert_eq!(get(&form, "client_id"), Some("client-1"));
    assert_eq!(get(&form, "redirect_uri"), Some("https://app.test/connect/callback"));
    // the verifier is the one whose S256 hash was sent as the challenge
    use sha2::{Digest, Sha256};
    assert_eq!(keelson_core::push::b64url(&Sha256::digest(get(&form, "code_verifier").unwrap().as_bytes())), challenge);
    // used once
    assert!(signins.finish(&Stub::new(vec![]).http(), &state, "the-code", 3_000).is_err());
}
#[test]
fn a_sign_in_expires_and_a_failed_exchange_uses_the_state_up() {
    let signins = Signins::default();
    let state = |url: String| get(&query(&url), "state").unwrap().to_string();
    let late = state(signins.start(&client(""), "https://app.test/connect/callback".into(), 0).unwrap());
    let e = signins.finish(&Stub::new(vec![]).http(), &late, "code", 10 * 60_000 + 1).err().unwrap();
    assert_eq!(e.to_string(), "this sign-in has expired; start again");
    let refused = state(signins.start(&client(""), "https://app.test/connect/callback".into(), 0).unwrap());
    let stub = Stub::new(vec![(400, r#"{"error":"invalid_grant"}"#)]);
    assert_eq!(signins.finish(&stub.http(), &refused, "code", 1).err().unwrap().to_string(), "the provider refused the sign-in");
    assert!(signins.finish(&Stub::new(vec![]).http(), &refused, "code", 1).is_err());
    assert!(signins.finish(&Stub::new(vec![]).http(), "unknown", "code", 1).is_err());
}
#[test]
fn a_confidential_client_authenticates_with_basic() {
    let signins = Signins::default();
    let url = signins.start(&client("s3cret"), "https://app.test/connect/callback".into(), 0).unwrap();
    let state = get(&query(&url), "state").unwrap().to_string();
    let stub = Stub::new(vec![(200, r#"{"access_token":"a","refresh_token":"r"}"#)]);
    signins.finish(&stub.http(), &state, "code", 0).unwrap();
    let req = &stub.finish()[0];
    assert_eq!(req.header("Authorization"), format!("Basic {}", keelson_core::assets::base64(b"client-1:s3cret")));
    assert_eq!(get(&req.form(), "client_id"), None);
}
#[test]
fn refresh_keeps_or_rotates_the_refresh_token() {
    let old = Grant { access: "old".into(), refresh: "r1".into(), expires_ms: 0 };
    let stub = Stub::new(vec![(200, r#"{"access_token":"new","expires_in":900}"#), (200, r#"{"access_token":"newer","refresh_token":"r2","expires_in":900}"#), (401, "{}")]);
    let http = stub.http();
    let kept = signin::refresh(&http, &client(""), &old, 5).unwrap();
    assert_eq!(kept, Grant { access: "new".into(), refresh: "r1".into(), expires_ms: 5 + 900_000 });
    let rotated = signin::refresh(&http, &client(""), &kept, 5).unwrap();
    assert_eq!(rotated.refresh, "r2");
    assert_eq!(signin::refresh(&http, &client(""), &rotated, 5).err().unwrap().to_string(), "sign in again: the provider refused to renew access");
    let form = stub.finish()[0].form();
    assert_eq!(get(&form, "grant_type"), Some("refresh_token"));
    assert_eq!(get(&form, "refresh_token"), Some("r1"));
    assert!(Grant { access: "a".into(), refresh: "r".into(), expires_ms: 100_000 }.fresh(0));
    assert!(!Grant { access: "a".into(), refresh: "r".into(), expires_ms: 30_000 }.fresh(0));
}

const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
fn rest(stub: &Stub) -> Rest {
    Rest::with("http://127.0.0.1".into(), ACCOUNT.into(), "backups".into(), Box::new(|| Ok("cfoat_access".into())), stub.http()).unwrap()
}
#[test]
fn r2_rest_put_get_list_delete() {
    let base = format!("http://127.0.0.1/accounts/{ACCOUNT}/r2/buckets/backups/objects");
    let stub = Stub::new(vec![
        (200, r#"{"success":true,"errors":[],"messages":[],"result":{"key":"keelson-app-20261208-020000.kbak","size":"9"}}"#),
        (200, "encrypted"),
        (200, r#"{"success":true,"result":[{"key":"a.kbak","size":9}],"result_info":{"is_truncated":true,"cursor":"c+/="}}"#),
        (200, r#"{"success":true,"result":[{"key":"b.kbak","size":12}],"result_info":{"is_truncated":false}}"#),
        (200, r#"{"success":true,"result":{}}"#),
    ]);
    let p = rest(&stub);
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = tmp.0.join("source"); fs::write(&source, b"encrypted").unwrap();
    p.put("keelson-app-20261208-020000.kbak", &source).unwrap();
    p.get("keelson-app-20261208-020000.kbak", &tmp.0.join("download")).unwrap();
    assert_eq!(fs::read(tmp.0.join("download")).unwrap(), b"encrypted");
    assert_eq!(p.list().unwrap(), vec![("a.kbak".into(), 9), ("b.kbak".into(), 12)]);
    p.delete("a.kbak").unwrap();
    let seen = stub.finish();
    let calls: Vec<_> = seen.iter().map(|s| (s.method.as_str(), s.url.as_str())).collect();
    assert_eq!(calls, vec![
        ("PUT", format!("{base}/keelson-app-20261208-020000.kbak").as_str()),
        ("GET", format!("{base}/keelson-app-20261208-020000.kbak").as_str()),
        ("GET", format!("{base}?per_page=1000").as_str()),
        ("GET", format!("{base}?per_page=1000&cursor=c%2B%2F%3D").as_str()),
        ("DELETE", format!("{base}/a.kbak").as_str()),
    ]);
    assert!(seen.iter().all(|s| s.header("Authorization") == "Bearer cfoat_access"));
    assert_eq!(seen[0].body, b"encrypted");
    assert_eq!(seen[0].header("Content-Type"), "application/octet-stream");
}
#[test]
fn r2_rest_refuses_failures_and_oversized_uploads() {
    let stub = Stub::new(vec![(403, r#"{"success":false}"#), (200, r#"{"success":false}"#)]);
    let p = rest(&stub);
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = tmp.0.join("source"); fs::write(&source, b"x").unwrap();
    assert!(p.put("a.kbak", &source).is_err());
    assert!(p.list().is_err());
    stub.finish();
    let big = tmp.0.join("big"); fs::File::create(&big).unwrap().set_len(REST_MAX + 1).unwrap();
    let e = rest(&Stub::new(vec![])).put("big.kbak", &big).err().unwrap();
    assert!(e.to_string().contains("over 300 MB"));
    // no token, no request
    let none = Rest::with("http://127.0.0.1".into(), ACCOUNT.into(), "backups".into(), Box::new(|| Err(crate::backup_s3::error("sign in to Cloudflare again"))), Stub::new(vec![]).http()).unwrap();
    assert_eq!(none.list().err().unwrap().to_string(), "sign in to Cloudflare again");
    assert!(Rest::with("http://127.0.0.1".into(), "not-an-account".into(), "backups".into(), Box::new(|| Ok("t".into())), Stub::new(vec![]).http()).is_err());
    assert!(Rest::with("http://127.0.0.1".into(), ACCOUNT.into(), "Bad_Bucket".into(), Box::new(|| Ok("t".into())), Stub::new(vec![]).http()).is_err());
}
#[test]
fn r2_rest_check_writes_reads_and_deletes() {
    let stub = Stub::new(vec![(200, r#"{"success":true,"result":{}}"#), (200, "Keelson backup check"), (200, r#"{"success":true,"result":{}}"#)]);
    rest(&stub).check().unwrap();
    let seen = stub.finish();
    assert!(seen[0].url.contains("/objects/.keelson-check-"));
    assert_eq!(seen[0].url, seen[2].url);
}

// ---- the server's own Wrangler login

#[cfg(unix)]
fn fake_wrangler(dir: &std::path::Path, name: &str, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_str().unwrap().into()
}
#[test]
fn wrangler_answers_are_read_strictly() {
    use crate::wrangler::parse;
    let banner: &[u8] = b"Cloudflare agent skills are available for: Claude Code, Codex, Aider...\n";
    let oauth = b"{\n  \"type\": \"oauth\",\n  \"token\": \"cf-oauth\"\n}\n";
    assert_eq!(parse(&[banner, oauth].concat()).unwrap(), "cf-oauth");
    assert_eq!(parse(br#"{"type":"oauth","token":"cf-oauth"}"#).unwrap(), "cf-oauth");
    assert_eq!(parse(br#"{"type":"api_token","token":"cf-api"}"#).unwrap(), "cf-api");
    assert_eq!(parse(br#"{"type":"api_key","key":"k","email":"e"}"#).unwrap_err().to_string(), "Wrangler uses a global API key; run wrangler login or set an API token");
    for bad in [banner, &b"Not logged in"[..], br#"{"type":"oauth","token":""}"#, br#"{"type":"oauth","token":"a b"}"#, br#"{"token":"x"}"#] {
        assert_eq!(parse(bad).unwrap_err().to_string(), "run wrangler login on this server first");
    }
}
#[cfg(unix)]
#[test]
fn wrangler_is_asked_for_a_token_and_its_failures_are_plain() {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let ok = fake_wrangler(&tmp.0, "ok", r#"[ "$1 $2 $3" = "auth token --json" ] || exit 9; echo '{"type":"oauth","token":"cf-fresh"}'"#);
    let out = fake_wrangler(&tmp.0, "out", "echo 'Not logged in.' >&2; exit 1");
    assert!(crate::wrangler::available(&ok));
    assert!(!crate::wrangler::available(tmp.0.join("missing").to_str().unwrap()));
    assert!(!crate::wrangler::available("keelson-no-such-program"));
    assert_eq!(crate::wrangler::token(&ok).unwrap(), "cf-fresh");
    assert_eq!(crate::wrangler::token(&out).unwrap_err().to_string(), "run wrangler login on this server first");
    assert_eq!(crate::wrangler::token(tmp.0.join("missing").to_str().unwrap()).unwrap_err().to_string(), "Wrangler is not installed on this server");
}
#[cfg(unix)]
#[test]
fn r2_rest_uses_the_wrangler_token_and_asks_again_only_after_a_while() {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let count = tmp.0.join("count");
    let program = fake_wrangler(&tmp.0, "w", &format!(r#"echo x >> '{}'; echo '{{"type":"oauth","token":"cf-wrangler"}}'"#, count.display()));
    let stub = Stub::new(vec![(200, r#"{"success":true,"result":{}}"#), (200, r#"{"success":true,"result":{}}"#)]);
    let p = Rest::with("http://127.0.0.1".into(), ACCOUNT.into(), "backups".into(), crate::backup_server::wrangler_token(program), stub.http()).unwrap();
    p.delete("a.kbak").unwrap();
    p.delete("b.kbak").unwrap();
    let seen = stub.finish();
    assert!(seen.iter().all(|r| r.header("Authorization") == "Bearer cf-wrangler"));
    assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 1);
}
