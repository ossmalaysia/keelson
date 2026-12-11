//! Send and lookup against the local Graph stub.
use super::{json_mail, reply_mime, SENT_PROPERTY_ID, SEND_SCOPE};
use crate::backup::Scratch;
use crate::connector_m365::{self as m365, GErr, MailPuller, BASE_SCOPES, NAME, SIGN_IN_UNREACHABLE};
use crate::connector_m365_tests::{stub, Seen, Stub, CONTRACT, MAILBOX};
use crate::connector_server::Manager;
use keelson_core::assets::{base64, unbase64};
use keelson_core::connectors::service::Host;
use keelson_core::connectors::sending::{Attachment, Lookup, Message, Recipients, Reply, SendOutcome, Sender, TAG_HEADER};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::Duration;

const OUT: &str = "OutgoingMail";
const OWN: &str = "owner@example.test";
const GROUP: &str = "group@example.test";
const TAG: &str = "send-attempt";
const SINCE: &str = "2026-12-05T01:00:00Z";
const SENT: &str = "2026-12-05T01:02:00Z";

const OUTGOING: &str = r#"
  OutgoingMail:
    send:
      connector: microsoft365.mail
      on: queue
      results: { sent: Sent, failed: Failed, unknown: Unknown }
      recipients: { entity: Recipient, address: email, kind: kind }
    fields:
      stage: { type: enum, values: [Draft, Sending, Sent, Failed, Unknown], default: Draft }
      mailbox: { type: email, to: from }
      subject: { type: text, to: subject }
      body: { type: text, to: text }
      original: { type: ref, entity: Mail, to: reply_to }
    lifecycle:
      field: stage
      initial: Draft
      lock_states: [Sending]
      transitions:
        - { name: queue, from: [Draft, Failed], to: Sending }
        - { name: sent, from: [Sending], to: Sent, roles: [connector] }
        - { name: failed, from: [Sending], to: Failed, roles: [connector] }
        - { name: unknown, from: [Sending], to: Unknown, roles: [connector] }
        - { name: recovered_sent, from: [Unknown], to: Sent, roles: [connector] }
        - { name: recovered_failed, from: [Unknown], to: Failed, roles: [connector] }
  Recipient:
    fields:
      mail: { type: ref, entity: OutgoingMail, required: true, part_of: true }
      email: { type: email }
      kind: { type: enum, values: [TO, CC] }
"#;

fn settings(s: &Stub) -> Value {
    s.signin_settings(json!([{"address": MAILBOX, "kind": "user"}, {"address": GROUP, "kind": "group", "group_id": "group-1"}]))
}

fn token(refresh: &str, send: bool) -> Value {
    let scopes = if send { format!("{} {}", BASE_SCOPES, SEND_SCOPE) } else { BASE_SCOPES.into() };
    json!({"refresh_token": refresh, "scopes": scopes, "account": {"name": "Owner", "address": OWN}})
}

fn sender(s: &Stub) -> MailPuller {
    MailPuller::with_settings(settings(s)).with_token(token("out-refresh", true))
}

fn write_settings(dir: &Path, entity: &str, value: &Value) {
    crate::remote_access::ensure_dir(&dir.join("connectors")).unwrap();
    crate::remote_access::write_private(&m365::settings_path(dir, entity), &value.to_string()).unwrap();
}

fn message() -> Message {
    Message {
        tag: TAG.into(), from: MAILBOX.into(), from_name: Some("Shared".into()),
        recipients: Recipients { to: vec!["one@example.test".into(), "two@example.test".into()], cc: vec!["copy@example.test".into()] },
        subject: "Estimate".into(), text: "Here is the estimate.".into(), html: "<p>Here is the estimate.</p>".into(),
        reply_to: None, attachments: vec![Attachment { name: "Estimate.pdf".into(), mime: "application/pdf".into(), bytes: b"%PDF-made-up".to_vec(), url: None, from: "Attach quotation".into() }],
    }
}

fn reply(id: Option<&str>, provider_id: Option<&str>) -> Reply {
    Reply {
        entity: "Mail".into(), record: "keelson-record".into(), connector: NAME.into(),
        internet_message_id: id.map(String::from), provider_id: provider_id.map(String::from),
    }
}

