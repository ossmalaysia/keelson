use crate::{connector_server::Manager, open_app, test_support::{root, who}};
use keelson_core::auth::{self, Scope};
use keelson_core::connectors::{self, service, Connector, Fact};
use keelson_core::connectors::sending::{self, Delivery, Lookup, Message, SendOutcome};
use keelson_core::http::{Request, Server};
use keelson_core::{changes, get_one, params, route, users};
use serde_json::{json, Map, Value};
use std::{cell::RefCell, collections::VecDeque, fs, path::PathBuf, sync::Arc, time::Duration};

const CONTRACT: &str = include_str!("send_contract.yaml");
const FROM: &str = "sales@example.com";
const TO: &str = "customer@example.net";
const CC: &str = "copy@example.net";
const TEXT: &str = "Keep <this> & this\non a new line";
const OAUTH_CLIENT: &str = "Test mail agent";
const AT: u64 = 1_797_000_000_000;
const MINUTE: u64 = 60_000;

struct TestMail;
struct ReadOnly;

impl Connector for TestMail {
    fn name(&self) -> &'static str { "test.mail" }
    fn facts(&self) -> &'static [Fact] { &[] }
    fn can_send(&self) -> bool { true }
    fn check_options(&self, _: &Map<String, Value>) -> Vec<String> { vec![] }
}

impl Connector for ReadOnly {
    fn name(&self) -> &'static str { "test.read" }
    fn facts(&self) -> &'static [Fact] { &[] }
    fn check_options(&self, _: &Map<String, Value>) -> Vec<String> { vec![] }
}

#[derive(Default)]
struct Mailbox {
    blocked: Option<String>,
    sends: VecDeque<SendOutcome>,
    lookups: VecDeque<Lookup>,
    messages: Vec<Message>,
    searched: Vec<(String, String)>,
}

thread_local! {
    static MAIL: RefCell<Mailbox> = RefCell::default();
}

impl sending::Sender for TestMail {
    fn connector(&self) -> &'static str { self.name() }
    fn ready(&self, _: &str, _: &Map<String, Value>) -> Result<(), String> {
        MAIL.with_borrow(|m| m.blocked.clone().map_or(Ok(()), Err))
    }
    fn send(&self, _: &str, _: &Map<String, Value>, message: &Message) -> SendOutcome {
        MAIL.with_borrow_mut(|m| {
            m.messages.push(message.clone());
            m.sends.pop_front().unwrap()
        })
    }
    fn lookup(&self, _: &str, _: &Map<String, Value>, mailbox: &str, tag: &str, since: &str) -> Lookup {
        assert_eq!(mailbox, FROM);
        MAIL.with_borrow_mut(|m| {
            m.searched.push((tag.into(), since.into()));
            m.lookups.pop_front().unwrap()
        })
    }
}

fn register() {
    connectors::register(&TestMail);
    connectors::register(&ReadOnly);
    sending::register_sender(&TestMail);
}

struct Fixture {
    dir: PathBuf,
    server: Server,
    manager: Manager,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        service::set_host(None);
        keelson_core::set_time(None);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    fn new(delivery: Delivery) -> Self {
        Self::with_contract(delivery, CONTRACT)
    }

    fn with_contract(delivery: Delivery, yaml: &str) -> Self {
        register();
        MAIL.with_borrow_mut(|m| *m = Mailbox::default());
        keelson_core::set_time(Some(AT));
        let dir = std::env::temp_dir().join(format!("keelson-send-{}", keelson_core::new_id()));
        fs::create_dir(&dir).unwrap();
        let contract = dir.join("contract.yaml");
        fs::write(&contract, yaml).unwrap();
        let db = dir.join("test.db");
        let (contract, db) = (contract.to_str().unwrap(), db.to_str().unwrap());
        let app = open_app(contract, db).unwrap();
        users::create_first_admin(&app.db, "root", "root long password").unwrap();
        let manager = Manager::for_server(contract, db, delivery);
        service::set_host(Some(Arc::new(manager.clone())));
        let mut server = Server::new(app, "https://keelson.example", false, false);
        server.connectors = Some(Arc::new(manager.clone()));
        let mut f = Self { dir, server, manager };
        f.call("PUT", "/api/v1/connectors/OutgoingMail/settings", json!({"send_from": [FROM]}));
        f
    }

    fn production() -> Self { Self::new(Delivery { production: true, redirect: None }) }

    fn call(&mut self, method: &str, path: &str, body: Value) -> Value {
        service::set_host(self.server.connectors.clone());
        route(&mut self.server.app, &root(), method, path, &body.to_string()).unwrap().1
    }

    fn create(&mut self, entity: &str, body: Value) -> String {
        self.call("POST", &format!("/api/v1/records/{}", entity), body)["id"].as_str().unwrap().into()
    }

    fn draft(&mut self, options: Value) -> String {
        let mut body = json!({"mailbox": FROM, "subject": "Invoice", "draft": TEXT, "copy": CC});
        body.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
        let id = self.create("OutgoingMail", body);
        self.create("Recipient", json!({"mail": id, "kind": "TO", "email": TO}));
        self.create("Recipient", json!({"mail": id, "kind": "CC", "email": "line@example.net"}));
        id
    }

    fn queue(&mut self, options: Value) -> String {
        let id = self.draft(options);
        self.call("PATCH", &path(&id), json!({"stage": "Sending"}));
        id
    }

    fn incoming(&self, provider_id: &str, facts: Value) -> String {
        connectors::apply(&self.server.app, "IncomingMail", &[connectors::Change::Upsert {
            id: provider_id.into(), facts: facts.as_object().unwrap().clone(),
        }]).unwrap();
        connectors::item(&self.server.app.db, "IncomingMail", provider_id).unwrap().unwrap().record_id.unwrap()
    }

    fn record(&self, id: &str) -> Value {
        get_one(&self.server.app.db, "OutgoingMail", id).unwrap()
    }

    fn tick(&self, elapsed: u64) {
        keelson_core::set_time(Some(AT + elapsed));
        self.manager.send_tick(&self.server.app, || (AT + elapsed) as i64).unwrap();
    }

    fn log(&mut self) -> Vec<Value> {
        self.call("GET", "/api/v1/connectors/OutgoingMail/sends", Value::Null)["items"].as_array().unwrap().clone()
    }

    fn session(&self) -> String {
        format!("{}={}", users::COOKIE, users::start_session(&self.server.app.db, "root").unwrap())
    }

