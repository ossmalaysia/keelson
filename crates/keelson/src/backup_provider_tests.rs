use crate::backup::{detail, Provider, Scratch};
use crate::backup_s3::{upload_timeout, Credentials, Http, S3, MULTIPART, REQUEST_TIMEOUT};
use crate::backup_r2::{Cloudflare, Rest};
use std::{collections::VecDeque, fs, io, sync::{Arc, Mutex}, time::Duration};

// HTTP requests are handled in process, before the socket transport. Even an
// unexpected request fails here; tests cannot contact Cloudflare or S3.
struct Reply { method: &'static str, path: String, status: u16, body: String, headers: Vec<(&'static str, String)> }
fn reply(method: &'static str, path: &str, body: &str) -> Reply {
    Reply { method, path: path.into(), status: 200, body: body.into(), headers: Vec::new() }
}
#[derive(Clone)]
struct Request { body: Vec<u8>, authorization: String, hash: String, timeout: Duration }
struct Stub { replies: Arc<Mutex<VecDeque<Reply>>>, requests: Arc<Mutex<Vec<Request>>> }
impl Stub {
    fn new(replies: Vec<Reply>) -> Self {
        Self { replies: Arc::new(Mutex::new(replies.into())), requests: Arc::new(Mutex::new(Vec::new())) }
    }
    fn http(&self) -> crate::backup_s3::Http {
        let replies = self.replies.clone();
        let recorded = self.requests.clone();
        let check = Mutex::new(String::new());
        Http::stub(Arc::new(move |method, url, headers, body, timeout| {
            let reply = replies.lock().unwrap().pop_front().expect("unexpected HTTP request");
            assert_eq!(method, reply.method);
            let path = url.strip_prefix("http://127.0.0.1").unwrap();
            if reply.path == "<check>" {
                let mut name = check.lock().unwrap();
                if name.is_empty() { *name = path.into(); }
                assert!(path.starts_with("/backups/.keelson-check-"));
                assert_eq!(path, *name);
            } else { assert_eq!(path, reply.path); }
            let header = |name: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.to_string()).unwrap_or_default();
            let authorization = header("Authorization");
            let hash = header("x-amz-content-sha256");
            if !hash.is_empty() {
                use sha2::{Digest, Sha256};
                assert_eq!(hash, crate::backup::hex(&Sha256::digest(body)));
                let (path, query) = path.split_once('?').unwrap_or((path, ""));
                let host = header("Host"); let date = header("x-amz-date");
                let names = "host;x-amz-content-sha256;x-amz-date";
                let canonical = format!("{method}\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{hash}\nx-amz-date:{date}\n\n{names}\n{hash}");
                assert_eq!(authorization, creds().sign("auto", &date, &canonical, names));
            }
            recorded.lock().unwrap().push(Request { body: body.to_vec(), authorization, hash, timeout });
            let mut raw = format!("HTTP/1.1 {} Test\r\n", reply.status);
            for (name, value) in reply.headers { raw.push_str(&format!("{name}: {value}\r\n")); }
            raw.push_str(&format!("Content-Length: {}\r\n\r\n{}", reply.body.len(), reply.body));
            Ok(raw.parse::<ureq::Response>().unwrap())
        }))
    }
    fn s3(&self) -> S3 { S3::new("http://127.0.0.1".into(), "auto".into(), "backups".into(), creds(), true).unwrap().with_http(self.http()) }
    fn cf(&self) -> Cloudflare { Cloudflare::stub("http://127.0.0.1".into(), "private-token".into(), self.http()) }
    fn rest(&self) -> Rest { rest(self.http()) }
    fn finish(self) -> Vec<Request> { assert!(self.replies.lock().unwrap().is_empty(), "missing HTTP request"); self.requests.lock().unwrap().clone() }
}
fn creds() -> Credentials { Credentials { access: "test-access".into(), secret: "private-secret".into() } }
fn rest(http: Http) -> Rest {
    Rest::with("http://127.0.0.1".into(), ACCOUNT.into(), "backups".into(), Box::new(|| Ok("private-token".into())), http).unwrap()
}