fn send(p: &MailPuller, m: &Message) -> SendOutcome {
    p.send(OUT, &Map::new(), m)
}

fn posts(s: &Stub) -> Vec<Seen> {
    s.seen().into_iter().filter(|r| r.url.ends_with("/sendMail")).collect()
}

fn sent(result: SendOutcome) {
    match result {
        SendOutcome::Sent { sent_at, message_id } => {
            assert!(keelson_expr::normalize_datetime(&sent_at).is_some());
            assert!(message_id.is_empty());
        }
        other => panic!("expected Sent, got {:?}", other),
    }
}

#[test]
fn mail_payloads_preserve_bodies_and_keep_newlines_out_of_headers() {
    let mut m = message();
    m.text.push_str("\n\n________________________________\nFrom: Dana\n\nOriginal question");
    m.html.push_str("<div><hr><b>From:</b> Dana<br><br>Original question</div>");
    let json = json_mail(&m, &m.subject);
    assert_eq!(json["message"]["body"]["content"], m.html);
    assert_eq!(json["message"]["singleValueExtendedProperties"][0]["id"], SENT_PROPERTY_ID);
    m.subject = "Estimate —\r\nBcc: extra@example.test".into();
    m.attachments[0].name = "估价.pdf\r\nX-Injection: yes".into();
    let parent = "<parent@example.test>";
    let mime = reply_mime(&m, &m.subject, parent, &[parent.into()]);
    assert!(mime.contains("Subject: =?UTF-8?B?"));
    assert!(mime.contains("filename*=UTF-8''%E4%BC%B0%E4%BB%B7.pdf"));
    for (kind, expected) in [("plain", &m.text), ("html", &m.html)] {
        let header = format!("Content-Type: text/{kind}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
        let (_, body) = mime.split_once(&header).unwrap();
        let (encoded, _) = body.split_once("\r\n--keelson-body").unwrap();
        assert_eq!(unbase64(&encoded.replace("\r\n", "")).unwrap(), expected.as_bytes());
    }
    assert!(!mime.contains("\r\nBcc:") && !mime.contains("\r\nX-Injection:"));
}

#[test]
fn new_mail_sends_json_and_saves_both_tags() {
    let s = stub();
    sent(send(&sender(&s), &message()));
    let requests = posts(&s);
    assert_eq!(requests.len(), 1);
    let r = &requests[0];
    assert_eq!(r.method, "POST");
    assert_eq!(r.url, "/v1.0/users/shared%40example.test/sendMail");
    assert_eq!(r.header("Content-Type"), Some("application/json"));
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v, json!({
        "message": {
            "from": {"emailAddress": {"address": MAILBOX, "name": "Shared"}},
            "subject": "Estimate", "body": {"contentType": "HTML", "content": "<p>Here is the estimate.</p>"},
            "toRecipients": [{"emailAddress": {"address": "one@example.test"}}, {"emailAddress": {"address": "two@example.test"}}],
            "ccRecipients": [{"emailAddress": {"address": "copy@example.test"}}],
            "attachments": [{"@odata.type": "#microsoft.graph.fileAttachment", "name": "Estimate.pdf",
                "contentType": "application/pdf", "contentBytes": base64(b"%PDF-made-up")}],
            "internetMessageHeaders": [{"name": TAG_HEADER, "value": TAG}],
            "singleValueExtendedProperties": [{"id": SENT_PROPERTY_ID, "value": TAG}],
        },
        "saveToSentItems": true,
    }));
    let mut plain = message();
    plain.html.clear();
    sent(send(&sender(&s), &plain));
    let v: Value = serde_json::from_str(&posts(&s)[1].body).unwrap();
    assert_eq!(v["message"]["body"], json!({"contentType": "Text", "content": plain.text}));
}

