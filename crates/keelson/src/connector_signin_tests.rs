//! Signing in with Microsoft (device code, no secret) and choosing mailboxes
//! after it: the device flow on the server, the refresh token rotated and
//! saved before use, a refused refresh, mailbox kinds, the chooser, group
//! mailboxes (reading, the watermark, the administrator's sign-in), several
//! mailboxes per entity, and the new routes' scopes. Against the stand-in for
//! Microsoft of connector_m365_tests. Made-up data only.
use crate::backup::Scratch;
use crate::connector_m365::{self as m365, MailPuller};
use crate::connector_m365_tests::{app, attachment, mail, mails, message_in, stub, sync, Stub, CONTRACT, MAILBOX};
use crate::connector_server::Manager;
use keelson_core::auth::{self, Actor, Scope};
use keelson_core::connectors::{self, service::Host};
use keelson_core::http::{Request, Server};
use serde_json::{json, Value};
use std::fs;
use std::time::Duration;

const TEAM: &str = "team@example.test";
const OTHER: &str = "sales2@example.test";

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
    fn token_file(&self) -> std::path::PathBuf {
        self.tmp.0.join("connectors").join("Mail.token.json")
    }
    fn file(&self) -> Value {
        serde_json::from_slice(&fs::read(self.settings_file()).unwrap()).unwrap()
    }
    /// Writes a settings file as the server would, pointed at the stand-in.
    fn write(&self, s: &Stub, extra: Value) {
        let mut v = json!({"signin_client_id": "client-made-up", "login_url": s.base, "graph_url": format!("{}/v1.0", s.base)});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        crate::remote_access::ensure_dir(&self.tmp.0.join("connectors")).unwrap();
        crate::remote_access::write_private(&self.settings_file(), &v.to_string()).unwrap();
    }
    fn call(&self, action: &str, body: Value) -> Result<Value, (u16, &'static str, String)> {
        self.m.call(&self.contract, action, Some("Mail"), &body)
    }
    fn status(&self) -> Value {
        self.m.call(&self.contract, "status", None, &json!({})).unwrap()["connectors"][0].clone()
    }
    /// Waits for the sign-in in progress to end.
    fn settled(&self) -> Value {
        for _ in 0..400 {
            let st = self.m.connect_state("Mail");
            if st["state"] != "waiting" {
                return st;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the sign-in never ended");
    }
}

fn fixture() -> Fixture {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let contract_path = tmp.0.join("contract.yaml");
    fs::write(&contract_path, CONTRACT).unwrap();
    let db = tmp.0.join("keelson.db");
    let app = crate::open_app(contract_path.to_str().unwrap(), db.to_str().unwrap()).unwrap();
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('admin', 'owner', '', '', 1, '2026-01-01')", keelson_core::params![]).unwrap();
    let contract = app.contract.clone();
    let mut puller = MailPuller::from_dir(tmp.0.clone());
    puller.slow_down_step = Duration::from_millis(1);
    puller.max_wait = Duration::from_millis(5);
    let m = Manager::with_puller(contract_path.to_str().unwrap(), db.to_str().unwrap(), puller);
    Fixture { tmp, m, contract }
}

/// A puller signed in already, with these mailboxes.
fn signed_in(s: &Stub, mailboxes: Value, group_access: bool) -> MailPuller {
    let scopes = if group_access { format!("{} {}", m365::BASE_SCOPES, m365::GROUP_SCOPES) } else { m365::BASE_SCOPES.to_string() };
    let mut p = MailPuller::with_settings(s.signin_settings(mailboxes)).with_token(json!({"refresh_token": "rt-1", "scopes": scopes, "account": {"name": "Ana Owner", "address": "ana@example.test"}}));
    p.max_wait = Duration::from_millis(5);
    p
}

fn me(s: &Stub) {
    s.w().me = json!({"displayName": "Ana Owner", "mail": "Ana@example.test", "userPrincipalName": "ana@example.test"});
}

/// Nothing secret in this text: no refresh or access token.
fn clean(text: &str) {
    for t in ["rt-1", "rt-2", "rt-3", "sat-", "dc-made-up"] {
        assert!(!text.contains(t), "`{}` leaked into: {}", t, text);
    }
}

// ---- the device flow on the server

#[test]
fn signing_in_waits_then_connects_and_keeps_the_token_private() {
    let s = stub();
    me(&s);
    let f = fixture();
    f.write(&s, json!({}));
    s.w().device.extend(["pending".to_string(), "pending".to_string(), "ok".to_string()]);
    let started = f.call("connect", json!({})).unwrap();
    assert_eq!((started["state"].as_str(), started["user_code"].as_str(), started["verification_uri"].as_str()), (Some("waiting"), Some("ABCD-1234"), Some("https://microsoft.com/devicelogin")));
    assert!(started["expires_at"].is_string() && started["interval"].is_u64());
    // asked again while waiting: the same code, no second sign-in
    assert_eq!(f.call("connect", json!({})).unwrap()["user_code"], "ABCD-1234");
    let done = f.settled();
    assert_eq!(done["state"], "connected", "{}", done);
    assert_eq!(done["account"], json!({"name": "Ana Owner", "address": "ana@example.test"}));
    // what was asked for: the base scopes only, by a public client (no secret)
    let start = s.seen().into_iter().find(|r| r.url.ends_with("/devicecode")).unwrap();
    assert!(start.body.contains("Mail.Read.Shared") && !start.body.contains("Group-Conversation") && !start.body.contains("client_secret"), "{}", start.body);
    // the refresh token is in its own private file, never shown
    let token: Value = serde_json::from_slice(&fs::read(f.token_file()).unwrap()).unwrap();
    assert_eq!(token["refresh_token"], "rt-1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(f.token_file()).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(f.file()["auth"], "signin");
    let st = f.status();
    assert_eq!((st["auth"].as_str(), st["connected"].as_bool(), st["account"]["name"].as_str()), (Some("signin"), Some(true), Some("Ana Owner")));
    assert_eq!(st["reason"], "no mailbox chosen yet");
    clean(&st.to_string());
    clean(&f.m.connect_state("Mail").to_string());
    // disconnect forgets it
    f.call("disconnect", json!({})).unwrap();
    assert!(!f.token_file().exists());
    assert_eq!(f.m.connect_state("Mail")["state"], "not_connected");
}

#[test]
fn slow_down_declined_and_expired() {
    let s = stub();
    me(&s);
    let f = fixture();
    f.write(&s, json!({}));
    s.w().device.extend(["slow_down".to_string(), "ok".to_string()]);
    f.call("connect", json!({})).unwrap();
    assert_eq!(f.settled()["state"], "connected");
    f.call("disconnect", json!({})).unwrap();
    for (outcome, words) in [("declined", "The sign-in was declined."), ("expired", "The code expired before anyone signed in. Start again.")] {
        s.w().device.push_back(outcome.into());
        f.call("connect", json!({})).unwrap();
        let st = f.settled();
        assert_eq!((st["state"].as_str(), st["message"].as_str()), (Some("failed"), Some(words)));
        assert!(!f.token_file().exists());
    }
    // a tenant that blocks device sign-in
    s.w().token_error = Some(json!({"error": "invalid_request", "error_codes": [53003], "error_description": "AADSTS53003: made-up"}));
    let e = f.call("connect", json!({})).unwrap_err();
    assert!(e.2.contains("Conditional Access") && e.2.contains("app registration"), "{}", e.2);
}

#[test]
fn without_a_client_id_sign_in_says_what_is_missing() {
    let s = stub();
    let f = fixture();
    let mut v = s.signin_settings(json!([]));
    v.as_object_mut().unwrap().remove("signin_client_id");
    crate::remote_access::ensure_dir(&f.tmp.0.join("connectors")).unwrap();
    crate::remote_access::write_private(&f.settings_file(), &v.to_string()).unwrap();
    if !crate::connector_m365::DEFAULT_CLIENT_ID.is_empty() {
        // this build has the shared app's id built in: sign-in starts with it
        assert!(f.call("connect", json!({})).is_ok());
        assert_eq!(f.status()["signin_ready"], json!(true));
        return;
    }
    let e = f.call("connect", json!({})).unwrap_err();
    assert_eq!((e.0, e.1), (409, "no_client_id"));
    assert!(e.2.contains("no Microsoft app (client id)"), "{}", e.2);
    assert!(f.status()["reason"].as_str().unwrap().contains("no Microsoft app"));
}

// ---- the token: rotated and saved before use; a refused refresh

#[test]
fn a_rotated_refresh_token_is_saved_before_its_access_token_is_used() {
    let s = stub();
    me(&s);
    crate::connector_m365_tests::mailbox(&s);
    let f = fixture();
    f.write(&s, json!({"auth": "signin", "mailboxes": [{"address": MAILBOX, "kind": "user", "bare_ids": true}], "start_date": "2026-11-01", "enabled": true}));
    m365::write_token(&f.tmp.0, "Mail", &json!({"refresh_token": "rt-1", "scopes": m365::BASE_SCOPES})).unwrap();
    s.w().token_file = Some(f.token_file());
    f.m.run("Mail").unwrap();
    assert_eq!(s.w().refresh_seen.first().map(String::as_str), Some("rt-1"));
    // at the first Graph request, made with the new access token, the file already held the new refresh token
    assert_eq!(s.w().file_at_graph.first().map(String::as_str), Some("Bearer sat-1 rt-2"));
    let token: Value = serde_json::from_slice(&fs::read(f.token_file()).unwrap()).unwrap();
    assert_eq!(token["refresh_token"], "rt-2");
    assert!(token["scopes"].as_str().unwrap().contains("offline_access"));
    assert_eq!(mails_in(&f), 3);
}

#[test]
fn a_refused_refresh_stops_the_sync_and_asks_to_sign_in_again() {
    let s = stub();
    crate::connector_m365_tests::mailbox(&s);
    let f = fixture();
    f.write(&s, json!({"auth": "signin", "mailboxes": [MAILBOX], "start_date": "2026-11-01", "enabled": true}));
    // (a list of plain addresses in the file is read as user mailboxes)
    f.write(&s, json!({"auth": "signin", "mailboxes": [{"address": MAILBOX, "kind": "user"}], "start_date": "2026-11-01", "enabled": true}));
    m365::write_token(&f.tmp.0, "Mail", &json!({"refresh_token": "rt-1", "scopes": m365::BASE_SCOPES})).unwrap();
    s.w().refresh_reject = Some(json!({"error": "invalid_grant", "error_codes": [50173], "error_description": "AADSTS50173: made-up text rt-1"}));
    let e = f.m.run("Mail").unwrap_err();
    assert!(e.2.contains("reconnect: sign in again (the password was changed or reset)"), "{}", e.2);
    clean(&e.2);
    let st = f.status();
    assert_eq!(st["reconnect_needed"], true);
    assert!(st["reason"].as_str().unwrap().starts_with("reconnect: sign in again"), "{}", st);
    clean(&st.to_string());
    assert_eq!(f.m.run("Mail").unwrap_err().1, "not_ready", "no more tries until someone signs in");
    // the admins are told at once (it cannot come back by itself), once, with what to do
    let told = notices(&f);
    assert_eq!(told.len(), 1, "{:?}", told);
    assert_eq!(told[0].0, "Mail sync stopped: sign in to Microsoft again");
    assert!(told[0].1.contains(MAILBOX) && told[0].1.contains("the password was changed or reset")
        && told[0].1.contains("Settings > Connectors > Mail") && told[0].1.contains("Connect again"), "{}", told[0].1);
    clean(&told[0].1);
    f.m.tick();
    f.m.tick();
    assert_eq!(notices(&f).len(), 1, "the loop does not repeat it");
    // signing in again clears it, and the admins hear it works again
    me(&s);
    s.w().refresh_reject = None;
    s.w().device.push_back("ok".into());
    f.call("connect", json!({})).unwrap();
    assert_eq!(f.settled()["state"], "connected");
    assert_eq!(f.status()["reconnect_needed"], false);
    f.m.run("Mail").unwrap();
    let told = notices(&f);
    assert_eq!(told.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["Mail sync stopped: sign in to Microsoft again", "Mail sync is working again"]);
    assert!(told[1].1.contains(MAILBOX), "{}", told[1].1);
}

#[test]
fn a_sync_already_stopped_for_a_sign_in_tells_the_admins_once_from_the_loop() {
    // a status saved before this alert existed: stopped, nobody told
    let s = stub();
    crate::connector_m365_tests::mailbox(&s);
    let f = fixture();
    f.write(&s, json!({"auth": "signin", "mailboxes": [{"address": MAILBOX, "kind": "user"}], "start_date": "2026-11-01", "enabled": true}));
    m365::write_token(&f.tmp.0, "Mail", &json!({"refresh_token": "rt-1", "scopes": m365::BASE_SCOPES})).unwrap();
    let status = f.tmp.0.join("connectors").join("Mail.status.json");
    fs::write(&status, json!({"reconnect_needed": true, "failing_alerted": false, "last_error": "reconnect: sign in again (a multi-factor sign-in is required again)", "failing_since": 1796000000000u64}).to_string()).unwrap();
    f.m.tick();
    let told = notices(&f);
    assert_eq!(told.len(), 1, "{:?}", told);
    assert_eq!(told[0].0, "Mail sync stopped: sign in to Microsoft again");
    assert!(told[0].1.contains("a multi-factor sign-in is required again") && told[0].1.contains("2026-11-30 08:53 (UTC+08:00)"), "{}", told[0].1);
    f.m.tick();
    assert_eq!(notices(&f).len(), 1);
    assert_eq!(s.w().refresh_seen.len(), 0, "still no sync until someone signs in");
}

/// The admin's notifications: title and body, oldest first.
fn notices(f: &Fixture) -> Vec<(String, String)> {
    let db = crate::backends::open(&f.db_path()).unwrap();
    let _ = keelson_core::push::ensure(&db);
    db.prepare("SELECT title, body FROM _notifications WHERE \"user\" = 'admin' ORDER BY created_at, title").unwrap()
        .query_map(keelson_core::params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))
        .unwrap().filter_map(|x| x.ok()).collect()
}

fn mails_in(f: &Fixture) -> i64 {
    crate::backends::open(&f.db_path()).unwrap().query_row("SELECT COUNT(*) FROM \"Mail\"", keelson_core::params![], |r| r.get(0)).unwrap()
}

// ---- choosing mailboxes

#[test]
fn a_mailbox_is_a_user_a_shared_or_a_group_and_each_failure_says_why() {
    let s = stub();
    {
        let mut w = s.w();
        w.other_users.push(OTHER.into());
        w.denied_users.push("boss@example.test".into());
        w.groups.push(json!({"id": "g-1", "mail": TEAM}));
    }
    let p = signed_in(&s, json!([]), true);
    let st = m365::Settings::parse(&s.signin_settings(json!([]))).unwrap();
    let kind = |a: &str| p.detect("Mail", &st, a).map(|m| (m.kind.as_str(), m.group_id));
    assert_eq!(kind(MAILBOX), Ok(("user", None)), "own or user mailbox");
    assert_eq!(kind(OTHER), Ok(("user", None)), "a shared mailbox is a user to Graph");
    assert_eq!(kind(TEAM), Ok(("group", Some("g-1".to_string()))));
    let code = |a: &str| p.detect("Mail", &st, a).unwrap_err();
    assert_eq!(code("boss@example.test").0, "denied");
    assert!(code("boss@example.test").1.contains("not allowed to open"));
    assert_eq!(code("nobody@example.test").0, "not_found");
    assert_eq!(code("not an address").0, "invalid_address");
    s.w().group_denied = true;
    assert_eq!(code(TEAM).0, "needs_admin", "403 from a group call: not allowed to look, not 'not found'");
    assert!(code(TEAM).1.contains("an administrator must sign in once"), "{}", code(TEAM).1);
    // As real Microsoft answers for a group without group access: 403 for its inbox AND 403 for
    // the group lookup. That is "may be a group": the administrator's sign-in, not "ask for Full Access" alone.
    s.w().denied_users.push(TEAM.into());
    assert_eq!(code(TEAM).0, "needs_admin");
    assert!(code(TEAM).1.contains("Microsoft 365 group") && code(TEAM).1.contains("shared mailbox"), "{}", code(TEAM).1);
}

#[test]
fn the_chooser_offers_the_own_mailbox_first_then_groups_and_a_typed_address() {
    let s = stub();
    me(&s);
    s.w().member_of = Some(json!({"value": [
        {"@odata.type": "#microsoft.graph.group", "id": "g-1", "displayName": "Team", "mail": "Team@example.test", "groupTypes": ["Unified"]},
        {"@odata.type": "#microsoft.graph.group", "id": "g-2", "displayName": "Security group", "mail": null, "groupTypes": []},
        {"@odata.type": "#microsoft.graph.directoryRole", "id": "r-1", "displayName": "A role"}]}));
    let p = signed_in(&s, json!([]), false);
    let st = m365::Settings::parse(&s.signin_settings(json!([]))).unwrap();
    let c = p.choices("Mail", &st).unwrap();
    let list = c["choices"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{}", c);
    assert_eq!((list[0]["address"].as_str(), list[0]["kind"].as_str(), list[0]["own"].as_bool()), (Some("ana@example.test"), Some("user"), Some(true)));
    assert_eq!((list[1]["address"].as_str(), list[1]["kind"].as_str(), list[1]["needs_admin"].as_bool()), (Some(TEAM), Some("group"), Some(true)));
    assert_eq!(c["shared_hint"], "Shared mailboxes cannot be listed by Microsoft; type the address.");
    // groups that cannot be listed: said, not hidden
    s.w().member_of = None;
    let c = p.choices("Mail", &st).unwrap();
    assert_eq!(c["choices"].as_array().unwrap().len(), 1);
    assert!(c["groups_note"].as_str().unwrap().contains("type a group's address"));
}

#[test]
fn the_server_verifies_each_chosen_mailbox_and_a_group_needs_an_administrator() {
    let s = stub();
    me(&s);
    {
        let mut w = s.w();
        w.other_users.push(OTHER.into());
        w.groups.push(json!({"id": "g-1", "mail": TEAM}));
        w.group_denied = true;
    }
    let f = fixture();
    f.write(&s, json!({}));
    s.w().device.push_back("ok".into());
    f.call("connect", json!({})).unwrap();
    f.settled();
    // checked on the spot
    assert_eq!(f.m.mailboxes("Mail", Some(OTHER)).unwrap()["kind"], "user");
    // without group access an unknown address cannot be told from a group: not allowed to look, said so
    let e = f.m.mailboxes("Mail", Some("nobody@example.test")).unwrap_err();
    assert_eq!((e.0, e.1), (422, "needs_admin"));
    assert!(e.2.contains("If it is a Microsoft 365 group"), "{}", e.2);
    // saved only once each is verified: the group needs an administrator's sign-in
    let e = f.call("settings", json!({"mailboxes": [MAILBOX, TEAM]})).unwrap_err();
    assert_eq!((e.0, e.1), (422, "needs_admin"));
    assert!(f.file().get("mailboxes").is_none(), "nothing saved");
    f.call("settings", json!({"mailboxes": [MAILBOX, {"address": OTHER}]})).unwrap();
    assert_eq!(f.status()["mailboxes"].as_array().unwrap().len(), 2);
    // the administrator signs in with the group permissions
    s.w().group_denied = false;
    s.w().device.push_back("ok_admin".into());
    let started = f.call("connect", json!({"admin": true})).unwrap();
    assert_eq!(started["admin"], true);
    let start = s.seen().into_iter().filter(|r| r.url.ends_with("/devicecode")).last().unwrap();
    assert!(start.body.contains("Group-Conversation.Read.All") && start.body.contains("GroupMember.Read.All"), "{}", start.body);
    assert_eq!(f.settled()["state"], "connected");
    let saved = f.call("settings", json!({"mailboxes": [MAILBOX, OTHER, TEAM]})).unwrap();
    let kinds: Vec<&str> = saved["mailboxes"].as_array().unwrap().iter().map(|m| m["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["user", "user", "group"]);
    assert_eq!(f.m.connect_state("Mail")["group_access"], true);
    // a group chosen while the sign-in lacks group access: the state says an administrator is needed
    m365::write_token(&f.tmp.0, "Mail", &json!({"refresh_token": "rt-9", "scopes": m365::BASE_SCOPES, "account": {"name": "Ana Owner"}})).unwrap();
    assert_eq!(f.m.connect_state("Mail")["state"], "needs_admin");
}

// ---- reading a group mailbox

fn group_post(id: &str, at: &str, files: bool) -> Value {
    json!({"id": id, "receivedDateTime": at, "hasAttachments": files, "conversationId": "conv-g",
        "body": {"contentType": "text", "content": format!("Post {}", id)},
        "sender": {"emailAddress": {"name": "Ben Customer", "address": "Ben@Customer.example"}}})
}

// A group has no Sent Items: a post written from the group's own domain is the business's own mail.
#[test]
fn a_group_post_from_the_groups_own_domain_is_outgoing() {
    let s = stub();
    {
        let mut w = s.w();
        w.groups.push(json!({"id": "g-1", "mail": TEAM}));
        w.threads.insert("g-1".into(), vec![json!({"id": "t-1", "topic": "Quote request", "lastDeliveredDateTime": "2026-11-29T09:30:00Z"})]);
        let mut ours = group_post("q-2", "2026-11-29T09:30:00Z", false);
        ours["sender"] = json!({"emailAddress": {"name": "Dana Example", "address": "Dana@Example.test"}});
        let mut near = group_post("q-3", "2026-11-29T09:40:00Z", false);
        near["sender"] = json!({"emailAddress": {"name": "Relay", "address": "relay@mail.example.test"}});
        w.posts.insert("t-1".into(), vec![group_post("q-1", "2026-11-29T09:00:00Z", false), ours, near]);
    }
    let app = app();
    let p = signed_in(&s, json!([{"address": TEAM, "kind": "group", "group_id": "g-1"}]), true);
    sync(&app, &p).unwrap();
    let dir = |post: &str| mail(&app, &format!("{}|t-1|{}", TEAM, post))["direction"].as_str().unwrap().to_string();
    assert_eq!((dir("q-1"), dir("q-2"), dir("q-3")), ("IN".to_string(), "OUT".to_string(), "IN".to_string()), "a customer, our own domain, and a sub-domain that is not ours");
}

#[test]
fn a_group_is_read_by_watermark_oldest_first_with_paging_and_attachments() {
    let s = stub();
    {
        let mut w = s.w();
        w.groups.push(json!({"id": "g-1", "mail": TEAM}));
        w.thread_page = 1;
        // three threads, newest first as Graph lists them; one from before the start date
        w.threads.insert("g-1".into(), vec![
            json!({"id": "t-2", "topic": "Order question", "lastDeliveredDateTime": "2026-11-30T09:00:00Z", "toRecipients": [{"emailAddress": {"address": TEAM}}]}),
            json!({"id": "t-1", "topic": "Quote request", "lastDeliveredDateTime": "2026-11-29T09:00:00Z"}),
            json!({"id": "t-0", "topic": "Old", "lastDeliveredDateTime": "2026-10-01T09:00:00Z"}),
        ]);
        let mut many: Vec<Value> = (0..28).map(|i| group_post(&format!("p-{:02}", i), &format!("2026-11-30T08:{:02}:00Z", i), false)).collect();
        many.push(group_post("p-files", "2026-11-30T08:59:00Z", true));
        w.posts.insert("t-2".into(), many);
        w.posts.insert("t-1".into(), vec![group_post("q-1", "2026-11-29T09:00:00Z", false)]);
        w.posts.insert("t-0".into(), vec![group_post("o-1", "2026-10-01T09:00:00Z", false)]);
        w.attachments.insert("p-files".into(), vec![attachment("a-1", "fileAttachment", "po.txt", 7, false, Some("made-up")), attachment("a-2", "fileAttachment", "big.zip", 30 * 1024 * 1024, false, None)]);
    }
    let app = app();
    let p = signed_in(&s, json!([{"address": TEAM, "kind": "group", "group_id": "g-1"}]), true);
    // one pull: the oldest 25 posts at or after the start, and more waiting
    let (r, more) = connectors::pull_with(&app, "Mail", &p).unwrap();
    assert_eq!((r.created, more), (25, true), "{:?}", r);
    let pos = connectors::position(&app.db, "Mail").unwrap();
    assert_eq!(pos[&format!("{}:group", TEAM)], format!("2026-11-30T08:{:02}:00Z|p-{:02}", 23, 23), "the watermark stops at the last one taken");
    assert_eq!(pos[&format!("{}:group.state", TEAM)], "next");
    let first = mail(&app, &format!("{}|t-1|q-1", TEAM));
    assert_eq!((first["subject"].as_str(), first["direction"].as_str(), first["sender"].as_str(), first["thread"].as_str(), first["mailbox"].as_str()), (Some("Quote request"), Some("IN"), Some("ben@customer.example"), Some("conv-g"), Some(TEAM)));
    assert!(first["message_id"].is_null() && first["link"].is_null(), "a post has no internet message id or web link");
    // the rest; the boundary post comes again and changes nothing
    let r = sync(&app, &p).unwrap();
    assert_eq!((r.created, r.unchanged), (5, 1), "{:?}", r);
    let with_files = mail(&app, &format!("{}|t-2|p-files", TEAM));
    assert_eq!(with_files["files"].as_array().unwrap().len(), 1);
    assert_eq!(with_files["file_names"], "po.txt, big.zip");
    assert_eq!(with_files["to"], TEAM, "the thread's recipients");
    assert_eq!(mails(&app), 30, "the thread from before the start date is not read");
    // nothing new: no new record
    let r = sync(&app, &p).unwrap();
    assert_eq!(r.created, 0);
}

// ---- several mailboxes per entity

#[test]
fn two_mailboxes_keep_their_own_positions_and_ids_and_one_removed_keeps_its_records() {
    let s = stub();
    s.w().other_users.push(OTHER.into());
    // the same Graph id in both mailboxes
    let b = message_in(&s, OTHER, "m-1", "inbox", "To the second");
    let a = message_in(&s, MAILBOX, "m-1", "inbox", "To the first");
    s.page("inbox:initial", vec![a], None, Some("a-inbox-d1"));
    s.page("sentitems:initial", vec![], None, Some("a-sent-d1"));
    s.w().pages.insert(format!("{}:inbox:initial", OTHER), json!({"value": [b], "@odata.deltaLink": s.link("b-inbox-d1").0}));
    s.w().pages.insert(format!("{}:sentitems:initial", OTHER), json!({"value": [], "@odata.deltaLink": s.link("b-sent-d1").0}));
    let app = app();
    let both = json!([{"address": MAILBOX, "kind": "user"}, {"address": OTHER, "kind": "user"}]);
    let r = sync(&app, &signed_in(&s, both, false)).unwrap();
    assert_eq!(r.created, 2, "{:?}", r);
    assert_eq!(mail(&app, &format!("{}|m-1", MAILBOX))["subject"], "To the first");
    assert_eq!(mail(&app, &format!("{}|m-1", OTHER))["mailbox"], OTHER);
    let pos = connectors::position(&app.db, "Mail").unwrap();
    assert_eq!(pos[&format!("{}:inbox", MAILBOX)], s.link("a-inbox-d1").0);
    assert_eq!(pos[&format!("{}:inbox", OTHER)], s.link("b-inbox-d1").0);
    assert!(pos[&format!("{}.ok", OTHER)].len() > 10 && pos[&format!("{}.error", OTHER)].is_empty());
    // the second mailbox is taken off the list: no longer read, its record kept
    s.page("a-inbox-d1", vec![], None, Some("a-inbox-d2"));
    s.page("a-sent-d1", vec![], None, Some("a-sent-d2"));
    let asked = s.seen().len();
    sync(&app, &signed_in(&s, json!([{"address": MAILBOX, "kind": "user"}]), false)).unwrap();
    assert!(!s.seen()[asked..].iter().any(|r| r.url.contains("sales2")), "not read any more");
    assert_eq!(mails(&app), 2);
}

#[test]
fn a_mailbox_that_cannot_be_read_is_noted_and_the_others_go_on() {
    let s = stub();
    let a = message_in(&s, MAILBOX, "m-1", "inbox", "Fine");
    s.page("inbox:initial", vec![a], None, Some("a-inbox-d1"));
    s.page("sentitems:initial", vec![], None, Some("a-sent-d1"));
    s.w().denied_users.push(OTHER.into());
    let app = app();
    let r = sync(&app, &signed_in(&s, json!([{"address": OTHER, "kind": "user"}, {"address": MAILBOX, "kind": "user"}]), false)).unwrap();
    assert_eq!(r.created, 1);
    let pos = connectors::position(&app.db, "Mail").unwrap();
    assert!(pos[&format!("{}.error", OTHER)].contains("403"), "{:?}", pos);
}

// ---- the routes and their scopes

#[test]
fn the_sign_in_routes_are_the_owners_and_never_show_a_token() {
    let s = stub();
    me(&s);
    let f = fixture();
    f.write(&s, json!({}));
    m365::write_token(&f.tmp.0, "Mail", &json!({"refresh_token": "rt-1", "scopes": m365::BASE_SCOPES, "account": {"name": "Ana Owner", "address": "ana@example.test"}})).unwrap();
    let mut app = crate::open_app(&f.contract_path(), &f.db_path()).unwrap();
    app.files = None;
    let mut server = Server::new(app, "", false, false);
    server.connectors = Some(std::sync::Arc::new(f.m.clone()));
    for scope in [Scope::Use, Scope::Build, Scope::Owner] {
        let key = auth::create(&server.app.db, &format!("k{}", scope.as_str()), scope, &[]).unwrap();
        for (method, path, body) in [
            ("GET", "/api/v1/connectors/Mail/connect", ""),
            ("GET", "/api/v1/connectors/Mail/mailboxes", ""),
            ("GET", "/api/v1/connectors/Mail/mailboxes?verify=ana%40example.test", ""),
            ("POST", "/api/v1/connectors/Mail/connect", r#"{"refresh_token": "planted"}"#),
            ("GET", "/api/v1/connectors", ""),
        ] {
            let r = server.handle(&Request { method: method.into(), path: path.into(), query: String::new(), body: body.as_bytes().into(), headers: vec![("Authorization".into(), format!("Bearer {key}"))], peer_loopback: true, peer_ip: Some("127.0.0.1".into()) });
            let allowed = scope >= if path == "/api/v1/connectors" { Scope::Build } else { Scope::Owner };
            assert_eq!(r.status == 403, !allowed, "{scope:?} {method} {path}: {}", r.status);
            clean(&String::from_utf8(r.body).unwrap());
        }
        let actor = Actor { via: keelson_core::auth::Via::Api, client: Some("test".into()), owner: None, name: "test".into(), scope, all_data: false, key: true, roles: vec![] };
        let tools = keelson_core::mcp::handle(&mut server.app, &actor, &json!({"id": 1, "method": "tools/list"})).unwrap();
        assert!(!tools.to_string().contains("connect_") && !tools.to_string().contains("sign_in"), "no MCP tool starts a sign-in");
    }
    // a refresh token in a request is never taken
    f.call("settings", json!({"refresh_token": "planted", "start_date": "2026-11-01"})).unwrap();
    assert!(f.file().get("refresh_token").is_none());
    let token: Value = serde_json::from_slice(&fs::read(f.token_file()).unwrap()).unwrap();
    assert_eq!(token["refresh_token"], "rt-2", "rotated once by the chooser's calls, never the planted one");
    f.call("disconnect", json!({})).unwrap();
}

#[test]
fn settings_from_before_sign_in_still_work_as_an_app_registration() {
    let s = stub();
    crate::connector_m365_tests::mailbox(&s);
    let f = fixture();
    let mut v = s.settings();
    v["enabled"] = json!(true);
    crate::remote_access::ensure_dir(&f.tmp.0.join("connectors")).unwrap();
    crate::remote_access::write_private(&f.settings_file(), &v.to_string()).unwrap();
    let st = f.status();
    assert_eq!((st["auth"].as_str(), st["mailboxes"][0]["address"].as_str(), st["mailboxes"][0]["kind"].as_str()), (Some("app"), Some(MAILBOX), Some("user")));
    f.m.run("Mail").unwrap();
    assert_eq!(mails_in(&f), 3);
    // the records keep Graph's own ids, as before
    let db = crate::backends::open(&f.db_path()).unwrap();
    let ids: i64 = db.query_row("SELECT COUNT(*) FROM _connector_items WHERE entity = 'Mail' AND provider_id IN ('m-1', 'm-2', 'm-3')", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(ids, 3);
}

#[test]
fn the_cli_signs_in_and_saves_the_mailboxes() {
    let s = stub();
    me(&s);
    s.w().other_users.push(OTHER.into());
    let f = fixture();
    f.write(&s, json!({}));
    s.w().device.extend(["pending".to_string(), "ok".to_string()]);
    let args: Vec<String> = ["connect", "Mail", "--mailbox", MAILBOX, "--mailbox", OTHER, "--contract", &f.contract_path(), "--db", &f.db_path()].iter().map(|x| x.to_string()).collect();
    let out = crate::connector_cli::run(&args).unwrap();
    assert!(out.contains("Connected as Ana Owner <ana@example.test>") && out.contains(&format!("Reading {} (user mailbox)", OTHER)), "{}", out);
    clean(&out);
    let file: Value = serde_json::from_slice(&fs::read(f.settings_file()).unwrap()).unwrap();
    assert_eq!(file["mailboxes"].as_array().unwrap().len(), 2);
    let out = crate::connector_cli::run(&["disconnect".into(), "Mail".into(), "--contract".into(), f.contract_path(), "--db".into(), f.db_path()]).unwrap();
    assert!(out.contains("disconnected"));
    assert!(crate::help::command("connector").unwrap().contains("keelson connector connect <Entity>"));
}
