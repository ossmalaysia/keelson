//! Notifications end to end: an automation's `notify`, the in-app list, Web
//! Push subscriptions and delivery (with a stand-in for the push service).
use crate::documents_tests::{workspace, T};
use crate::push_send::{self, Transport};
use keelson_core::auth::Scope;
use keelson_core::users;
use serde_json::{json, Value};
use std::cell::RefCell;

const APP: &str = r##"
keelson: 1
app: { name: jobs, title: Jobs }
roles:
  tech: { title: Technician }
  boss: { title: Manager, inherits: [tech] }
  bot: { title: Automations }
entities:
  Job:
    fields:
      title: { type: text, required: true }
      owner: { type: user }
      price: { type: money, read: [boss] }
      status: { type: enum, values: [Open, Done], default: Open }
    access:
      - { roles: [tech], allow: [read, create, update], where: "owner == user.name" }
      - { roles: [boss, bot], allow: [all] }
automations:
  tell:
    run_as: bot
    when: { entity: Job, created: true }
    do:
      - notify: { to: [owner, boss], title: "New job {title}", body: "Status {status}" }
  priced:
    run_as: bot
    when: { entity: Job, created: true }
    if: "price > 100"
    do:
      - notify: { to: owner, title: "A big job" }
  leaky:
    run_as: bot
    when: { entity: Job, created: true }
    do:
      - notify: { to: boss, title: "Price {price}", url: "#/Job/{id}" }
"##;

/// A person with an account and a session; answers the session cookie.
fn person(t: &mut T, name: &str, roles: &[&str]) -> String {
    users::create(&t.s.app.db, name, "a long password 1", Scope::Use).unwrap();
    users::set_roles(&t.s.app.db, name, &roles.iter().map(|r| r.to_string()).collect::<Vec<_>>()).unwrap();
    users::start_session(&t.s.app.db, name).unwrap()
}