    fn http(&mut self, method: &str, path: &str, body: Value, header: (&str, &str)) -> (u16, Value) {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let resp = self.server.handle(&Request {
            method: method.into(), path: path.into(), query: query.into(), body: body.to_string().into_bytes(),
            headers: vec![("Host".into(), "keelson.example".into()), (header.0.into(), header.1.into())], peer_loopback: false, peer_ip: None,
        });
        (resp.status, serde_json::from_slice(&resp.body).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&resp.body))))
    }
}

fn path(id: &str) -> String { format!("/api/v1/records/OutgoingMail/{}", id) }

fn email_path(id: &str) -> String { format!("{}/email", path(id)) }

fn assert_message(preview: &Value, msg: &Message) {
    assert_eq!(preview, &json!({
        "from": msg.from, "from_name": msg.from_name, "to": msg.recipients.to, "cc": msg.recipients.cc,
        "subject": msg.subject, "text": msg.text, "html": msg.html, "reply": msg.reply_to.is_some(),
        "attachments": msg.attachments.iter().map(|f| json!({"name": f.name, "mime": f.mime, "size": f.bytes.len()})).collect::<Vec<_>>(),
        "problems": [], "stage": "Draft", "sent_at": null, "error": null,
    }));
}

fn sent() -> SendOutcome {
    SendOutcome::Sent { sent_at: keelson_core::iso(AT), message_id: "<sent@example.com>".into() }
}

fn unknown() -> SendOutcome { SendOutcome::Unknown { error: "The request timed out".into() } }

#[test]
fn email_preview_matches_a_new_send_and_is_read_only_over_rest_and_mcp() {
    let mut f = Fixture::production();
    let file = keelson_core::files::upload(&f.server.app, &root(), "details.pdf", "application/pdf", b"sample PDF bytes").unwrap();
    let id = f.draft(json!({"files": [file["id"]], "signature": "<p><b>Sales</b></p>"}));
    let key = auth::create(&f.server.app.db, "reader", Scope::Use, &["clerk".into()]).unwrap();
    let bearer = format!("Bearer {}", key);
    let (status, preview) = f.http("GET", &email_path(&id), Value::Null, ("Authorization", &bearer));
    assert_eq!(status, 200, "{preview}");
    let (_, answer) = f.http("POST", "/mcp", tool("preview_email", json!({"entity": "OutgoingMail", "id": id})), ("Authorization", &bearer));
    let answer: Value = serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(preview, answer);
    let meta = f.call("GET", "/api/v1/meta", Value::Null);
    assert_eq!(meta["entities"]["OutgoingMail"]["sends"], true);
    assert!(meta["entities"]["IncomingMail"].get("sends").is_none());
    let cookie = f.session();
    let (_, api) = f.http("GET", "/api/v1/openapi.json", Value::Null, ("Cookie", &cookie));
    assert_eq!(api["paths"]["/api/v1/records/OutgoingMail/{id}/email"]["get"]["operationId"], "previewOutgoingMailEmail");
    assert!(f.log().is_empty());
    f.tick(0);
    MAIL.with_borrow(|m| assert!(m.messages.is_empty()));
    assert_eq!(f.record(&id)["stage"], "Draft");

    f.call("PATCH", &path(&id), json!({"stage": "Sending"}));
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    MAIL.with_borrow(|m| assert_message(&preview, &m.messages[0]));
    let after = f.call("GET", &email_path(&id), Value::Null);
    assert_eq!(after["stage"], "Sent");
    assert_eq!(after["sent_at"], f.record(&id)["at"]);
}

#[test]
fn email_preview_lists_problems_and_keeps_the_rest() {
    let mut f = Fixture::new(Delivery { production: false, redirect: Some("testing@example.com".into()) });
    let file = keelson_core::files::upload(&f.server.app, &root(), "details.txt", "text/plain", b"sample file").unwrap();
    let id = f.create("OutgoingMail", json!({"mailbox": "other@example.com", "draft": TEXT, "copy": CC, "files": [file["id"]]}));
    f.server.app.files.as_ref().unwrap().delete(file["id"].as_str().unwrap()).unwrap();
    let preview = f.call("GET", &email_path(&id), Value::Null);
    let problems = preview["problems"].as_array().unwrap();
    for p in ["At least one TO recipient is required", "The email needs a subject and text", "An attachment is missing or cannot be read", "The From mailbox is not allowed to send for this connector"] {
        assert!(problems.contains(&json!(p)), "{problems:?}");
    }
    assert_eq!(preview["attachments"], json!([]));
    assert_eq!(preview["to"], json!([]));
    assert_eq!(preview["cc"], json!([CC]));
    assert_eq!(preview["text"], format!("{TEXT}!"));
    assert!(preview["html"].as_str().unwrap().contains("Keep &lt;this&gt;"));
    assert!(f.log().is_empty());
}