#[test]
fn backup_upload_timeout_scales_and_is_capped() {
    for (size, secs) in [(0, 120), (60 * 256 * 1024, 120), (61 * 256 * 1024, 121), (98_600_000, 436),
        (1739 * 256 * 1024, 1799), (1740 * 256 * 1024, 1800), (u64::MAX, 1800)] {
        assert_eq!(upload_timeout(size), Duration::from_secs(secs));
    }
    let path = format!("/accounts/{ACCOUNT}/r2/buckets/backups/objects/archive");
    let stub = Stub::new(vec![reply("PUT", &path, r#"{"success":true,"result":{"key":"archive"}}"#)]);
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = tmp.0.join("source");
    let size = 16 * 1024 * 1024;
    fs::File::create(&source).unwrap().set_len(size).unwrap();
    stub.rest().put("archive", &source).unwrap();
    assert_eq!(stub.finish()[0].timeout, upload_timeout(size));
}

#[test]
fn backup_rest_details_keep_status_and_redact_credentials() {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = tmp.0.join("source");
    fs::write(&source, b"encrypted").unwrap();
    for (status, status_error) in [(503, false), (503, true), (200, false)] {
        let p = rest(Http::stub(Arc::new(move |method, _, headers, _, _| {
            assert_eq!(method, "PUT");
            let text = format!("Unavailable\r\n\t {} https://host.test/private private-token abcdefghijklmnopqrstuvwxyz0123456789 {}",
                headers[0].1, "é".repeat(200));
            let body = serde_json::json!({"success":false,"errors":[{"code":10001,"message":text}]}).to_string();
            let response = ureq::Response::new(status, "Test", &body)?;
            if status_error { Err(response.into()) } else { Ok(response) }
        })));
        let err = p.put("archive", &source).unwrap_err();
        assert_eq!(err.to_string(), "Cloudflare request failed");
        let diagnostic = detail(&err).unwrap();
        assert!(diagnostic.starts_with(&format!("upload: HTTP {status}: 10001 Unavailable ")));
        for secret in ["\r", "\n", "\t", "Bearer ", "private-token", "host.test", "abcdefghijklmnopqrstuvwxyz"] {
            assert!(!diagnostic.contains(secret), "{diagnostic}");
        }
        assert_eq!(diagnostic.chars().count(), 200);
    }
}

#[test]
fn backup_s3_status_and_rest_transport_or_read_errors_have_details() {
    let mut rejected = reply("GET", "/backups/?list-type=2",
        "<Error><Code>SlowDown</Code><Message>Try again &amp; remove test-access private-secret</Message></Error>");
    rejected.status = 503;
    let stub = Stub::new(vec![rejected]);
    let err = stub.s3().list().unwrap_err();
    assert_eq!(err.to_string(), "S3 request failed; check endpoint, credentials and bucket permissions");
    assert_eq!(detail(&err), Some("list: HTTP 503: SlowDown Try again & remove [redacted] [redacted]"));
    assert_eq!(stub.finish()[0].timeout, REQUEST_TIMEOUT);

    let p = rest(Http::stub(Arc::new(|_, _, _, _, _| Err(io::Error::new(io::ErrorKind::TimedOut, "https://secret.test/private-token").into()))));
    let err = p.list().unwrap_err();
    assert_eq!(err.to_string(), "Cloudflare request failed");
    let diagnostic = detail(&err).unwrap();
    assert!(diagnostic.starts_with("list: timeout after ") && diagnostic.ends_with(" s (limit 120 s)"));
    assert!(!diagnostic.contains("secret.test"));

    let p = rest(Http::stub(Arc::new(|_, _, _, _, _| "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nnot-a-chunk\r\n".parse())));
    let err = p.list().unwrap_err();
    assert_eq!(err.to_string(), "cannot read provider response");
    let diagnostic = detail(&err).unwrap();
    assert!(diagnostic.starts_with("list: HTTP 200: read failed after ") && diagnostic.ends_with(" s (limit 120 s)"));
}

#[test]
fn backup_sigv4_aws_s3_vectors() {
    // AWS S3 documentation: GET bucket lifecycle and ListObjects examples,
    // 2013-05-24, with the published example credentials.
    let c = Credentials { access: "AKIAIOSFODNN7EXAMPLE".into(), secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into() };
    let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let headers = "host;x-amz-content-sha256;x-amz-date";
    for (query, expected) in [
        ("lifecycle=", "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"),
        ("max-keys=2&prefix=J", "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"),
    ] {
        let canonical = format!("GET\n/\n{query}\nhost:examplebucket.s3.amazonaws.com\nx-amz-content-sha256:{empty}\nx-amz-date:20130524T000000Z\n\n{headers}\n{empty}");
        let auth = c.sign("us-east-1", "20130524T000000Z", &canonical, headers);
        assert!(auth.ends_with(expected), "{auth}");
    }
}
#[test]
fn backup_s3_addressing_encoding_and_invalid_settings() {
    let p = S3::new("https://s3.example.com".into(), "us-east-1".into(), "backups".into(), creds(), false).unwrap();
    let (url, host, path, query) = p.target("folder/a +%é", &[("z", "/+="), ("a", " ")]).unwrap();
    assert_eq!(host, "backups.s3.example.com");
    assert_eq!(path, "/folder/a%20%2B%25%C3%A9");
    assert_eq!(query, "a=%20&z=%2F%2B%3D");
    assert_eq!(url, format!("https://{host}{path}?{query}"));
    assert!(p.target("a/../b", &[]).is_err());
    for endpoint in ["https://secret@example.com", "https://example.com/path", "https://example.com?secret", "file:///tmp/a"] {
        let e = S3::new(endpoint.into(), "auto".into(), "backups".into(), creds(), true).err().unwrap();
        assert!(!e.to_string().contains("secret"));
    }
}
#[test]
fn backup_s3_put_get_delete_and_paginated_list() {
    let stub = Stub::new(vec![
        reply("PUT", "/backups/a%20%2B.kbak", ""),
        reply("GET", "/backups/a%20%2B.kbak", "encrypted"),
        reply("GET", "/backups/?list-type=2", "<?xml version=\"1.0\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Contents><Key>a &amp; b.kbak</Key><Size>9</Size></Contents><IsTruncated>true</IsTruncated><NextContinuationToken>a+/=</NextContinuationToken></ListBucketResult>"),
        reply("GET", "/backups/?continuation-token=a%2B%2F%3D&list-type=2", "<ListBucketResult><Contents><Key>z.kbak</Key><Size>12</Size></Contents><IsTruncated>false</IsTruncated></ListBucketResult>"),
        reply("DELETE", "/backups/a%20%2B.kbak", ""),
    ]);
    let p = stub.s3();
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = tmp.0.join("source"); fs::write(&source, b"encrypted").unwrap();
    p.put("a +.kbak", &source).unwrap();
    p.get("a +.kbak", &tmp.0.join("download")).unwrap();
    assert_eq!(fs::read(tmp.0.join("download")).unwrap(), b"encrypted");
    assert_eq!(p.list().unwrap(), vec![("a & b.kbak".into(), 9), ("z.kbak".into(), 12)]);
    p.delete("a +.kbak").unwrap();
    for req in stub.finish() {
        use sha2::{Digest, Sha256};
        assert_eq!(req.hash, crate::backup::hex(&Sha256::digest(&req.body)));
        assert!(req.authorization.starts_with("AWS4-HMAC-SHA256 Credential=test-access/"));
        assert!(!req.authorization.contains("private-secret"));
        assert_eq!(req.timeout, REQUEST_TIMEOUT);
    }
}
#[test]
fn backup_s3_multipart_upload_and_completion() {
    let mut replies = vec![reply("POST", "/backups/large?uploads=", "<InitiateMultipartUploadResult><UploadId>a+/=</UploadId></InitiateMultipartUploadResult>")];
    for part in 1..=9 {
        let mut r = reply("PUT", &format!("/backups/large?partNumber={part}&uploadId=a%2B%2F%3D"), "");
        r.headers.push(("ETag", format!("\"part-{part}\""))); replies.push(r);
    }
    replies.push(reply("POST", "/backups/large?uploadId=a%2B%2F%3D", "<CompleteMultipartUploadResult><ETag>done</ETag></CompleteMultipartUploadResult>"));
    let stub = Stub::new(replies);
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = tmp.0.join("large"); fs::File::create(&source).unwrap().set_len(MULTIPART + 1).unwrap();
    stub.s3().put("large", &source).unwrap();
    let reqs = stub.finish();
    assert_eq!(reqs[0].timeout, REQUEST_TIMEOUT);
    for req in &reqs[1..=9] { assert_eq!(req.timeout, upload_timeout(req.body.len() as u64)); }
    assert_eq!(reqs[10].timeout, upload_timeout(MULTIPART + 1));
    assert_eq!(reqs[1].body.len(), 8 * 1024 * 1024);
    assert_eq!(reqs[9].body.len(), 1);
    let complete = String::from_utf8(reqs[10].body.clone()).unwrap();
    assert!(complete.contains("<PartNumber>9</PartNumber><ETag>&quot;part-9&quot;</ETag>"));
}
#[test]
fn backup_s3_multipart_aborts_part_and_embedded_completion_errors() {
    for completion in [false, true] {
        let mut replies = vec![reply("POST", "/backups/large?uploads=", "<InitiateMultipartUploadResult><UploadId>id</UploadId></InitiateMultipartUploadResult>")];
        for part in 1..=if completion { 9 } else { 1 } {
            let mut r = reply("PUT", &format!("/backups/large?partNumber={part}&uploadId=id"), "<Error><Code>AccessDenied</Code></Error>");
            if completion { r.headers.push(("ETag", "\"etag\"".into())); } else { r.status = 403; }
            replies.push(r);
        }
        if completion { replies.push(reply("POST", "/backups/large?uploadId=id", "<Error><Message>private-secret</Message></Error>")); }
        let mut abort = reply("DELETE", "/backups/large?uploadId=id", "<Error><Code>AbortFailed</Code></Error>");
        if !completion { abort.status = 500; }
        replies.push(abort);
        let stub = Stub::new(replies);
        let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
        let source = tmp.0.join("large"); fs::File::create(&source).unwrap().set_len(MULTIPART + 1).unwrap();
        let err = stub.s3().put("large", &source).unwrap_err();
        let expected = if completion { "complete multipart upload: HTTP 200: [redacted]" } else { "upload part: HTTP 403: AccessDenied" };
        assert_eq!(detail(&err), Some(expected));
        assert!(!err.to_string().contains("private-secret"));
        assert_eq!(stub.finish().last().unwrap().timeout, REQUEST_TIMEOUT);
    }
}
#[test]
fn backup_s3_exact_threshold_uses_single_put() {
    let stub = Stub::new(vec![reply("PUT", "/backups/large", "")]);
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = tmp.0.join("large"); fs::File::create(&source).unwrap().set_len(MULTIPART).unwrap();
    stub.s3().put("large", &source).unwrap();
    let requests = stub.finish();
    assert_eq!(requests[0].body.len() as u64, MULTIPART);
    assert_eq!(requests[0].timeout, upload_timeout(MULTIPART));
}
#[test]
fn backup_s3_check_cleans_up_after_read_failure() {
    for fail_read in [false, true] {
        let mut read = reply("GET", "<check>", "Keelson backup check");
        if fail_read { read.status = 403; }
        let stub = Stub::new(vec![reply("PUT", "<check>", ""), read, reply("DELETE", "<check>", "")]);
        assert_eq!(stub.s3().check().is_err(), fail_read);
        assert_eq!(stub.finish()[0].body, b"Keelson backup check");
    }
}
#[test]
fn backup_s3_rejects_redirects_and_malformed_xml_without_secrets() {
    for (status, body) in [(403, "private-secret"), (200, "<Error>private-secret</Error>"), (200, "<!DOCTYPE x [<!ENTITY x SYSTEM 'file:///secret'>]><ListBucketResult/>"), (200, "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>"), (302, "private-secret")] {
        let mut r = reply("GET", "/backups/?list-type=2", body); r.status = status;
        // A redirect must never be followed, even to a public address.
        r.headers.push(("Location", "http://127.0.0.1:1/private-secret".into()));
        let stub = Stub::new(vec![r]);
        let err = stub.s3().list().unwrap_err().to_string();
        assert!(!err.contains("private-secret")); assert!(!err.contains("127.0.0.1")); stub.finish();
    }
}
const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
#[test]
fn backup_r2_verify_accounts_buckets_create_and_derivation() {
    let mut accounts = Vec::new();
    for i in 0..50 { accounts.push(serde_json::json!({"id": format!("{i:032x}"), "name": format!("Account {i}")})); }
    let stub = Stub::new(vec![
        reply("GET", "/user/tokens/verify", r#"{"success":true,"result":{"id":"token-id","status":"active"}}"#),
        reply("GET", "/accounts?per_page=50&page=1", &serde_json::json!({"success":true,"result":accounts}).to_string()),
        reply("GET", "/accounts?per_page=50&page=2", r#"{"success":true,"result":[]}"#),
        reply("GET", &format!("/accounts/{ACCOUNT}/r2/buckets?per_page=1000"), r#"{"success":true,"result":{"buckets":[{"name":"first"}]},"result_info":{"cursor":"a+/="}}"#),
        reply("GET", &format!("/accounts/{ACCOUNT}/r2/buckets?per_page=1000&cursor=a%2B%2F%3D"), r#"{"success":true,"result":{"buckets":[{"name":"last"}]},"result_info":{}}"#),
        reply("POST", &format!("/accounts/{ACCOUNT}/r2/buckets"), r#"{"success":true,"result":{"name":"new-bucket"}}"#),
        reply("GET", "/user/tokens/verify", r#"{"success":true,"result":{"id":"token-id","status":"active"}}"#),
    ]);
    let cf = stub.cf();
    assert_eq!(cf.verify().unwrap(), "token-id");
    assert_eq!(cf.accounts().unwrap().len(), 50);
    assert_eq!(cf.buckets(ACCOUNT).unwrap(), vec!["first", "last"]);
    cf.create_bucket(ACCOUNT, "new-bucket").unwrap();
    let p = cf.provider(ACCOUNT, "new-bucket".into()).unwrap();
    assert_eq!(p.target("archive", &[]).unwrap().0, format!("https://{ACCOUNT}.r2.cloudflarestorage.com/new-bucket/archive"));
    let requests = stub.finish();
    assert!(requests.iter().all(|r| r.authorization == "Bearer private-token"));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&requests[5].body).unwrap(), serde_json::json!({"name":"new-bucket"}));
    let c = crate::backup_r2::credentials("token-id", "abc");
    assert_eq!(c.access, "token-id");
    assert_eq!(c.secret, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    let url = crate::backup_r2::token_url();
    assert!(url.starts_with("https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys="));
    assert!(url.contains("workers_r2%22%2C%22type%22%3A%22edit"));
    assert!(url.contains("account_settings"));
}
#[test]
fn backup_r2_refuses_inactive_failed_malformed_and_redirect_responses() {
    for (status, body) in [(200, r#"{"success":true,"result":{"status":"expired","id":"private-token"}}"#), (200, r#"{"success":false,"errors":[{"message":"private-token"}]}"#), (200, "private-token"), (401, "private-token"), (302, "private-token")] {
        let mut r = reply("GET", "/user/tokens/verify", body); r.status = status;
        r.headers.push(("Location", "http://127.0.0.1:1/private-token".into()));
        let stub = Stub::new(vec![r]);
        let err = stub.cf().verify().unwrap_err().to_string();
        assert!(!err.contains("private-token")); stub.finish();
    }
}

#[test]
fn backup_provider_tests_cannot_open_network_connections() {
    let p = S3::new("http://127.0.0.1:1".into(), "auto".into(), "backups".into(), creds(), true).unwrap();
    assert!(p.list().is_err());
    assert!(Cloudflare::new("private-token".into()).verify().is_err());
}
#[test]
fn backup_providers_refuse_repeated_pagination_tokens() {
    let body = "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>same</NextContinuationToken></ListBucketResult>";
    let stub = Stub::new(vec![reply("GET", "/backups/?list-type=2", body), reply("GET", "/backups/?continuation-token=same&list-type=2", body)]);
    assert!(stub.s3().list().is_err()); stub.finish();
    let body = r#"{"success":true,"result":{"buckets":[]},"result_info":{"cursor":"same"}}"#;
    let stub = Stub::new(vec![reply("GET", &format!("/accounts/{ACCOUNT}/r2/buckets?per_page=1000"), body),
        reply("GET", &format!("/accounts/{ACCOUNT}/r2/buckets?per_page=1000&cursor=same"), body)]);
    assert!(stub.cf().buckets(ACCOUNT).is_err()); stub.finish();
}
#[test]
fn backup_s3_missing_etag_aborts_and_reports_abort_failure() {
    let mut abort = reply("DELETE", "/backups/large?uploadId=id", "private-secret"); abort.status = 403;
    let stub = Stub::new(vec![reply("POST", "/backups/large?uploads=", "<InitiateMultipartUploadResult><UploadId>id</UploadId></InitiateMultipartUploadResult>"),
        reply("PUT", "/backups/large?partNumber=1&uploadId=id", ""), abort]);
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = tmp.0.join("large"); fs::File::create(&source).unwrap().set_len(MULTIPART + 1).unwrap();
    let err = stub.s3().put("large", &source).unwrap_err().to_string();
    assert!(err.contains("could not be aborted")); assert!(!err.contains("private-secret")); stub.finish();
}
#[test]
fn backup_r2_invalid_account_bucket_and_cli_token_url() {
    let stub = Stub::new(vec![]);
    assert!(stub.cf().buckets("../private-token").is_err());
    assert!(stub.cf().create_bucket(ACCOUNT, "invalid/bucket").is_err());
    assert!(stub.cf().provider("invalid", "bucket".into()).is_err());
    stub.finish();
    crate::backup_cli::run(&["r2".into(), "token-url".into()], false).unwrap();
}