fn as_person(t: &mut T, session: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let b = if body.is_null() { vec![] } else { body.to_string().into_bytes() };
    let headers = vec![("Host".to_string(), "localhost".to_string()), ("Cookie".to_string(), format!("{}={}", users::COOKIE, session)), ("Content-Type".to_string(), "application/json".to_string())];
    let r = t.s.handle(&keelson_core::http::Request { method: method.into(), path: path.into(), query: query.into(), body: b, headers, peer_loopback: true, peer_ip: Some("127.0.0.1".into()) });
    (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
}

fn titles(t: &mut T, session: &str) -> Vec<String> {
    let (c, r) = as_person(t, session, "GET", "/api/v1/notifications", Value::Null);
    assert_eq!(c, 200, "{}", r);
    let mut v: Vec<String> = r["items"].as_array().unwrap().iter().map(|n| n["title"].as_str().unwrap().to_string()).collect();
    v.sort();
    v
}

/// A browser's subscription: a real P-256 public key, so a push can be encrypted for it.
fn subscription(endpoint: &str) -> Value {
    let rng = ring::rand::SystemRandom::new();
    let k = ring::agreement::EphemeralPrivateKey::generate(&ring::agreement::ECDH_P256, &rng).unwrap();
    let p = keelson_core::push::b64url(k.compute_public_key().unwrap().as_ref());
    json!({"endpoint": endpoint, "keys": {"p256dh": p, "auth": keelson_core::push::b64url(&[9u8; 16])}})
}

/// The push service, as a test sees it: what it was sent, and what it answers.
struct Fake {
    sent: RefCell<Vec<(String, Vec<(String, String)>, usize)>>,
    answer: u16,
}
impl Transport for Fake {
    fn post(&self, url: &str, headers: &[(&str, String)], body: &[u8]) -> Result<(u16, String), String> {
        self.sent.borrow_mut().push((url.to_string(), headers.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(), body.len()));
        Ok((self.answer, String::new()))
    }
}

fn run(t: &mut T) {
    while t.s.run_automations(100, 60_000).more {}
}

#[test]
fn notify_tells_the_people_it_names_only_about_what_they_may_read() {
    let mut t = workspace(APP);
    let (ali, siti, mei) = (person(&mut t, "ali", &["tech"]), person(&mut t, "siti", &["tech"]), person(&mut t, "mei", &["boss"]));
    let admin = t.admin.clone();
    let (c, r) = t.json(&admin, "POST", "/api/v1/records/Job", json!({"title": "Fix pump", "owner": "ali", "price": 500}));
    assert_eq!(c, 201, "{}", r);
    run(&mut t);
    // ali (the owner) and mei (holds boss) are told; siti is neither
    assert_eq!(titles(&mut t, &ali), vec!["New job Fix pump".to_string()], "not `A big job`: its `if` reads the price, which a technician may not read");
    assert_eq!(titles(&mut t, &mei), vec!["New job Fix pump".to_string(), "Price 500".to_string()]);
    assert!(titles(&mut t, &siti).is_empty());
    // a boss's notification links to the record
    let (_, r) = as_person(&mut t, &mei, "GET", "/api/v1/notifications?unread=1", Value::Null);
    assert_eq!(r["unread"], json!(2));
    let n = r["items"].as_array().unwrap().iter().find(|n| n["title"] == "New job Fix pump").unwrap().clone();
    assert_eq!(n["url"], json!(format!("#/Job/{}", n["record_id"].as_str().unwrap())));
    assert_eq!(n["body"], json!("Status Open"));
    // a job whose owner is siti: ali, who cannot read it, hears nothing about it
    t.json(&admin, "POST", "/api/v1/records/Job", json!({"title": "Other", "owner": "siti"}));
    run(&mut t);
    assert_eq!(titles(&mut t, &ali), vec!["New job Fix pump".to_string()]);
    // read one, then all
    let (c, r) = as_person(&mut t, &mei, "POST", &format!("/api/v1/notifications/{}/read", n["id"].as_str().unwrap()), Value::Null);
    assert_eq!((c, r["unread"].clone()), (200, json!(3)), "one left, and two more for the second job");
    let (c, _) = as_person(&mut t, &ali, "POST", &format!("/api/v1/notifications/{}/read", n["id"].as_str().unwrap()), Value::Null);
    assert_eq!(c, 404, "not someone else's");
    let (_, r) = as_person(&mut t, &mei, "POST", "/api/v1/notifications/read-all", Value::Null);
    assert_eq!(r["unread"], json!(0));
}

#[test]
fn subscriptions_are_checked_and_pushes_go_out_encrypted_with_retries() {
    let mut t = workspace(APP);
    let ali = person(&mut t, "ali", &["tech"]);
    let admin = t.admin.clone();
    // no key pair on this server yet: nothing to subscribe to
    assert_eq!(as_person(&mut t, &ali, "GET", "/api/v1/push/key", Value::Null).1["public_key"], Value::Null);
    assert_eq!(as_person(&mut t, &ali, "POST", "/api/v1/push/subscriptions", subscription("https://fcm.googleapis.com/fcm/send/a")).0, 501);
    push_send::ensure_keys(&t.s.app.db).unwrap();
    let key = as_person(&mut t, &ali, "GET", "/api/v1/push/key", Value::Null).1["public_key"].as_str().unwrap().to_string();
    assert_eq!(keelson_core::push::b64url_decode(&key).unwrap().len(), 65, "the public key only");
    // only a browser push service, with real keys
    for bad in [subscription("https://evil.com\\@fcm.googleapis.com/x"), subscription("https://fcm.googleapis.com.evil.com/x"), subscription("https://169.254.169.254/x"), subscription("http://fcm.googleapis.com/x"), json!({"endpoint": "https://fcm.googleapis.com/x", "keys": {"p256dh": "abc", "auth": "x"}})] {
        assert_eq!(as_person(&mut t, &ali, "POST", "/api/v1/push/subscriptions", bad).0, 422);
    }
    assert_eq!(t.json(&admin, "POST", "/api/v1/push/subscriptions", subscription("https://fcm.googleapis.com/fcm/send/k")).0, 403, "people, not API keys");
    let (c, r) = as_person(&mut t, &ali, "POST", "/api/v1/push/subscriptions", subscription("https://fcm.googleapis.com/fcm/send/phone"));
    assert_eq!((c, r["devices"].clone()), (201, json!(1)), "{}", r);
    as_person(&mut t, &ali, "POST", "/api/v1/push/subscriptions", subscription("https://web.push.apple.com/laptop"));
    t.json(&admin, "POST", "/api/v1/records/Job", json!({"title": "Fix pump", "owner": "ali"}));
    run(&mut t);
    // the push service: the phone is gone (410), the laptop's service is down (503)
    let fake = Fake { sent: RefCell::new(vec![]), answer: 410 };
    let first = keelson_core::push::due(&t.s.app.db, 10);
    assert_eq!(first.len(), 2);
    let payload: Value = serde_json::from_slice(&first[0].payload).unwrap();
    assert_eq!(payload["title"], "New job Fix pump");
    let mut keys: Vec<String> = payload.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["body", "id", "title", "url"], "title, body and link only");
    let gone = first.iter().find(|d| d.endpoint.contains("phone")).unwrap();
    keelson_core::push::delivered(&t.s.app.db, gone, keelson_core::push::outcome_of(410, ""));
    let down = Fake { sent: RefCell::new(vec![]), answer: 503 };
    assert_eq!(push_send::deliver(&t.s.app.db, &down, None), 1, "only the laptop is left to send");
    let (url, headers, len) = down.sent.borrow()[0].clone();
    assert_eq!(url, "https://web.push.apple.com/laptop");
    let h = |k: &str| headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    assert_eq!(h("Content-Encoding"), "aes128gcm");
    assert!(h("Authorization").starts_with("vapid t=") && h("Authorization").ends_with(&format!("k={}", key)));
    assert!(len > 86 + 16, "salt, record size, key and the sealed payload");
    assert_eq!(as_person(&mut t, &ali, "GET", "/api/v1/push/key", Value::Null).1["devices"], json!(1), "the gone phone was removed");
    // retried later, not now
    assert_eq!(push_send::deliver(&t.s.app.db, &fake, None), 0);
    let (status, attempts): (String, i64) = t.s.app.db.query_row("SELECT status, attempts FROM _push_outbox WHERE status != 'gone'", keelson_core::params![], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((status.as_str(), attempts), ("queued", 1));
    // this browser stops
    let (c, r) = as_person(&mut t, &ali, "DELETE", "/api/v1/push/subscriptions", json!({"endpoint": "https://web.push.apple.com/laptop"}));
    assert_eq!((c, r["devices"].clone()), (200, json!(0)));
    // two runners on one database: only one of them takes a push
    as_person(&mut t, &ali, "POST", "/api/v1/push/subscriptions", subscription("https://fcm.googleapis.com/fcm/send/tablet"));
    t.json(&admin, "POST", "/api/v1/records/Job", json!({"title": "Second", "owner": "ali"}));
    run(&mut t);
    let d = keelson_core::push::due(&t.s.app.db, 10).into_iter().find(|d| d.endpoint.ends_with("/tablet")).unwrap();
    assert!(keelson_core::push::claim(&t.s.app.db, &d));
    assert!(!keelson_core::push::claim(&t.s.app.db, &d), "already taken");
    assert!(keelson_core::push::due(&t.s.app.db, 10).iter().all(|x| x.id != d.id), "not due while claimed");
    // a person removed: their devices are forgotten
    users::remove(&t.s.app.db, "ali").unwrap();
    let n: i64 = t.s.app.db.query_row("SELECT COUNT(*) FROM _push_subscriptions", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn notify_is_checked_in_the_contract() {
    let bad = |from: &str, to: &str| keelson_core::changes::parse_and_check(&APP.replace(from, to)).err().unwrap_or_default().join("\n");
    assert!(bad("to: [owner, boss]", "to: [owner, nobody]").contains("`nobody` is neither a `user` field of Job nor a role"));
    assert!(bad("title: \"New job {title}\"", "title: \"New job {titel}\"").contains("`{titel}` is not a field of Job"));
    assert!(bad("url: \"#/Job/{id}\"", "url: \"https://evil.example\"").contains("a link inside this app"));
    assert!(bad("notify: { to: owner, title: \"A big job\" }", "notify: { to: owner }").contains("notify.title"));
    assert!(bad("notify: { to: owner, title: \"A big job\" }", "notify: { to: owner, title: x, sound: loud }").contains("`sound` is not part of a notify"));
}

#[test]
fn mcp_lists_and_marks_notifications() {
    let mut t = workspace(APP);
    let mei = person(&mut t, "mei", &["boss"]);
    let admin = t.admin.clone();
    t.json(&admin, "POST", "/api/v1/records/Job", json!({"title": "Fix pump", "owner": "mei"}));
    run(&mut t);
    let call = |t: &mut T, name: &str, args: Value| {
        let (_, out) = as_person(t, &mei, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}));
        assert_eq!(out["result"]["isError"], json!(false), "{}", out);
        serde_json::from_str::<Value>(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let v = call(&mut t, "list_notifications", json!({"unread": true}));
    assert_eq!(v["unread"], json!(2));
    let v = call(&mut t, "mark_notifications_read", json!({"all": true}));
    assert_eq!(v["unread"], json!(0));
}

const LINKED: &str = r##"
keelson: 1
app: { name: jobs, title: Jobs }
roles:
  tech: { title: Technician }
  boss: { title: Manager, inherits: [tech] }
  bot: { title: Automations }
entities:
  Site:
    fields:
      name: { type: text, required: true }
      code: { type: text, read: [boss] }
  Job:
    fields:
      title: { type: text, required: true }
      owner: { type: user }
      site: { type: ref, entity: Site }
    access:
      - { roles: [tech], allow: [read, create, update], where: "owner == user.name" }
      - { roles: [boss, bot], allow: [all] }
automations:
  by_if:
    run_as: bot
    when: { entity: Job, created: true }
    if: "site.code == 'X'"
    do:
      - notify: { to: owner, title: "Secret site job {title}" }
  plain:
    run_as: bot
    when: { entity: Job, created: true }
    do:
      - notify: { to: owner, title: "Job {title}" }
"##;

#[test]
fn notify_never_tells_a_value_read_through_a_link_the_person_may_not_see() {
    let mut t = workspace(LINKED);
    let (tina, mei) = (person(&mut t, "tina", &["tech"]), person(&mut t, "mei", &["boss"]));
    let admin = t.admin.clone();
    let (_, site) = t.json(&admin, "POST", "/api/v1/records/Site", json!({"name": "Depot", "code": "X"}));
    for owner in ["tina", "mei"] {
        let (c, r) = t.json(&admin, "POST", "/api/v1/records/Job", json!({"title": "Fix", "owner": owner, "site": site["id"]}));
        assert_eq!(c, 201, "{}", r);
    }
    run(&mut t);
    // tina may read the job and the site, but not the site's code: neither the `if` nor the title may tell her it
    assert_eq!(titles(&mut t, &tina), vec!["Job Fix".to_string()]);
    assert_eq!(titles(&mut t, &mei), vec!["Job Fix".to_string(), "Secret site job Fix".to_string()], "a manager may read the code");
    let bad = keelson_core::changes::parse_and_check(&LINKED.replace("title: \"Job {title}\"", "title: \"Site {site.code}\"")).err().unwrap_or_default().join("\n");
    assert!(bad.contains("reads through a link"), "{}", bad);
}

/// People kept as records (Staff) with their account in a `user` field: a
/// notification names them through the link, `owner.login`.
const STAFFED: &str = r##"
keelson: 1
app: { name: crm, title: CRM }
roles:
  rep: { title: Rep }
  boss: { title: Manager, inherits: [rep] }
  bot: { title: Automations }
entities:
  Staff:
    fields:
      name: { type: text, required: true }
      login: { type: user }
      phone: { type: text, read: [boss] }
    access:
      - { roles: [rep, boss, bot], allow: [read] }
  Deal:
    fields:
      title: { type: text, required: true }
      owner: { type: ref, entity: Staff }
      backup: { type: ref, entity: Staff, read: [boss] }
    access:
      - { roles: [rep, boss, bot], allow: [all] }
automations:
  assigned:
    run_as: bot
    when: { entity: Deal, created: true }
    do:
      - notify: { to: owner.login, title: "Deal {title} is yours" }
  covering:
    run_as: bot
    when: { entity: Deal, created: true }
    do:
      - notify: { to: backup.login, title: "Cover {title}" }
"##;

#[test]
fn notify_names_people_through_a_link_and_never_through_one_they_cannot_read() {
    let mut t = workspace(STAFFED);
    let (ali, mei) = (person(&mut t, "ali", &["rep"]), person(&mut t, "mei", &["boss"]));
    let admin = t.admin.clone();
    let (_, a) = t.json(&admin, "POST", "/api/v1/records/Staff", json!({"name": "Ali", "login": "ali"}));
    let (_, m) = t.json(&admin, "POST", "/api/v1/records/Staff", json!({"name": "Mei", "login": "mei"}));
    let (c, r) = t.json(&admin, "POST", "/api/v1/records/Deal", json!({"title": "Pump", "owner": a["id"], "backup": a["id"]}));
    assert_eq!(c, 201, "{}", r);
    t.json(&admin, "POST", "/api/v1/records/Deal", json!({"title": "Valve", "owner": m["id"], "backup": m["id"]}));
    run(&mut t);
    // the owner is told through the link; ali may not read `backup`, so is never told through it
    assert_eq!(titles(&mut t, &ali), vec!["Deal Pump is yours".to_string()]);
    assert_eq!(titles(&mut t, &mei), vec!["Cover Valve".to_string(), "Deal Valve is yours".to_string()]);
    // contract checks for paths
    let bad = |to: &str| {
        let y = STAFFED.replace("to: owner.login", &format!("to: {}", to));
        let c: Value = serde_yaml::from_str(&y).unwrap();
        keelson_core::push::check_action(&c, "Deal", &c["entities"]["Deal"], "a", &json!({"to": to, "title": "x"})).join("; ")
    };
    assert_eq!(bad("owner.login"), "");
    assert!(bad("owner.nope").contains("`nope` is not a field of Staff"));
    assert!(bad("owner.name").contains("must end at a `user` field"));
    assert!(bad("title.login").contains("is not a link"));
}