#[test]
fn mime_reply_reads_headers_with_the_reading_sign_in() {
    let s = stub();
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    let mut reader = settings(&s);
    // A mailbox saved before the list kept bare provider ids.
    reader.as_object_mut().unwrap().remove("mailboxes");
    reader["mailbox"] = json!(MAILBOX);
    write_settings(&dir.0, "Mail", &reader);
    write_settings(&dir.0, OUT, &settings(&s));
    let p = MailPuller::from_dir(dir.0.clone());
    p.save_sign_in("Mail", &token("read-refresh", false)).unwrap();
    p.save_sign_in(OUT, &token("out-refresh", true)).unwrap();
    s.message("original", "inbox", "Estimate");
    s.w().messages.get_mut("original").unwrap()["internetMessageHeaders"] = json!([
        {"name": "References", "value": "<root@example.test>\r\n <earlier@example.test>"},
    ]);

    let mut m = message();
    m.reply_to = Some(reply(None, Some("original")));
    sent(send(&p, &m));

    assert_eq!(s.w().refresh_seen, ["read-refresh", "out-refresh"]);
    let original = s.seen().into_iter().find(|r| r.url.contains("/messages/original?")).unwrap();
    assert_eq!(original.header("Authorization"), Some("Bearer sat-1"));
    let requests = posts(&s);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header("Authorization"), Some("Bearer sat-2"));
    assert_eq!(requests[0].header("Content-Type"), Some("text/plain"));
    let mime = String::from_utf8(unbase64(&requests[0].body).unwrap()).unwrap();
    for part in [
        "From: shared@example.test", "To: one@example.test,\r\n two@example.test", "Cc: copy@example.test",
        "Subject: RE: Estimate", "In-Reply-To: <original@example.test>",
        "References: <root@example.test>\r\n <earlier@example.test>\r\n <original@example.test>",
        "X-Keelson-Send: send-attempt", "multipart/mixed", "multipart/alternative", "text/plain", "text/html",
        "Content-Type: application/pdf; name=\"Estimate.pdf\"", "filename=\"Estimate.pdf\"",
        &base64(b"%PDF-made-up"), &base64(m.text.as_bytes()), &base64(m.html.as_bytes()),
    ] {
        assert!(mime.contains(part), "missing {} in {}", part, mime);
    }
}

#[test]
fn big_mime_reply_and_group_reply_go_as_new_mail() {
    let s = stub();
    let p = sender(&s);
    let mut big = message();
    big.attachments[0].bytes.resize(5 * 1024 * 1024 / 2, b'a');
    big.reply_to = Some(reply(Some("<original@example.test>"), None));
    sent(send(&p, &big));
    let mut group = message();
    group.reply_to = Some(reply(None, Some("group@example.test|thread|post")));
    sent(send(&p, &group));
    let requests = posts(&s);
    assert_eq!(requests.len(), 2);
    for r in &requests {
        assert_eq!(r.header("Content-Type"), Some("application/json"));
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(v["message"]["subject"], "RE: Estimate");
        assert_eq!(v["message"]["internetMessageHeaders"], json!([{"name": TAG_HEADER, "value": TAG}]));
    }
    let v: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(unbase64(v["message"]["attachments"][0]["contentBytes"].as_str().unwrap()).unwrap(), big.attachments[0].bytes);
    assert!(!s.seen().iter().any(|r| r.url.contains("/groups/")));
}

#[test]
fn oversize_attachment_fails_before_any_request() {
    let p = MailPuller::with_settings(json!({}));
    let mut m = message();
    m.reply_to = Some(reply(Some("<original@example.test>"), Some("shared@example.test|original")));
    m.attachments[0].bytes.resize(3 * 1024 * 1024 + 1, 0);
    match send(&p, &m) {
        SendOutcome::Failed { error, code: None, retry_after: None } => assert_eq!(error, "The attachment Estimate.pdf is larger than 3 MB"),
        other => panic!("expected size failure, got {:?}", other),
    }
}

#[test]
fn graph_refusals_have_plain_errors_and_only_temporary_ones_retry() {
    for (status, code, words, retry, expected, error) in [
        (401, "InvalidAuthenticationToken", "rejected", None, "401", "Sign in again to allow sending"),
        (403, "ErrorSendAsDenied", "denied", None, "403", "The signed-in account has no Send As right on shared@example.test"),
        (403, "ErrorAccessDenied", "SendAs is missing", None, "403", "The signed-in account has no Send As right on shared@example.test"),
        (403, "ErrorGroupIsUsedInNonGroupURI", "", None, "403", "Microsoft 365 group mailboxes cannot send email"),
        (400, "ErrorInvalidRequest", "Invalid sender sat-1 / out-refresh / rt-2", None, "400", "Invalid sender (hidden) / (hidden) / (hidden)"),
        (429, "TooManyRequests", "", Some("35"), "429", "Microsoft 365 is limiting how fast email can be sent"),
        (503, "ErrorServerBusy", "", None, "503", "Microsoft 365 is temporarily unavailable"),
    ] {
        let s = stub();
        s.w().send_answers.push_back((status, retry.map(String::from), json!({"error": {"code": code, "message": words}})));
        match send(&sender(&s), &message()) {
            SendOutcome::Failed { error: actual, code, retry_after } => {
                assert_eq!(actual, error);
                assert_eq!(code.as_deref(), Some(expected));
                assert_eq!(retry_after, retry.map(|r| Duration::from_secs(r.parse().unwrap())));
            }
            other => panic!("expected {} failure, got {:?}", status, other),
        }
        assert_eq!(posts(&s).len(), 1);
    }
}