#[test]
fn email_preview_hides_unreadable_records_and_attachments() {
    let mut f = Fixture::production();
    let doc = f.create("Issued", json!({"detail": "secret"}));
    f.call("PATCH", &format!("/api/v1/records/Issued/{doc}"), json!({"stage": "Issued"}));
    let original = f.incoming("private", json!({"from": "secret@example.net", "subject": "Secret subject", "text": "Secret mail"}));
    let id = f.draft(json!({"document": doc, "reply": original}));
    let owner_view = f.call("GET", &email_path(&id), Value::Null);
    assert_eq!(owner_view["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(owner_view["subject"], "RE: Secret subject");

    let key = auth::create(&f.server.app.db, "reader", Scope::Use, &["clerk".into()]).unwrap();
    let bearer = format!("Bearer {}", key);
    let (status, preview) = f.http("GET", &email_path(&id), Value::Null, ("Authorization", &bearer));
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["attachments"], json!([]));
    assert_eq!(preview["problems"], json!(["You cannot read the Issued attached by this email", "You cannot read the IncomingMail answered by this email"]));
    assert_eq!(preview["subject"], "Invoice");
    assert_eq!(preview["reply"], false);
    assert!(!preview.to_string().contains("Secret"));
    let key = auth::create(&f.server.app.db, "outsider", Scope::Use, &[]).unwrap();
    let bearer = format!("Bearer {}", key);
    assert_eq!(f.http("GET", &email_path(&id), Value::Null, ("Authorization", &bearer)).0, 404);
    let cookie = f.session();
    assert_eq!(f.http("GET", &format!("/api/v1/records/Issued/{doc}/email"), Value::Null, ("Cookie", &cookie)).0, 404);
}

#[test]
fn queue_and_record_commit_together_and_worker_saves_results() {
    let mut f = Fixture::production();
    let id = f.draft(json!({}));
    let db = &f.server.app.db;
    db.execute_batch("CREATE TRIGGER refuse_send BEFORE INSERT ON _sends BEGIN SELECT RAISE(ABORT, 'send refused'); END;").unwrap();
    assert!(route(&mut f.server.app, &root(), "PATCH", &path(&id), r#"{"stage":"Sending"}"#).is_err());
    assert_eq!(f.record(&id)["stage"], "Draft");
    assert!(f.log().is_empty());
    f.server.app.db.execute_batch("DROP TRIGGER refuse_send;").unwrap();
    f.call("PATCH", &path(&id), json!({"stage": "Sending"}));
    assert_eq!(f.record(&id)["stage"], "Sending");
    let queued = &f.log()[0];
    assert_eq!(queued["state"], "queued");
    assert_eq!(queued["record"], id);
    MAIL.with_borrow_mut(|m| { assert!(m.messages.is_empty()); m.sends.push_back(sent()); });
    f.tick(0);
    let rec = f.record(&id);
    assert_eq!(rec["stage"], "Sent");
    assert_eq!(rec["message_id"], "<sent@example.com>");
    assert_eq!(rec["at"], "2026-12-11T14:40:00Z");
    let who: (String, String) = f.server.app.db.query_row(
        "SELECT actor, surface FROM _audit WHERE entity = 'OutgoingMail' AND record_id = ?1 AND actor = 'connector:test.mail'", params![id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap();
    assert_eq!(who, ("connector:test.mail".into(), "connector".into()));
    MAIL.with_borrow(|m| {
        let msg = &m.messages[0];
        assert_eq!(msg.tag_header(), ("X-Keelson-Send", queued["id"].as_str().unwrap()));
        assert_eq!(msg.recipients.to, [TO]);
        assert_eq!(msg.recipients.cc, ["line@example.net", CC]);
        assert_eq!(msg.text, format!("{}!", TEXT));
    });
}

#[test]
fn a_reply_carries_the_original_provider_id_even_without_a_message_id_field() {
    let mut f = Fixture::production();
    let provider_id = "mailbox@example.com|original";
    connectors::apply(&f.server.app, "IncomingMail", &[connectors::Change::Upsert {
        id: provider_id.into(), facts: Map::new(),
    }]).unwrap();
    let item = connectors::item(&f.server.app.db, "IncomingMail", provider_id).unwrap().unwrap();
    let original = item.record_id.unwrap();
    f.queue(json!({"reply": original}));
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    MAIL.with_borrow(|m| {
        let reply = m.messages[0].reply_to.as_ref().unwrap();
        assert_eq!(reply.entity, "IncomingMail");
        assert_eq!(reply.record, original);
        assert_eq!(reply.provider_id.as_deref(), Some(provider_id));
        assert!(reply.internet_message_id.is_none());
    });
}

#[test]
fn a_reply_quotes_the_customer_side_newest_first_after_the_signature() {
    let yaml = CONTRACT.replace("received: { type: datetime, from: at }", "received: { type: text, from: at }")
        .replace("name: send, from:", "name: send, approval: true, from:");
    let mut f = Fixture::with_contract(Delivery { production: true, redirect: None }, &yaml);
    let first = f.incoming("first", json!({"thread": "thread", "direction": "IN", "at": "2026-12-04T22:00:00Z",
        "from": TO, "subject": "First", "text": "First words\r\nFrom: Dana\r\nDate: Friday\r\nOld headers quote"}));
    let other = f.incoming("second", json!({"thread": "thread", "direction": "IN", "at": "2026-12-05T01:00:00Z",
        "from": TO, "subject": "Second", "internet_message_id": "<second@example.net>",
        "text": "Second words\nOn Mon, Dana wrote:\nOld Gmail quote"}));
    let answered = f.incoming("answered", json!({"thread": "thread", "direction": "IN", "at": "2026-12-05T02:12:00.100Z",
        "from": TO, "from_name": "Dana & Co", "to": "inbox@example.com", "subject": "<Order>",
        "internet_message_id": "<answered@example.net>", "text": "New <script>\r\nNext line\r\n-----oRIGINAL Message-----\r\nOld Outlook quote"}));
    f.incoming("copy", json!({"thread": "thread", "direction": "IN", "at": "2026-12-05T10:12:00.1+08:00",
        "internet_message_id": "<answered@example.net>", "text": "Copy of answered"}));
    f.incoming("older-copy", json!({"thread": "thread", "direction": "IN", "at": "2026-12-05T00:30:00Z",
        "internet_message_id": "<second@example.net>", "text": "Copy of second"}));
    f.incoming("own", json!({"thread": "thread", "direction": "OUT", "at": "2026-12-05T01:30:00Z", "text": "Our own words"}));
    f.incoming("later", json!({"thread": "thread", "direction": "IN", "at": "2026-12-05T01:12:00.2-01:00", "text": "Later words"}));
    f.incoming("unrelated", json!({"thread": "another", "direction": "IN", "at": "2026-12-05T01:30:00Z", "text": "Unrelated words"}));
    for (id, customer) in [(&answered, "ours"), (&first, "ours"), (&other, "other")] {
        f.call("PATCH", &format!("/api/v1/records/IncomingMail/{id}"), json!({"customer": customer}));
    }
    // a real account: the worker reads the thread as this person
    users::create(&f.server.app.db, "clerk1", "clerk long password", Scope::Use).unwrap();
    users::set_roles(&f.server.app.db, "clerk1", &["clerk".to_string()]).unwrap();
    let clerk = who("clerk1", &["clerk"]);
    let hidden = route(&mut f.server.app, &clerk, "GET", &format!("/api/v1/records/IncomingMail/{other}"), "");
    assert!(hidden.is_err());
    let file = keelson_core::files::upload(&f.server.app, &root(), "confirmation.txt", "text/plain", b"Order confirmed").unwrap();
    let id = f.draft(json!({"reply": answered, "files": [file["id"]], "signature": "<p>Signed &amp; sealed<br><b>Sales</b></p>"}));
    let preview = route(&mut f.server.app, &clerk, "GET", &email_path(&id), "").unwrap().1;
    let inbox = route(&mut f.server.app, &clerk, "GET", "/api/v1/inbox", "").unwrap().1;
    assert_eq!(inbox["items"][0]["id"], id);
    assert_eq!(inbox["items"][0]["subject"], preview["subject"]);
    route(&mut f.server.app, &clerk, "PATCH", &path(&id), r#"{"stage":"Sending"}"#).unwrap();
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    MAIL.with_borrow(|m| {
        let msg = &m.messages[0];
        assert_message(&preview, msg);
        assert_eq!(msg.reply_to.as_ref().unwrap().internet_message_id.as_deref(), Some("<answered@example.net>"));
        let blocks: Vec<_> = msg.text.split("\n\n________________________________\n").collect();
        assert_eq!(blocks, [
            &format!("{}!\n\nSigned & sealed\nSales", TEXT),
            "From: Dana & Co <customer@example.net>\nSent: Saturday, 5 December 2026 10:12\nTo: inbox@example.com\nSubject: <Order>\n\nNew <script>\r\nNext line",
            // "Second" is filed on a customer the clerk cannot read: never quoted into their reply
            "From: customer@example.net\nSent: Saturday, 5 December 2026 06:00\nTo: sales@example.com\nSubject: First\n\nFirst words",
        ]);
        assert_eq!(msg.html.matches("<hr>").count(), 2);
        assert!(msg.html.starts_with("<div style=\"font-family:Arial,Helvetica,sans-serif;font-size:14px;line-height:20px;color:#222222\">Keep &lt;this&gt; &amp; this<br>on a new line!</div><p>Signed &amp; sealed<br><b>Sales</b></p><div><hr>"), "{}", msg.html);
        assert!(msg.html.contains("<b>From:</b> Dana &amp; Co &lt;customer@example.net&gt;<br><b>Sent:</b> Saturday, 5 December 2026 10:12<br><b>To:</b> inbox@example.com<br><b>Subject:</b> &lt;Order&gt;<br><br>New &lt;script&gt;<br>Next line</div>"));
        assert!(!msg.html.contains("<script>"));
    });
}

#[test]
fn the_answered_out_mail_is_kept_and_a_missing_thread_quotes_it_alone() {
    for (map_thread, thread) in [(true, Some("thread")), (false, Some("thread")), (true, None)] {
        let yaml = if map_thread { CONTRACT.to_string() } else {
            CONTRACT.replace("      conversation: { type: text, from: thread }\n", "")
        };
        let mut f = Fixture::with_contract(Delivery { production: true, redirect: None }, &yaml);
        f.incoming("older", json!({"thread": "thread", "direction": "IN", "at": "2026-12-05T01:00:00Z", "text": "Earlier question"}));
        let answered = f.incoming("answered", json!({"thread": thread, "direction": "OUT", "at": "2026-12-05T02:00:00Z", "text": "Our answer"}));
        f.queue(json!({"reply": answered}));
        MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
        f.tick(0);
        MAIL.with_borrow(|m| {
            let msg = &m.messages[0];
            assert!(msg.text.contains("Our answer"));
            let has_thread = map_thread && thread.is_some();
            assert_eq!(msg.text.contains("Earlier question"), has_thread);
            assert_eq!(msg.html.matches("<hr>").count(), if has_thread { 2 } else { 1 });
        });
    }
}

#[test]
fn a_quote_keeps_a_bare_forward_and_caps_the_body_and_thread() {
    let mut f = Fixture::production();
    for minute in 0..25 {
        f.incoming(&format!("older-{minute}"), json!({"thread": "thread", "direction": "IN",
            "at": format!("2026-12-05T01:{minute:02}:00Z"), "text": format!("Words from minute {minute:02}\n_____\nOld text")}));
    }
    let forward = "-----Original Message-----\nFrom: Dana\nSent: Friday\n\nWords of the forward\n";
    let long = "好".repeat(8000);
    f.incoming("long", json!({"thread": "thread", "direction": "IN", "at": "2026-12-05T02:00:00Z",
        "text": format!("{long}EXCESS")}));
    let answered = f.incoming("answered", json!({"thread": "thread", "direction": "IN", "at": "2026-12-05T02:01:00Z", "text": forward}));
    f.queue(json!({"reply": answered}));
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    MAIL.with_borrow(|m| {
        let msg = &m.messages[0];
        assert!(msg.text.contains(forward.trim()));
        assert!(msg.text.contains(&format!("{long}\n…[truncated]\n\n")));
        assert!(!msg.text.contains("EXCESS") && !msg.text.contains("Old text"));
        assert!(msg.text.contains("Words from minute 07") && !msg.text.contains("Words from minute 06"));
        assert_eq!(msg.html.matches("<hr>").count(), 20);
    });
}

#[test]
fn provider_failure_saves_plain_error_and_notifies_the_person() {
    let mut f = Fixture::production();
    f.server.app.db.execute_batch("INSERT INTO _push_subscriptions (id, \"user\", endpoint, p256dh, auth) VALUES ('test', 'root', 'https://fcm.googleapis.com/test', '', '');").unwrap();
    let id = f.queue(json!({}));
    MAIL.with_borrow_mut(|m| m.sends.push_back(SendOutcome::Failed { error: "No Send As right".into(), code: Some("403".into()), retry_after: None }));
    f.tick(0);
    assert_eq!(f.record(&id)["stage"], "Failed");
    assert_eq!(f.record(&id)["error"], "No Send As right");
    assert_eq!(f.log()[0]["provider_code"], "403");
    let notifications = f.call("GET", "/api/v1/notifications", Value::Null);
    assert_eq!(notifications["items"][0]["title"], "Email send failed");
    assert_eq!(notifications["items"][0]["record_id"], id);
    let status: String = f.server.app.db.query_row("SELECT status FROM _push_outbox WHERE subscription_id = 'test'", params![], |r| r.get(0)).unwrap();
    assert_eq!(status, "queued");
}

#[test]
fn temporary_failure_is_retried_at_1_5_30_minutes_then_failed() {
    let mut f = Fixture::production();
    let id = f.queue(json!({}));
    MAIL.with_borrow_mut(|m| {
        for (code, retry_after) in [("429", None), ("busy", Some(Duration::from_secs(120))), ("503", None), ("500", None)] {
            m.sends.push_back(SendOutcome::Failed { error: "Please try again later".into(), code: Some(code.into()), retry_after });
        }
    });
    f.tick(0);
    for (i, min) in [1, 6, 36].into_iter().enumerate() {
        f.tick(min * MINUTE - 1);
        assert_eq!(f.record(&id)["stage"], "Sending");
        assert_eq!(MAIL.with_borrow(|m| m.messages.len()), i + 1);
        f.tick(min * MINUTE);
    }
    assert_eq!(f.record(&id)["stage"], "Failed");
    assert_eq!(f.log().iter().map(|r| r["provider_code"].as_str().unwrap()).collect::<Vec<_>>(), ["500", "503", "busy", "429"]);
    MAIL.with_borrow(|m| assert_eq!(m.messages.iter().map(|msg| &msg.tag).collect::<std::collections::BTreeSet<_>>().len(), 4));
}

#[test]
fn unknown_found_in_sent_items_moves_to_sent_without_resending() {
    let mut f = Fixture::production();
    let id = f.queue(json!({}));
    MAIL.with_borrow_mut(|m| {
        m.sends.push_back(unknown());
        m.lookups.push_back(Lookup::Found { sent_at: keelson_core::iso(AT + 10), message_id: "<found@example.com>".into() });
    });
    f.tick(0);
    assert_eq!(f.record(&id)["stage"], "Unknown");
    assert_eq!(f.record(&id)["error"], "The request timed out");
    assert_eq!(f.call("GET", "/api/v1/notifications", Value::Null)["items"][0]["title"], "Email send result unknown");
    f.tick(20);
    let rec = f.record(&id);
    assert_eq!(rec["stage"], "Sent");
    assert_eq!(rec["message_id"], "<found@example.com>");
    assert!(rec["error"].is_null());
    MAIL.with_borrow(|m| {
        assert_eq!(m.messages.len(), 1);
        assert_eq!(m.searched, [(m.messages[0].tag.clone(), keelson_core::iso(AT - 2 * MINUTE))]);
    });
}

#[test]
fn unknown_requires_two_complete_empty_lookups_at_the_right_times() {
    let mut f = Fixture::production();
    let id = f.queue(json!({}));
    MAIL.with_borrow_mut(|m| {
        m.sends.push_back(unknown());
        for complete in [true, false, true, true] { m.lookups.push_back(Lookup::NotFound { complete }); }
    });
    for (elapsed, seen) in [(0, 0), (1, 1), (3 * MINUTE - 1, 1), (3 * MINUTE, 2), (3 * MINUTE + 30_000, 3), (13 * MINUTE + 29_999, 3)] {
        f.tick(elapsed);
        assert_eq!(MAIL.with_borrow(|m| m.searched.len()), seen);
        assert_eq!(f.record(&id)["stage"], "Unknown");
    }
    f.tick(13 * MINUTE + 30_000);
    assert_eq!(f.record(&id)["stage"], "Failed");
    assert_eq!(f.record(&id)["error"], "The email did not leave");
    assert_eq!(MAIL.with_borrow(|m| m.messages.len()), 1);
}

#[test]
fn cannot_look_stays_unknown() {
    let mut f = Fixture::production();
    let id = f.queue(json!({}));
    MAIL.with_borrow_mut(|m| { m.sends.push_back(unknown()); m.lookups.push_back(Lookup::CannotLook); });
    f.tick(0);
    f.tick(3 * MINUTE);
    f.tick(30 * MINUTE);
    assert_eq!(f.record(&id)["stage"], "Unknown");
    MAIL.with_borrow(|m| assert_eq!((m.messages.len(), m.searched.len()), (1, 1)));
}

#[test]
fn unlisted_mailbox_and_unconnected_connector_send_nothing() {
    let mut f = Fixture::production();
    let id = f.queue(json!({"mailbox": "other@example.com"}));
    f.tick(0);
    assert_eq!(f.record(&id)["error"], "The From mailbox is not allowed to send for this connector");
    assert_eq!(f.log()[0]["mailbox"], "other@example.com");
    let id = f.queue(json!({}));
    MAIL.with_borrow_mut(|m| m.blocked = Some("Sign in again to allow sending".into()));
    f.tick(0);
    assert_eq!(f.record(&id)["error"], "Sign in again to allow sending");
    MAIL.with_borrow(|m| assert!(m.messages.is_empty()));
}

#[test]
fn a_redirect_keeps_the_quote_and_drops_the_reply_headers() {
    let mut f = Fixture::new(Delivery { production: false, redirect: Some("test@example.org".into()) });
    let reply = f.incoming("original", json!({"internet_message_id": "<incoming@example.net>", "text": "Original text"}));
    let html = r#"<p onclick="bad()">Signed <strong>once</strong></p><script>bad()</script><a href="HTTPS://example.org">yes</a><a href="//example.org">no</a><img src="https://example.org/i" onerror="bad()"><img src="data:image/png,abc"><svg>no</svg>"#;
    f.queue(json!({"signature": html, "reply": reply}));
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    MAIL.with_borrow(|m| {
        let msg = &m.messages[0];
        assert_eq!(msg.recipients.to, ["test@example.org"]);
        assert!(msg.recipients.cc.is_empty() && msg.reply_to.is_none());
        assert_eq!(msg.subject, "[TEST] Invoice");
        assert_eq!(msg.text.lines().next().unwrap(), format!("To: {}; Cc: line@example.net, {}", TO, CC));
        assert!(msg.text.contains("\n\n________________________________\n") && msg.text.ends_with("\n\nOriginal text"));
        assert!(msg.html.contains("<div><hr>") && msg.html.ends_with("<br><br>Original text</div>"));
        assert!(msg.html.contains("Keep &lt;this&gt; &amp; this<br>on a new line!</div><p>Signed <strong>once</strong></p>"), "{}", msg.html);
        assert!(msg.html.contains("href=\"HTTPS://example.org\"") && msg.html.contains("src=\"https://example.org/i\""), "{}", msg.html);
        for forbidden in ["onclick", "onerror", "script", "<svg", "data:image", "href=\"//"] {
            assert!(!msg.html.contains(forbidden), "{}", msg.html);
        }
    });
}

#[test]
fn a_test_server_without_a_redirect_refuses_all_sends() {
    let mut f = Fixture::new(Delivery::default());
    let id = f.queue(json!({}));
    f.tick(0);
    assert_eq!(f.record(&id)["error"], "This server is not set up to send to customers");
    MAIL.with_borrow(|m| assert!(m.messages.is_empty()));
}

#[test]
fn kept_document_and_uploaded_file_are_sent_byte_for_byte() {
    let mut f = Fixture::production();
    let doc = f.create("Issued", json!({"detail": "Original words"}));
    let draft = f.queue(json!({"document": doc}));
    f.tick(0);
    assert_eq!(f.record(&draft)["error"], "Not issued yet: there is no kept document to send");
    let path = format!("/api/v1/records/Issued/{}", doc);
    f.call("PATCH", &path, json!({"stage": "Issued"}));
    let kept = keelson_core::documents::serve(&f.server.app.db, &f.server.app.contract, f.server.app.files.as_deref(),
        &root(), "Issued", &doc, "notice", "", false).unwrap();
    let keelson_core::documents::Served::Html { body: Some(kept), version: Some(_), .. } = kept else { panic!("no kept bytes") };
    f.call("PATCH", &path, json!({"detail": "New words"}));
    let file = keelson_core::files::upload(&f.server.app, &root(), "facts.txt", "text/plain", b"report bytes").unwrap();
    let id = f.queue(json!({"document": doc, "files": [file["id"]]}));
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    assert_eq!(f.record(&id)["stage"], "Sent");
    MAIL.with_borrow(|m| {
        let attachments = &m.messages[0].attachments;
        assert!(attachments.iter().any(|a| a.mime == "text/html" && a.bytes == kept));
        assert!(attachments.iter().any(|a| a.name == "facts.txt" && a.bytes == b"report bytes"));
    });
}

fn tool(name: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})
}

#[test]
fn rest_and_mcp_log_are_paginated_and_exclude_message_text_and_secrets() {
    let mut f = Fixture::production();
    let a = f.queue(json!({}));
    let cookie = f.session();
    let (_, response) = f.http("POST", "/mcp", tool("connector_settings", json!({"entity": "OutgoingMail", "settings": {
        "send_from": [FROM.to_uppercase()], "client_secret": "private-connector-secret"
    }})), ("Cookie", &cookie));
    assert_eq!(response["result"]["isError"], false, "{}", response);
    MAIL.with_borrow_mut(|m| m.sends.push_back(SendOutcome::Failed { error: "Provider refused private-connector-secret".into(), code: Some("403".into()), retry_after: None }));
    f.tick(0);
    keelson_core::set_time(Some(AT + 1));
    let b = f.queue(json!({}));
    let settings = f.call("GET", "/api/v1/connectors", Value::Null);
    let outgoing = settings["connectors"].as_array().unwrap().iter().find(|c| c["entity"] == "OutgoingMail").unwrap();
    assert_eq!(outgoing["settings"]["send_from"], json!([FROM]));
    assert!(!settings.to_string().contains("private-connector-secret"));

    let key = auth::create(&f.server.app.db, "builder", Scope::Build, &["clerk".to_string()]).unwrap();
    let bearer = format!("Bearer {}", key);
    let url = "/api/v1/connectors/OutgoingMail/sends?limit=1&offset=1";
    let (code, rest) = f.http("GET", url, Value::Null, ("Authorization", &bearer));
    assert_eq!(code, 200);
    assert_eq!(rest["items"][0]["record"], a);
    assert_eq!(rest["items"][0]["label"], "Failed email");
    assert_eq!(rest["items"][0]["mailbox"], FROM);
    assert_eq!(rest["items"][0]["error"], "Provider refused (hidden)");
    assert_eq!(rest["items"][0]["recipients"]["to"], json!([TO]));
    let (_, mcp) = f.http("POST", "/mcp", tool("connector_sends", json!({"entity": "OutgoingMail", "limit": 1, "offset": 1})), ("Authorization", &bearer));
    let mcp: Value = serde_json::from_str(mcp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rest, mcp);
    for word in ["Keep", "Invoice", "private-connector-secret", "signature", "token"] {
        assert!(!rest.to_string().contains(word));
    }
    assert_eq!(f.log()[0]["record"], b);
    let key = auth::create(&f.server.app.db, "worker", Scope::Use, &[]).unwrap();
    let bearer = format!("Bearer {}", key);
    assert_eq!(f.http("GET", url, Value::Null, ("Authorization", &bearer)).0, 403);
    let (_, mcp) = f.http("POST", "/mcp", tool("connector_sends", json!({"entity": "OutgoingMail"})), ("Authorization", &bearer));
    assert_eq!(mcp["error"]["code"], -32602);
    let (_, openapi) = f.http("GET", "/api/v1/openapi.json", Value::Null, ("Cookie", &cookie));
    assert_eq!(openapi["paths"]["/api/v1/connectors/{entity}/sends"]["get"]["operationId"], "connectorSends");
}

fn oauth(app: &mut keelson_core::App) -> String {
    use keelson_core::oauth::{authorize_submit, parse_form, register, token};
    let cb = "https://claude.ai/api/mcp/auth_callback";
    let (status, client) = register(&app.db, &json!({"client_name": OAUTH_CLIENT, "redirect_uris": [cb]}).to_string());
    assert_eq!(status, 201, "{}", client);
    let id = client["client_id"].as_str().unwrap();
    let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    let form = format!("response_type=code&client_id={}&redirect_uri={}&code_challenge={}&code_challenge_method=S256&grant_scope=use&action=allow", id, cb, challenge);
    let who = users::actor_for(&app.db, "root").unwrap();
    let location = authorize_submit(&app.db, &mut app.throttle, "Test", &parse_form(&form), Some(&who)).unwrap();
    let code = &parse_form(location.split_once('?').unwrap().1)["code"];
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let (status, access) = token(&app.db, &parse_form(&format!("grant_type=authorization_code&client_id={id}&redirect_uri={cb}&code={code}&code_verifier={verifier}")));
    assert_eq!(status, 200, "{}", access);
    format!("Bearer {}", access["access_token"].as_str().unwrap())
}

#[test]
fn screen_guard_refuses_the_same_account_over_rest_oauth_and_mcp() {
    let mut f = Fixture::production();
    let id = f.draft(json!({}));
    let cookie = f.session();
    let oauth = oauth(&mut f.server.app);
    let move_ = json!({"stage": "Sending"});
    let (status, result) = f.http("PATCH", &path(&id), move_.clone(), ("Authorization", &oauth));
    assert_eq!((status, result["error"]["code"].as_str()), (422, Some("guard_failed")));
    let update = tool("update_record", json!({"entity": "OutgoingMail", "id": id, "data": move_}));
    for auth in [("Authorization", oauth.as_str()), ("Cookie", cookie.as_str())] {
        let (_, result) = f.http("POST", "/mcp", update.clone(), auth);
        assert_eq!(result["result"]["isError"], true, "{}", result);
        assert_eq!(f.record(&id)["stage"], "Draft");
    }
    assert_eq!(f.http("PATCH", &path(&id), move_, ("Cookie", &cookie)).0, 200);
    assert_eq!(f.record(&id)["stage"], "Sending");
}

#[test]
fn current_owner_is_the_keys_creator_and_is_absent_for_cli_keys() {
    let mut f = Fixture::production();
    let cookie = f.session();
    let (code, result) = f.http("POST", "/api/v1/keys", json!({"name": "agent", "scope": "use"}), ("Cookie", &cookie));
    assert_eq!(code, 201, "{}", result);
    let bearer = format!("Bearer {}", result["key"].as_str().unwrap());
    let id = f.create("Owned", json!({}));
    let (_, result) = f.http("POST", "/mcp", tool("update_record", json!({"entity": "Owned", "id": id, "data": {"stage": "Saved"}})), ("Authorization", &bearer));
    assert_eq!(result["result"]["isError"], false, "{}", result);
    assert_eq!(get_one(&f.server.app.db, "Owned", &id).unwrap()["owner"], "root");

    let id = f.create("Owned", json!({}));
    let key = auth::create(&f.server.app.db, "local", Scope::Use, &[]).unwrap();
    let bearer = format!("Bearer {}", key);
    let (code, response) = f.http("PATCH", &format!("/api/v1/records/Owned/{}", id), json!({"stage": "Saved"}), ("Authorization", &bearer));
    assert_eq!((code, response["error"]["code"].as_str()), (422, Some("invalid_user")));
}

#[test]
fn current_client_uses_the_registered_oauth_name_or_key_name_and_is_null_for_sessions() {
    let mut f = Fixture::production();
    let oauth = oauth(&mut f.server.app);
    let key = format!("Bearer {}", auth::create(&f.server.app.db, "mail-sync", Scope::Use, &[]).unwrap());
    let cookie = f.session();
    for (header, mcp, expected) in [
        (("Authorization", oauth.as_str()), true, Some(OAUTH_CLIENT)),
        (("Authorization", oauth.as_str()), false, Some(OAUTH_CLIENT)),
        (("Authorization", key.as_str()), false, Some("mail-sync")),
        (("Cookie", cookie.as_str()), false, None),
    ] {
        let id = f.create("ClientLabel", json!({}));
        let data = json!({"stage": "Saved"});
        if mcp {
            let update = tool("update_record", json!({"entity": "ClientLabel", "id": id, "data": data}));
            let (_, result) = f.http("POST", "/mcp", update, header);
            assert_eq!(result["result"]["isError"], false, "{}", result);
        } else {
            let (status, result) = f.http("PATCH", &format!("/api/v1/records/ClientLabel/{}", id), data, header);
            assert_eq!(status, 200, "{}", result);
        }
        let record = get_one(&f.server.app.db, "ClientLabel", &id).unwrap();
        assert_eq!(record.get("client_label"), Some(&json!(expected)));
    }
}

#[test]
fn result_fields_are_read_only_and_a_refused_result_does_not_resend() {
    let mut f = Fixture::production();
    let id = f.draft(json!({}));
    let err = route(&mut f.server.app, &root(), "PATCH", &path(&id), r#"{"error":"invented"}"#).unwrap_err();
    assert_eq!(err.1, "read_only");
    f.call("PATCH", &path(&id), json!({"stage": "Sending"}));
    f.server.app.contract["entities"]["OutgoingMail"]["lifecycle"]["transitions"][1]["guard"] = json!("false");
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    assert_eq!(f.record(&id)["stage"], "Sending");
    let log = f.log();
    assert_eq!(log[0]["state"], "sent");
    assert_eq!(log[0]["error"], "The record refused the send result move");
    f.server.app.contract["entities"]["OutgoingMail"]["lifecycle"]["transitions"][1]["guard"] = json!("true");
    f.tick(MINUTE);
    assert_eq!(f.record(&id)["stage"], "Sent");
    assert_eq!(MAIL.with_borrow(|m| m.messages.len()), 1);
}

#[test]
fn expired_send_claim_is_looked_up_without_resending() {
    let mut f = Fixture::production();
    let id = f.queue(json!({}));
    f.server.app.db.execute("UPDATE _sends SET state = 'sending', attempt_at = ?1, due_at = ?2, mailbox = ?3", params![AT as i64, (AT + 5 * MINUTE) as i64, FROM]).unwrap();
    MAIL.with_borrow_mut(|m| m.lookups.push_back(Lookup::CannotLook));
    f.tick(5 * MINUTE - 1);
    assert_eq!(f.record(&id)["stage"], "Sending");
    f.tick(5 * MINUTE);
    assert_eq!(f.record(&id)["stage"], "Unknown");
    f.tick(6 * MINUTE);
    MAIL.with_borrow(|m| assert_eq!((m.messages.len(), m.searched.len()), (0, 1)));
}

macro_rules! invalid_contract {
    ($name:ident, $old:literal, $new:literal, $message:literal) => {
        #[test]
        fn $name() {
            register();
            let yaml = CONTRACT.replacen($old, $new, 1);
            assert_ne!(yaml, CONTRACT);
            let errors = changes::parse_and_check(&yaml).unwrap_err();
            assert!(errors.iter().any(|e| e.contains($message)), "{:?}", errors);
        }
    };
}

invalid_contract!(unknown_connector, "connector: test.mail", "connector: test.missing", "is not a connector this build has");
invalid_contract!(cannot_send, "connector: test.mail", "connector: test.read", "cannot send");
invalid_contract!(unknown_input, "to: signature_html", "to: signature", "is not a send fact");
invalid_contract!(unknown_result, "from: error", "from: status", "is not a send result fact");
invalid_contract!(wrong_input_type, "type: email, to: from", "type: text, to: from", "fact `from` needs an `email` field");
invalid_contract!(wrong_result_type, "type: datetime, from: sent_at", "type: text, from: sent_at", "fact `sent_at` needs a `datetime` field");
invalid_contract!(invalid_attachments, "multiple: true, to: attachments", "to: attachments", "needs `multiple: true`");
invalid_contract!(invalid_reply, "entity: IncomingMail, to: reply_to", "entity: Issued, to: reply_to", "must refer to an entity filled by a mail connector");
invalid_contract!(invalid_document, "entity: Issued, to: attach_document", "entity: IncomingMail, to: attach_document", "must refer to an entity with a document");
invalid_contract!(missing_on_move, "on: send", "on: missing", "is not a move of OutgoingMail");
invalid_contract!(missing_state, "sent: Sent", "sent: Missing", "is not a state of OutgoingMail");
invalid_contract!(missing_result_move, "name: sent, from: [Sending]", "name: sent, from: [Draft]", "has no move from Sending to Sent");
invalid_contract!(result_move_without_connector, "to: Sent, roles: [connector],", "to: Sent,", "must allow the `connector` role");
invalid_contract!(missing_recovery_move, "name: recovered_sent, from: [Unknown]", "name: recovered_sent, from: [Draft]", "Unknown needs a move to Sent that allows the `connector` role, so a send found in Sent Items can be recorded");
invalid_contract!(recipient_not_a_part, "part_of: true", "part_of: false", "must be a part of OutgoingMail");
invalid_contract!(recipient_address_missing, "address: email", "address: missing", "needs an email field named");
invalid_contract!(recipient_kind_missing, "kind: kind", "kind: missing", "needs an enum field named");
invalid_contract!(recipient_kind_lacks_cc, "values: [TO, CC]", "values: [TO]", "with TO and CC values");
invalid_contract!(invalid_cc_field, "cc_fields: [copied_email]", "cc_fields: [draft]", "is not an email field");
invalid_contract!(input_without_send, "    send:", "    ignored:", "has no `send`");
invalid_contract!(missing_from, ", to: from }", " }", "needs a field with `to: from`");
invalid_contract!(missing_subject, ", to: subject }", " }", "needs a field with `to: subject`");
invalid_contract!(missing_text, ", to: text, compute: \"draft + '!' \"", "", "needs a field with `to: text`");

#[test]
fn two_workers_claim_a_queued_send_only_once() {
    let mut f = Fixture::production();
    let id = f.queue(json!({}));
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let workers: Vec<_> = (0..2).map(|_| {
        let barrier = barrier.clone();
        let manager = f.manager.clone();
        let dir = f.dir.clone();
        std::thread::spawn(move || {
            keelson_core::set_time(Some(AT));
            let app = open_app(dir.join("contract.yaml").to_str().unwrap(), dir.join("test.db").to_str().unwrap()).unwrap();
            MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
            barrier.wait();
            manager.send_tick(&app, || AT as i64).unwrap();
            MAIL.with_borrow(|m| m.messages.len())
        })
    }).collect();
    assert_eq!(workers.into_iter().map(|t| t.join().unwrap()).sum::<usize>(), 1);
    assert_eq!(f.record(&id)["stage"], "Sent");
}

#[test]
fn missing_uploaded_attachment_fails_before_the_provider_call() {
    let mut f = Fixture::production();
    let file = keelson_core::files::upload(&f.server.app, &root(), "facts.txt", "text/plain", b"report bytes").unwrap();
    let id = f.queue(json!({"files": [file["id"]]}));
    f.server.app.files.as_ref().unwrap().delete(file["id"].as_str().unwrap()).unwrap();
    f.tick(0);
    assert_eq!(f.record(&id)["stage"], "Failed");
    assert!(f.record(&id)["error"].as_str().unwrap().contains("is missing or cannot be read"));
    MAIL.with_borrow(|m| assert!(m.messages.is_empty()));
}

#[test]
fn the_send_move_refuses_a_document_the_person_cannot_read() {
    let mut f = Fixture::production();
    let db = &f.server.app.db;
    users::create(db, "clerk1", "clerk long password", Scope::Use).unwrap();
    users::set_roles(db, "clerk1", &["clerk".to_string()]).unwrap();
    let hidden = f.create("Issued", json!({"detail": "secret"}));
    let open = f.create("Issued", json!({"detail": "fine"}));
    let clerk = users::actor_for(&f.server.app.db, "clerk1").unwrap();
    for (doc, ok) in [(hidden, false), (open, true)] {
        let id = f.draft(json!({"document": doc}));
        let res = route(&mut f.server.app, &clerk, "PATCH", &path(&id), r#"{"stage":"Sending"}"#);
        match res {
            Ok(_) => assert!(ok, "a hidden document was queued"),
            Err(e) => {
                assert!(!ok, "a readable document was refused: {:?}", e);
                assert_eq!(e.0, 403);
                assert!(e.2.contains("cannot read the Issued attached"), "{}", e.2);
                assert_eq!(f.record(&id)["stage"], "Draft");
            }
        }
    }
}

#[test]
fn no_create_path_makes_a_connector_entitys_record() {
    let mut f = Fixture::production();
    let res = route(&mut f.server.app, &root(), "POST", "/api/v1/batch", &json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/IncomingMail", "body": {"message_id": "<made@up>"}}
    ]}).to_string());
    let body = format!("{:?}", res);
    assert!(body.contains("connector_records") || body.contains("cannot be created"), "{}", body);
    let n: i64 = f.server.app.db.query_row("SELECT COUNT(*) FROM \"IncomingMail\"", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn the_email_log_shows_only_emails_the_caller_may_read() {
    let mut f = Fixture::production();
    let db = &f.server.app.db;
    for name in ["outsider", "clerk1"] {
        users::create(db, name, "builder long password", Scope::Build).unwrap();
    }
    users::set_roles(db, "clerk1", &["clerk".to_string()]).unwrap();
    let id = f.queue(json!({}));
    let lines = |f: &mut Fixture, who: &str| {
        let actor = users::actor_for(&f.server.app.db, who).unwrap();
        route(&mut f.server.app, &actor, "GET", "/api/v1/connectors/OutgoingMail/sends", "").unwrap().1["items"].as_array().unwrap().clone()
    };
    assert!(lines(&mut f, "outsider").is_empty(), "build scope alone must not show who was emailed");
    let seen = lines(&mut f, "clerk1");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["record"], id);
    assert_eq!(f.log().len(), 1, "an admin sees every line");
}

#[test]
fn a_reply_with_no_to_line_goes_to_the_answered_sender_and_to_fields_add_to() {
    let mut f = Fixture::production();
    let answered = f.incoming("asked", json!({"thread": "t", "direction": "IN", "at": "2026-12-05T02:00:00Z",
        "from": "dana@client.example", "subject": "Price please", "text": "How much?"}));
    // no recipient lines at all: a reply goes back to the sender, as Reply does in a mail program
    let id = f.create("OutgoingMail", json!({"mailbox": FROM, "subject": "x", "draft": "It is 10.", "reply": answered, "extra_to": "boss@client.example"}));
    f.call("PATCH", &path(&id), json!({"stage": "Sending"}));
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    MAIL.with_borrow(|m| {
        let msg = &m.messages[0];
        assert_eq!(msg.recipients.to, ["boss@client.example"], "a to_fields address counts as the To, so the sender is not added");
    });
    let id = f.create("OutgoingMail", json!({"mailbox": FROM, "subject": "x", "draft": "It is 10.", "reply": answered}));
    let preview = f.call("GET", &email_path(&id), Value::Null);
    f.call("PATCH", &path(&id), json!({"stage": "Sending"}));
    MAIL.with_borrow_mut(|m| m.sends.push_back(sent()));
    f.tick(0);
    MAIL.with_borrow(|m| {
        let msg = &m.messages[1];
        assert_message(&preview, msg);
        assert_eq!(msg.recipients.to, ["dana@client.example"]);
        assert_eq!(msg.subject, "RE: Price please");
    });
    assert_eq!(f.record(&id)["stage"], "Sent");
    assert!(f.log().iter().any(|item| item["record"] == id && item["recipients"]["to"] == json!(["dana@client.example"])));
    // a new mail with no To at all still fails, in plain words
    let id = f.create("OutgoingMail", json!({"mailbox": FROM, "subject": "x", "draft": "Hello"}));
    f.call("PATCH", &path(&id), json!({"stage": "Sending"}));
    f.tick(0);
    assert_eq!(f.record(&id)["error"], "At least one TO recipient is required");
}

invalid_contract!(compute_without_to, "      copy: { type: email }\n", "      copy: { type: email, compute: \"'a@b.example'\" }\n", "`compute:` is only for a field with `to:`");