#[test]
fn timeout_and_other_server_errors_leave_the_send_unknown() {
    let s = stub();
    let mut p = sender(&s);
    p.poster = ureq::AgentBuilder::new().redirects(0).timeout(Duration::from_millis(200)).build();
    s.w().send_delay = Duration::from_millis(450);
    assert!(matches!(send(&p, &message()), SendOutcome::Unknown { error } if error.contains("Checking Sent Items")));
    assert_eq!(posts(&s).len(), 1);

    let s = stub();
    s.w().send_answers.push_back((500, None, json!({"error": {"message": "sat-1"}})));
    assert!(matches!(send(&sender(&s), &message()), SendOutcome::Unknown { error } if error.contains("500") && !error.contains("sat-1")));
    assert_eq!(posts(&s).len(), 1);

    // a gateway timeout may come after Microsoft took the mail: looked up, never retried blindly
    let s = stub();
    s.w().send_answers.push_back((504, Some("8".into()), json!({"error": {"code": "Timeout"}})));
    assert!(matches!(send(&sender(&s), &message()), SendOutcome::Unknown { error } if error.contains("504")));
    assert_eq!(posts(&s).len(), 1);
}

fn lookup(p: &MailPuller) -> Lookup {
    p.lookup(OUT, &Map::new(), MAILBOX, TAG, SINCE)
}

#[test]
fn lookup_matches_the_property_or_header_and_returns_the_internet_id() {
    let s = stub();
    for marker in [
        json!({"singleValueExtendedProperties": [{"id": SENT_PROPERTY_ID.to_lowercase(), "value": TAG}]}),
        json!({"internetMessageHeaders": [{"name": TAG_HEADER.to_lowercase(), "value": TAG}]}),
    ] {
        let mut item = json!({"id": "graph-id", "internetMessageId": "<sent@example.test>", "sentDateTime": SENT});
        item.as_object_mut().unwrap().extend(marker.as_object().unwrap().clone());
        s.page("found", vec![item], None, None);
        s.w().pages.insert("lookup:initial".into(), json!({"value": [], "@odata.nextLink": s.link("found").0}));
        assert!(matches!(lookup(&sender(&s)), Lookup::Found { sent_at, message_id } if sent_at == SENT && message_id == "<sent@example.test>"));
    }
    let initial = s.seen().into_iter().find(|r| r.url.contains("/SentItems/messages?")).unwrap();
    let url = keelson_core::path_decode(&initial.url);
    assert!(url.contains(&format!("$filter=sentDateTime ge {}", SINCE)), "{}", url);
    assert!(url.contains("$select=id,sentDateTime,internetMessageId,internetMessageHeaders"));
    assert!(url.contains(&format!("$expand=singleValueExtendedProperties($filter=id eq '{}')", SENT_PROPERTY_ID)));
    assert!(url.contains("$top=50"));
}

#[test]
fn lookup_distinguishes_complete_from_failed_or_unread_pages() {
    let s = stub();
    let p = sender(&s);
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: false }));
    s.w().pages.insert("lookup:initial".into(), json!({"value": []}));
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: true }));

    s.w().pages.insert("lookup:initial".into(), json!({"value": [], "@odata.nextLink": s.link("missing").0}));
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: false }));
    s.w().pages.insert("lookup:initial".into(), json!({"value": [], "@odata.nextLink": s.link("1").0}));
    for (page, next) in [("1", "2"), ("2", "3"), ("3", "4"), ("4", "5")] {
        s.page(page, vec![], Some(next), None);
    }
    s.page("5", vec![], None, None);
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: false }));
    assert!(!s.seen().iter().any(|r| r.url == s.link("5").1));
    s.page("4", vec![], None, None);
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: true }));
}

#[test]
fn ready_requires_the_scope_in_the_saved_sign_in() {
    let p = MailPuller::with_settings(json!({"auth": "signin"})).with_token(token("read-refresh", false));
    assert_eq!(p.ready(OUT, &Map::new()).unwrap_err(), "Sign in again to allow sending");
}

fn manager(dir: &Path, mail: MailPuller) -> (Manager, keelson_core::App) {
    let path = dir.join("contract.yaml");
    std::fs::write(&path, format!("{}{}", CONTRACT, OUTGOING)).unwrap();
    let db = dir.join("keelson.db");
    let (path, db) = (path.to_str().unwrap(), db.to_str().unwrap());
    let app = crate::open_app(path, db).unwrap();
    (Manager::with_puller(path, db, mail), app)
}

const HOUR: u64 = 3_600_000;
const AT: u64 = 1_797_000_000_000;

fn send_only(s: &Stub) -> (Scratch, Manager, keelson_core::App) {
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    write_settings(&dir.0, OUT, &json!({
        "auth": "signin", "signin_client_id": "client-made-up", "login_url": s.base,
        "graph_url": format!("{}/v1.0", s.base), "send_from": [OWN],
    }));
    let path = dir.0.join("contract.yaml");
    std::fs::write(&path, format!("{}{}", CONTRACT, OUTGOING)).unwrap();
    let db = dir.0.join("keelson.db");
    let (path, db) = (path.to_str().unwrap(), db.to_str().unwrap());
    let app = crate::open_app(path, db).unwrap();
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('root', 'owner', '', '', 1, '2026-01-01')", keelson_core::params![]).unwrap();
    let mgr = Manager::for_server(path, db, keelson_core::connectors::sending::Delivery { production: true, redirect: None });
    (dir, mgr, app)
}

fn mfa() -> Value {
    json!({"error": "invalid_grant", "error_codes": [50076], "error_description": "AADSTS50076: made-up out-refresh"})
}

fn save_send_signin(mgr: &Manager, scopes: bool) {
    let mut signed_in = token("out-refresh", scopes);
    signed_in["connected_at"] = json!(keelson_core::iso(AT));
    mgr.mail().save_sign_in(OUT, &signed_in).unwrap();
}

fn send_notices(app: &keelson_core::App, title: &str) -> Vec<String> {
    keelson_core::push::ensure(&app.db).unwrap();
    app.db.prepare("SELECT body FROM _notifications WHERE title = ?1 ORDER BY created_at").unwrap()
        .query_map(keelson_core::params![title], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

fn send_health_tick(mgr: &Manager, at: u64) {
    keelson_core::set_time(Some(at));
    assert!(!mgr.tick());
    keelson_core::set_time(None);
}

#[test]
fn send_health_refreshes_a_cached_signin_and_alerts_once_per_outage() {
    let s = stub();
    let (_dir, mgr, mut app) = send_only(&s);
    save_send_signin(&mgr, true);
    sent(send(mgr.mail(), &Message { from: OWN.into(), ..message() }));
    s.w().refresh_reject = Some(mfa());
    for at in [AT, AT + 1000, AT + HOUR] { send_health_tick(&mgr, at); }
    assert_eq!(s.w().refresh_seen.len(), 3, "the first check ignored the cached access token");
    let status = mgr.status(&app.contract);
    let c = status["connectors"].as_array().unwrap().iter().find(|c| c["entity"] == OUT).unwrap();
    let reason = "Microsoft no longer accepts the saved sign-in (a multi-factor sign-in is required again). Sign in again so emails can be sent.";
    assert_eq!(c["reason"], reason);
    assert_eq!(c["reconnect_needed"], true);
    keelson_core::connectors::service::set_host(Some(std::sync::Arc::new(mgr.clone())));
    let mcp = keelson_core::mcp::handle(&mut app, &crate::test_support::root(), &json!({"id": 1, "method": "tools/call",
        "params": {"name": "connector_status", "arguments": {}}})).unwrap();
    keelson_core::connectors::service::set_host(None);
    assert!(mcp["result"]["content"][0]["text"].as_str().unwrap().contains(reason), "{mcp}");
    let down = send_notices(&app, "Email sending stopped");
    assert_eq!(down.len(), 1, "{down:?}");
    for words in [OWN, "a multi-factor sign-in is required again", "Settings > Connectors > OutgoingMail", "approved"] {
        assert!(down[0].to_lowercase().contains(&words.to_lowercase()), "{down:?}");
    }
    assert!(!down[0].contains("out-refresh") && !down[0].contains("sync"));
    s.w().refresh_reject = None;
    send_health_tick(&mgr, AT + 2 * HOUR);
    assert!(!mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    send_health_tick(&mgr, AT + 3 * HOUR);
    assert_eq!(send_notices(&app, "Email sending working again").len(), 1);
    s.w().refresh_reject = Some(mfa());
    send_health_tick(&mgr, AT + 4 * HOUR);
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 2, "no email went out between the outages");
}

#[test]
fn send_health_waits_for_first_signin_and_retries_temporary_errors_in_five_minutes() {
    let s = stub();
    let (dir, mgr, app) = send_only(&s);
    send_health_tick(&mgr, AT);
    assert!(s.w().refresh_seen.is_empty());
    save_send_signin(&mgr, true);
    s.w().refresh_status = Some(503);
    send_health_tick(&mgr, AT + 1);
    assert_eq!(s.w().refresh_seen.len(), 1);
    assert!(!mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    send_health_tick(&mgr, AT + 300_000);
    assert_eq!(s.w().refresh_seen.len(), 1);
    s.w().refresh_status = Some(429);
    send_health_tick(&mgr, AT + 300_001);
    assert_eq!(s.w().refresh_seen.len(), 2);
    assert!(!mgr.state(OUT).reconnect_needed);
    let mut raw = m365::read_raw(&dir.0, OUT).unwrap().unwrap();
    raw["login_url"] = json!("http://127.0.0.1:1");
    write_settings(&dir.0, OUT, &raw);
    send_health_tick(&mgr, AT + 600_001);
    assert!(!mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    assert!(send_notices(&app, "Email sending stopped").is_empty());
}

fn sign_in_again(s: &Stub, mgr: &Manager) {
    s.w().me = json!({"displayName": "Owner", "mail": OWN});
    s.w().device.push_back("ok_send".into());
    mgr.connect(OUT, false, true).unwrap();
    for _ in 0..400 {
        if mgr.connect_state(OUT)["state"] == "connected" { return; }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the new sign-in did not finish");
}

#[test]
fn send_health_drops_an_answer_for_a_signin_replaced_during_the_check() {
    let s = stub();
    let (_dir, mgr, app) = send_only(&s);
    save_send_signin(&mgr, true);
    s.w().refresh_reject = Some(mfa());
    let (started, wait) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    s.w().refresh_gate = Some((started, gate));
    std::thread::scope(|threads| {
        let checking = threads.spawn(|| send_health_tick(&mgr, AT + 1));
        wait.recv_timeout(Duration::from_secs(2)).expect("the health check did not refresh");
        sign_in_again(&s, &mgr);
        release.send(()).unwrap();
        checking.join().unwrap();
    });
    assert!(!mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    assert!(send_notices(&app, "Email sending stopped").is_empty());
}

#[test]
fn send_refresh_http_failures_are_retryable() {
    let s = stub();
    let p = sender(&s);
    for status in [429, 503] {
        s.w().refresh_status = Some(status);
        assert!(matches!(send(&p, &message()), SendOutcome::Failed { code: None, retry_after: Some(_), .. }));
    }
    assert!(posts(&s).is_empty());
}

#[test]
fn send_refusals_mark_the_outage_and_signin_or_health_recovery_resends_once() {
    let s = stub();
    let (dir, mgr, mut app) = send_only(&s);
    let registered = Box::leak(Box::new(mgr.clone()));
    keelson_core::connectors::sending::register_sender(registered.mail());
    let queue = |app: &mut keelson_core::App, subject: &str| {
        let who = crate::test_support::root();
        let (_, draft) = keelson_core::route(app, &who, "POST", "/api/v1/records/OutgoingMail",
            &json!({"mailbox": OWN, "subject": subject, "body": "Draft to send"}).to_string()).unwrap();
        let id = draft["id"].as_str().unwrap();
        keelson_core::route(app, &who, "POST", "/api/v1/records/Recipient",
            &json!({"mail": id, "kind": "TO", "email": MAILBOX}).to_string()).unwrap();
        keelson_core::route(app, &who, "PATCH", &format!("/api/v1/records/OutgoingMail/{id}"), r#"{"stage":"Sending"}"#).unwrap();
        id.to_string()
    };
    let stage = |app: &keelson_core::App, id: &str| keelson_core::get_one(&app.db, OUT, id).unwrap()["stage"].clone();
    keelson_core::set_time(Some(AT));
    save_send_signin(&mgr, false);
    let old = queue(&mut app, "Old sign-in failure");
    send_health_tick(&mgr, AT);
    assert_eq!(stage(&app, &old), "Failed");
    assert!(mgr.state(OUT).reconnect_needed, "ready refused");
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 1);

    // A healthy first tick alone leaves failed mail alone.
    std::fs::remove_file(dir.0.join("connectors/OutgoingMail.status.json")).unwrap();
    save_send_signin(&mgr, true);
    let restarted = Manager::for_server(dir.0.join("contract.yaml").to_str().unwrap(),
        dir.0.join("keelson.db").to_str().unwrap(), keelson_core::connectors::sending::Delivery { production: true, redirect: None });
    send_health_tick(&restarted, AT + 1);
    assert_eq!(stage(&app, &old), "Failed");

    // The saved token passes ready(), but the refresh in send() is refused.
    keelson_core::set_time(Some(AT + 2));
    save_send_signin(&mgr, true);
    s.w().refresh_reject = Some(mfa());
    let refused = queue(&mut app, "Refresh refused");
    send_health_tick(&mgr, AT + 2);
    assert_eq!(stage(&app, &refused), "Failed");
    assert!(mgr.state(OUT).last_error.unwrap().contains("multi-factor"));
    send_health_tick(&mgr, AT + HOUR + 2);
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 1);

    // A completed device sign-in and a successful health tick can both see recovery.
    s.w().refresh_reject = None;
    sign_in_again(&s, &mgr);
    send_health_tick(&mgr, AT + 2 * HOUR + 2);
    send_health_tick(&mgr, AT + 2 * HOUR + 3);
    assert_eq!(stage(&app, &old), "Sent");
    assert_eq!(stage(&app, &refused), "Sent");
    assert_eq!(posts(&s).len(), 2);
    assert_eq!(send_notices(&app, "Sending 2 emails again").len(), 1);
    assert_eq!(send_notices(&app, "Email sending working again").len(), 1);

    // A fresh token does not make sendMail's 401 disappear.
    keelson_core::set_time(Some(AT + 2 * HOUR + 4));
    s.w().send_answers.push_back((401, None, json!({"error": {"code": "InvalidAuthenticationToken"}})));
    let unauthorized = queue(&mut app, "Unauthorized");
    send_health_tick(&mgr, AT + 2 * HOUR + 4);
    assert_eq!(stage(&app, &unauthorized), "Failed");
    assert!(mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 2);
    send_health_tick(&mgr, AT + 3 * HOUR + 4);
    send_health_tick(&mgr, AT + 3 * HOUR + 5);
    assert_eq!(stage(&app, &unauthorized), "Sent");
    assert!(!mgr.state(OUT).reconnect_needed);
    assert_eq!(posts(&s).len(), 4);
    assert_eq!(send_notices(&app, "Email sending working again").len(), 2);
}

#[test]
fn sending_entity_signs_in_with_the_send_scope() {
    let s = stub();
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    let p = MailPuller::from_dir(dir.0.clone());
    write_settings(&dir.0, OUT, &s.signin_settings(json!([{"address": MAILBOX, "kind": "user"}])));
    s.w().me = json!({"displayName": "Owner", "mail": OWN});
    s.w().device.push_back("ok_send".into());
    let (manager, app) = manager(&dir.0, p);
    let call = |action, body| manager.call(&app.contract, action, Some(OUT), &body);
    call("connect", json!({})).unwrap();
    let started = s.seen().into_iter().find(|r| r.url.ends_with("/devicecode")).unwrap();
    assert!(started.body.contains(SEND_SCOPE) && !started.body.contains("Group-Conversation"));
    for _ in 0..400 {
        if manager.connect_state(OUT)["state"] != "waiting" { break; }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(manager.connect_state(OUT)["state"], "connected");
    manager.mail().ready(OUT, &Map::new()).unwrap();
    assert!(manager.mail().signed_in("Mail").unwrap().is_none());
}

#[test]
fn send_settings_offer_the_account_and_shared_mailboxes_and_reject_other_senders() {
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    let p = MailPuller::from_dir(dir.0.clone());
    write_settings(&dir.0, OUT, &json!({"mailboxes": [
        {"address": MAILBOX, "kind": "user"}, {"address": GROUP, "kind": "group", "group_id": "group-1"},
    ]}));
    p.save_sign_in(OUT, &token("out-refresh", true)).unwrap();
    let (manager, app) = manager(&dir.0, p);
    let call = |action, body| manager.call(&app.contract, action, Some(OUT), &body);
    let settings = call("settings", json!({"send_from": [OWN.to_uppercase(), MAILBOX]})).unwrap();
    assert_eq!(settings["can_send_from"], json!([OWN, MAILBOX]));
    assert_eq!(settings["settings"]["can_send_from"], json!([OWN, MAILBOX]));
    assert_eq!(settings["settings"]["send_from"], json!([OWN, MAILBOX]));
    assert!(settings["reason"].is_null());
    for address in [GROUP, "other@example.test"] {
        let (status, _, error) = call("settings", json!({"send_from": [address]})).unwrap_err();
        assert_eq!(status, 400);
        assert_eq!(error, format!("{} is not one of the connector's sender choices", address));
    }
    assert_eq!(call("settings", json!({})).unwrap()["settings"]["send_from"], json!([OWN, MAILBOX]));
}

#[test]
fn an_unreachable_sign_in_service_is_tried_again_and_sends_nothing() {
    // After a restart cleared the token cache, a brief sign-in outage caused
    // a permanent send failure before any mail was sent.
    let s = stub();
    let mut raw = settings(&s);
    raw["login_url"] = json!("http://127.0.0.1:1");
    let p = MailPuller::with_settings(raw).with_token(token("out-refresh", true));
    match send(&p, &message()) {
        SendOutcome::Failed { error, code: None, retry_after: Some(_) } => assert!(error.starts_with("sign-in failed: the Microsoft sign-in service could not be reached (") && error.contains("Connection Failed"), "{}", error),
        other => panic!("expected a retryable failure, got {:?}", other),
    }
    assert!(posts(&s).is_empty());

    // a refusal by the sign-in service is not "unreachable": it stays final
    assert!(GErr::SignIn(SIGN_IN_UNREACHABLE.into()).unreachable() && GErr::Network("Dns".into()).unreachable());
    assert!(!GErr::SignIn("AADSTS70008: made-up".into()).unreachable() && !GErr::Reconnect("made-up".into()).unreachable());
}

/// A sign-in service on a local port: the first connection is closed without an answer,
/// the rest get a token, keep-alive. Gives the URL and the count of connections.
fn flaky_sign_in() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let n = seen.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match conn.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(_) if n == 0 => return,
                        Ok(_) => {
                            let body = r#"{"access_token":"at-1","expires_in":3600}"#;
                            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n", body.len());
                            if conn.write_all(format!("{}{}", head, body).as_bytes()).is_err() { return; }
                        }
                    }
                }
            });
        }
    });
    (url, count)
}

#[test]
fn a_sign_in_request_never_reuses_a_connection_and_a_dropped_one_is_tried_again() {
    // A sign-in POST on a pooled connection that has quietly died can fail
    // immediately with "Network Error" because ureq does not retry it.
    let (url, connections) = flaky_sign_in();
    let p = sender(&stub());
    // the first connection is dropped without an answer: asked again on a new one
    assert_eq!(p.token_request(&url, &[("grant_type", "refresh_token")]).unwrap()["access_token"], "at-1");
    assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 2);
    // the server keeps the connection open, yet the next request opens its own
    assert_eq!(p.token_request(&url, &[("grant_type", "refresh_token")]).unwrap()["access_token"], "at-1");
    assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 3);
}
