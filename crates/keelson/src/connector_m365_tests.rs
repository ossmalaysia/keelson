//! The Microsoft 365 mail puller against an in-process stand-in for the
//! Microsoft sign-in service and Graph (an HTTP server on a free local port).
//! Made-up mailboxes, people and messages only; no network.
use crate::connector_m365::{self as m365, MailPuller};
use crate::test_support::{open, root};
use keelson_core::connectors::{self, Report};
use keelson_core::{handle, params, App};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) const SECRET: &str = "s3cret-made-up-value";
pub(crate) const MAILBOX: &str = "shared@example.test";
const MB: &str = "shared%40example.test";

pub(crate) const CONTRACT: &str = r#"
app: { title: Mail tests, timezone: "+08:00" }
entities:
  Customer:
    fields:
      name: { type: text, required: true }
  Mail:
    source: { connector: microsoft365.mail, folders: [inbox, sent] }
    fields:
      subject: { type: text, from: subject }
      body: { type: text, from: text }
      sender: { type: email, from: from }
      sender_name: { type: text, from: from_name }
      to: { type: text, from: to }
      cc: { type: text, from: cc }
      at: { type: datetime, from: at }
      direction: { type: enum, values: [IN, OUT], from: direction }
      thread: { type: text, from: thread }
      message_id: { type: text, from: internet_message_id }
      files: { type: file, multiple: true, from: attachments }
      file_names: { type: text, from: attachment_names }
      auto: { type: bool, from: auto_reply }
      list: { type: bool, from: list_mail }
      link: { type: url, from: web_link }
      removed: { type: bool, from: removed }
      mailbox: { type: email, from: mailbox }
      customer: { type: ref, entity: Customer }
"#;

// ---- the stand-in for Microsoft

/// One request the stand-in received.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
}

impl Seen {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// The fake mailbox and how the services behave.
#[derive(Default)]
pub(crate) struct World {
    /// Delta pages: `inbox:initial`, `sentitems:initial`, or the path and query of a link.
    pub(crate) pages: HashMap<String, Value>,
    /// Messages by id, as a GET by id returns them (body, headers, parentFolderId).
    pub(crate) messages: HashMap<String, Value>,
    /// Attachments by message id, with their contentBytes.
    pub(crate) attachments: HashMap<String, Vec<Value>>,
    pub(crate) fail_attachments: bool,
    pub(crate) throttle_next: u32,
    pub(crate) unauthorized_next: u32,
    pub(crate) tokens_issued: u32,
    pub(crate) token_error: Option<Value>,
    pub(crate) mailbox_status: Option<u16>,
    pub(crate) seen: Vec<Seen>,
    pub(crate) send_answers: VecDeque<(u16, Option<String>, Value)>,
    pub(crate) send_delay: Duration,
    // ---- other mailboxes, groups and sign-in (device code, refresh)
    /// Other user mailboxes the signed-in account may open, and ones it may not.
    pub(crate) other_users: Vec<String>,
    pub(crate) denied_users: Vec<String>,
    /// Messages of the other mailboxes, by `<address>/<id>`.
    pub(crate) other: HashMap<String, Value>,
    /// Groups: `{id, mail}`; their threads by group id; posts by thread id.
    pub(crate) groups: Vec<Value>,
    pub(crate) threads: HashMap<String, Vec<Value>>,
    pub(crate) posts: HashMap<String, Vec<Value>>,
    /// Threads per page of a group's listing (0: all on one page).
    pub(crate) thread_page: usize,
    /// Group calls answer 403 (no group permission).
    pub(crate) group_denied: bool,
    /// `/me` and `/me/memberOf` (None: 403).
    pub(crate) me: Value,
    pub(crate) member_of: Option<Value>,
    /// What each poll of a device sign-in answers: pending, slow_down, declined, expired, ok.
    pub(crate) device: VecDeque<String>,
    /// A refresh refused with this body.
    pub(crate) refresh_reject: Option<Value>,
    pub(crate) refresh_status: Option<u16>,
    pub(crate) refresh_gate: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    pub(crate) refreshes: u32,
    /// The refresh tokens refreshes were made with, in order.
    pub(crate) refresh_seen: Vec<String>,
    /// A token file to look into at each Graph request, and what it held then.
    pub(crate) token_file: Option<std::path::PathBuf>,
    pub(crate) file_at_graph: Vec<String>,
}

pub(crate) struct Stub {
    pub(crate) base: String,
    world: Arc<Mutex<World>>,
    server: Arc<tiny_http::Server>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn form(body: &str, key: &str) -> String {
    body.split('&').find_map(|kv| kv.strip_prefix(&format!("{}=", key))).map(|v| keelson_core::pct(v)).unwrap_or_default()
}

fn reply(w: &mut World, rq: &Seen) -> (u16, Vec<(&'static str, String)>, Value) {
    let (path, query) = rq.url.split_once('?').unwrap_or((&rq.url, ""));
    if rq.method == "POST" && path == "/tenant-1/oauth2/v2.0/token" {
        if let Some(e) = &w.token_error {
            return (400, vec![], e.clone());
        }
        w.tokens_issued += 1;
        return (200, vec![], json!({"token_type": "Bearer", "expires_in": 3599, "access_token": format!("tok-{}", w.tokens_issued)}));
    }
    // sign-in (device code) and its refreshes
    if rq.method == "POST" && path == "/organizations/oauth2/v2.0/devicecode" {
        if let Some(e) = &w.token_error {
            return (400, vec![], e.clone());
        }
        return (200, vec![], json!({"device_code": "dc-made-up", "user_code": "ABCD-1234", "verification_uri": "https://microsoft.com/devicelogin", "expires_in": 900, "interval": 0, "message": "made-up"}));
    }
    if rq.method == "POST" && path == "/organizations/oauth2/v2.0/token" {
        let grant = form(&rq.body, "grant_type");
        if grant == "refresh_token" {
            w.refresh_seen.push(form(&rq.body, "refresh_token"));
            if let Some(status) = w.refresh_status {
                return (status, vec![], json!({"error": "temporarily_unavailable"}));
            }
            if let Some(e) = &w.refresh_reject {
                return (400, vec![], e.clone());
            }
            w.refreshes += 1;
            return (200, vec![], json!({"token_type": "Bearer", "expires_in": 3599, "access_token": format!("sat-{}", w.refreshes), "refresh_token": format!("rt-{}", w.refreshes + 1), "scope": form(&rq.body, "scope")}));
        }
        let outcome = w.device.pop_front().unwrap_or_else(|| "pending".into());
        let err = |e: &str| (400, vec![], json!({"error": e, "error_description": "made-up"}));
        return match outcome.as_str() {
            "ok" => (200, vec![], json!({"token_type": "Bearer", "expires_in": 3599, "access_token": "sat-0", "refresh_token": "rt-1", "scope": "https://graph.microsoft.com/Mail.Read.Shared https://graph.microsoft.com/User.Read openid profile offline_access"})),
            "ok_send" => (200, vec![], json!({"token_type": "Bearer", "expires_in": 3599, "access_token": "sat-0", "refresh_token": "rt-1", "scope": "Mail.Read.Shared User.Read openid profile offline_access https://graph.microsoft.com/Mail.Send.Shared"})),
            "ok_admin" => (200, vec![], json!({"token_type": "Bearer", "expires_in": 3599, "access_token": "sat-0", "refresh_token": "rt-1", "scope": "https://graph.microsoft.com/Mail.Read.Shared https://graph.microsoft.com/User.Read https://graph.microsoft.com/GroupMember.Read.All https://graph.microsoft.com/Group-Conversation.Read.All openid profile offline_access"})),
            "slow_down" => err("slow_down"),
            "declined" => err("authorization_declined"),
            "expired" => err("expired_token"),
            _ => err("authorization_pending"),
        };
    }
    if let Some(f) = &w.token_file {
        let held = std::fs::read(f).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v["refresh_token"].as_str().map(String::from)).unwrap_or_default();
        let auth = rq.header("Authorization").unwrap_or("").to_string();
        w.file_at_graph.push(format!("{} {}", auth, held));
    }
    if w.unauthorized_next > 0 {
        w.unauthorized_next -= 1;
        return (401, vec![], json!({"error": {"code": "InvalidAuthenticationToken"}}));
    }
    if w.throttle_next > 0 {
        w.throttle_next -= 1;
        return (429, vec![("Retry-After", "0".to_string())], json!({"error": {"code": "TooManyRequests"}}));
    }
    if let Some(c) = w.mailbox_status {
        return (c, vec![], json!({"error": {"code": if c == 404 { "ErrorInvalidUser" } else { "ErrorAccessDenied" }, "message": "made-up"}}));
    }
    let not_found = (404, vec![], json!({"error": {"code": "ErrorItemNotFound"}}));
    let denied = (403, vec![], json!({"error": {"code": "ErrorAccessDenied"}}));
    if rq.method == "POST" && path.ends_with("/sendMail") {
        let (code, retry, body) = w.send_answers.pop_front().unwrap_or((202, None, json!({"__raw": ""})));
        return (code, retry.map(|r| vec![("Retry-After", r)]).unwrap_or_default(), body);
    }
    if rq.method == "GET" && path.ends_with("/mailFolders/SentItems/messages") {
        return w.pages.get("lookup:initial").map(|p| (200, vec![], p.clone())).unwrap_or(not_found);
    }
    // the signed-in account, and the groups it belongs to
    if path == "/v1.0/me" {
        return (200, vec![], w.me.clone());
    }
    if path == "/v1.0/me/memberOf" {
        return match &w.member_of {
            Some(v) => (200, vec![], v.clone()),
            None => denied,
        };
    }
    // groups
    if path == "/v1.0/groups" {
        if w.group_denied {
            return denied;
        }
        let q = keelson_core::path_decode(query);
        let found: Vec<Value> = w.groups.iter().filter(|g| q.contains(&format!("'{}'", g["mail"].as_str().unwrap_or("")))).map(|g| json!({"id": g["id"]})).collect();
        return (200, vec![], json!({"value": found}));
    }
    if let Some(rest) = path.strip_prefix("/v1.0/groups/") {
        if w.group_denied {
            return denied;
        }
        let parts: Vec<String> = rest.split('/').map(keelson_core::path_decode).collect();
        let parts: Vec<&str> = parts.iter().map(|x| x.as_str()).collect();
        let base = format!("/v1.0/groups/{}/threads", parts[0]);
        return match parts.as_slice() {
            [_, "conversations"] => (200, vec![], json!({"value": []})),
            [gid, "threads"] => {
                let all = w.threads.get(*gid).cloned().unwrap_or_default();
                let size = if w.thread_page == 0 { all.len().max(1) } else { w.thread_page };
                let page: usize = query.split('&').find_map(|kv| kv.strip_prefix("page=")).and_then(|p| p.parse().ok()).unwrap_or(0);
                let chunk: Vec<Value> = all.iter().skip(page * size).take(size).cloned().collect();
                let mut out = json!({"value": chunk});
                if (page + 1) * size < all.len() {
                    out["@odata.nextLink"] = json!(format!("http://{}{}?page={}", rq.header("Host").unwrap_or(""), base, page + 1));
                }
                (200, vec![], out)
            }
            [gid, "threads", tid] => w.threads.get(*gid).and_then(|l| l.iter().find(|t| t["id"] == *tid)).map(|t| (200, vec![], t.clone())).unwrap_or(not_found),
            [_, "threads", tid, "posts"] => (200, vec![], json!({"value": w.posts.get(*tid).cloned().unwrap_or_default()})),
            // a post, with its attachments (no bytes) when asked for as an expansion
            [_, "threads", tid, "posts", pid] => w.posts.get(*tid).and_then(|l| l.iter().find(|p| p["id"] == *pid)).map(|p| {
                let mut p = p.clone();
                if query.contains("$expand=attachments") {
                    let list: Vec<Value> = w.attachments.get(*pid).cloned().unwrap_or_default().into_iter().map(|mut a| {
                        a.as_object_mut().unwrap().remove("contentBytes");
                        a.as_object_mut().unwrap().remove("rawText");
                        a
                    }).collect();
                    p["attachments"] = json!(list);
                }
                (200, vec![], p)
            }).unwrap_or(not_found),
            // as real Microsoft answers: the attachments of a post are refused as a sub-resource
            [_, "threads", _, "posts", _, "attachments"] => (403, vec![], json!({"error": {"code": "ErrorAccessDenied"}})),
            // as real Microsoft answers: a post's attachment is refused as a resource...
            [_, "threads", _, "posts", _, "attachments", _] => (403, vec![], json!({"error": {"code": "ErrorAccessDenied"}})),
            // ...and its content is served
            [_, "threads", _, "posts", pid, "attachments", aid, "$value"] => {
                if w.fail_attachments {
                    return (500, vec![], json!({"error": {"code": "ErrorInternalServerError"}}));
                }
                w.attachments.get(*pid).and_then(|l| l.iter().find(|a| a["id"] == *aid)).map(|a| (200, vec![], json!({"__raw": a["rawText"]}))).unwrap_or(not_found)
            }
            _ => not_found,
        };
    }
    // other user mailboxes
    if let Some(rest) = path.strip_prefix("/v1.0/users/").filter(|r| !r.starts_with(MB)) {
        let (enc, rest) = rest.split_once('/').unwrap_or((rest, ""));
        let addr = keelson_core::path_decode(enc);
        if w.denied_users.contains(&addr) {
            return denied;
        }
        if !w.other_users.contains(&addr) {
            return (404, vec![], json!({"error": {"code": "ErrorInvalidUser"}}));
        }
        let parts: Vec<&str> = rest.split('/').collect();
        return match parts.as_slice() {
            ["mailFolders", f, "messages", "delta"] if query.contains("$filter=") => w.pages.get(&format!("{}:{}:initial", addr, f)).map(|p| (200, vec![], p.clone())).unwrap_or(not_found),
            ["mailFolders", "inbox", "messages"] => (200, vec![], json!({"value": [{"id": "m-any"}]})),
            ["mailFolders", f] => (200, vec![], json!({"id": format!("fold-{}", f)})),
            ["messages", id] => w.other.get(&format!("{}/{}", addr, id)).map(|m| (200, vec![], m.clone())).unwrap_or(not_found),
            ["messages", _, "attachments"] => (200, vec![], json!({"value": []})),
            _ => not_found,
        };
    }
    let Some(rest) = path.strip_prefix(&format!("/v1.0/users/{}", MB)) else {
        // a next or delta link
        return w.pages.get(&rq.url).map(|p| (200, vec![], p.clone())).unwrap_or(not_found);
    };
    let parts: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        ["mailFolders", f, "messages", "delta"] if query.contains("$filter=") => w.pages.get(&format!("{}:initial", f)).map(|p| (200, vec![], p.clone())).unwrap_or(not_found),
        ["mailFolders", "inbox", "messages"] => (200, vec![], json!({"value": [{"id": "m-any"}]})),
        ["mailFolders", f] => (200, vec![], json!({"id": format!("fold-{}", f)})),
        ["messages", id] => w.messages.get(*id).map(|m| (200, vec![], m.clone())).unwrap_or(not_found),
        ["messages", id, "attachments"] => {
            let list: Vec<Value> = w.attachments.get(*id).cloned().unwrap_or_default().into_iter().map(|mut a| {
                a.as_object_mut().unwrap().remove("contentBytes");
                a
            }).collect();
            (200, vec![], json!({"value": list}))
        }
        ["messages", id, "attachments", aid] => {
            if w.fail_attachments {
                return (500, vec![], json!({"error": {"code": "ErrorInternalServerError"}}));
            }
            w.attachments.get(*id).and_then(|l| l.iter().find(|a| a["id"] == *aid)).map(|a| (200, vec![], a.clone())).unwrap_or(not_found)
        }
        _ => not_found,
    }
}

pub(crate) fn stub() -> Stub {
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let port = server.server_addr().to_ip().unwrap().port();
    let world: Arc<Mutex<World>> = Arc::default();
    let (s, w) = (server.clone(), world.clone());
    let thread = std::thread::spawn(move || {
        for mut rq in s.incoming_requests() {
            let mut body = String::new();
            let _ = std::io::Read::read_to_string(rq.as_reader(), &mut body);
            let seen = Seen {
                method: rq.method().to_string(),
                url: rq.url().to_string(),
                headers: rq.headers().iter().map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string())).collect(),
                body,
            };
            let ((code, headers, out), delay, gate) = {
                let mut w = w.lock().unwrap();
                w.seen.push(seen.clone());
                let delay = if seen.url.ends_with("/sendMail") { w.send_delay } else { Duration::ZERO };
                let gate = (form(&seen.body, "grant_type") == "refresh_token").then(|| w.refresh_gate.take()).flatten();
                (reply(&mut w, &seen), delay, gate)
            };
            if !delay.is_zero() { std::thread::sleep(delay); }
            if let Some((started, release)) = gate {
                std::thread::spawn(move || {
                    let _ = started.send(());
                    let _ = release.recv_timeout(Duration::from_secs(5));
                    let _ = rq.respond(tiny_http::Response::from_string(out.to_string()).with_status_code(code));
                });
                continue;
            }
            // `{"__raw": text}` is a body sent as it is (a file's content), not JSON
            let body = out.get("__raw").and_then(|r| r.as_str()).map(String::from).unwrap_or_else(|| out.to_string());
            let mut resp = tiny_http::Response::from_string(body).with_status_code(code);
            resp = resp.with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap());
            for (k, v) in headers {
                resp = resp.with_header(tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap());
            }
            let _ = rq.respond(resp);
        }
    });
    Stub { base: format!("http://127.0.0.1:{}", port), world, server, thread: Some(thread) }
}

impl Stub {
    /// App-mode settings as saved before sign-in existed: one `mailbox`, no `auth`.
    pub(crate) fn settings(&self) -> Value {
        json!({"tenant_id": "tenant-1", "client_id": "client-1", "client_secret": SECRET, "mailbox": MAILBOX, "start_date": "2026-11-01",
            "login_url": self.base, "graph_url": format!("{}/v1.0", self.base)})
    }
    /// Sign-in settings with these mailboxes (`{address, kind, group_id}`).
    pub(crate) fn signin_settings(&self, mailboxes: Value) -> Value {
        json!({"auth": "signin", "signin_client_id": "client-made-up", "mailboxes": mailboxes, "start_date": "2026-11-01",
            "login_url": self.base, "graph_url": format!("{}/v1.0", self.base)})
    }
    pub(crate) fn puller(&self) -> MailPuller {
        let mut p = MailPuller::with_settings(self.settings());
        p.max_wait = Duration::from_millis(5);
        p
    }
    /// A link the stand-in serves: its full URL, and the key a page is kept under.
    pub(crate) fn link(&self, name: &str) -> (String, String) {
        let path = format!("/v1.0/links/{}", name);
        (format!("{}{}", self.base, path), path)
    }
    pub(crate) fn w(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }
    /// A delta page: these entries, then a next link or a delta link.
    pub(crate) fn page(&self, key: &str, entries: Vec<Value>, next: Option<&str>, delta: Option<&str>) {
        let mut p = json!({"value": entries});
        if let Some(n) = next {
            p["@odata.nextLink"] = json!(self.link(n).0);
        }
        if let Some(d) = delta {
            p["@odata.deltaLink"] = json!(self.link(d).0);
        }
        let key = if key.ends_with(":initial") { key.to_string() } else { self.link(key).1 };
        self.w().pages.insert(key, p);
    }
    /// Adds a message to the mailbox and returns how it shows in a delta page.
    pub(crate) fn message(&self, id: &str, folder: &str, subject: &str) -> Value {
        let full = json!({
            "id": id, "subject": subject, "bodyPreview": format!("{} (preview)", subject),
            "from": {"emailAddress": {"name": "Ana Buyer", "address": "Ana.Buyer@example.test"}},
            "toRecipients": [{"emailAddress": {"name": "Shared", "address": MAILBOX}}, {"emailAddress": {"address": "sales@example.test"}}],
            "ccRecipients": [{"emailAddress": {"address": "boss@example.test"}}],
            "receivedDateTime": "2026-11-30T01:00:00Z", "sentDateTime": "2026-11-30T00:59:00Z",
            "conversationId": "conv-1", "internetMessageId": format!("<{}@example.test>", id),
            "webLink": format!("https://outlook.example.test/owa/?ItemID={}", id), "hasAttachments": false,
            "parentFolderId": format!("fold-{}", folder),
            "body": {"contentType": "text", "content": format!("Hello, about {}.", subject)},
            "internetMessageHeaders": [{"name": "List-Id", "value": "<news.example.test>"}],
        });
        self.w().messages.insert(id.into(), full.clone());
        let mut shown = full;
        let o = shown.as_object_mut().unwrap();
        o.remove("body");
        o.remove("internetMessageHeaders");
        shown
    }
    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.w().seen.clone()
    }
}

/// A message in `address` (the main mailbox, or another one the stand-in serves), as a delta page shows it.
pub(crate) fn message_in(s: &Stub, address: &str, id: &str, folder: &str, subject: &str) -> Value {
    let shown = s.message(id, folder, subject);
    if address != MAILBOX {
        let full = s.w().messages.remove(id).unwrap();
        s.w().other.insert(format!("{}/{}", address, id), full);
    }
    shown
}

pub(crate) fn removed_entry(id: &str) -> Value {
    json!({"@odata.type": "#microsoft.graph.message", "id": id, "@removed": {"reason": "deleted"}})
}

pub(crate) fn app() -> App {
    let (db, contract) = open(CONTRACT);
    #[derive(Default)]
    struct Mem(RefCell<HashMap<String, Vec<u8>>>);
    impl keelson_core::files::FileStore for Mem {
        fn put(&self, id: &str, b: &[u8]) -> Result<(), String> {
            self.0.borrow_mut().insert(id.into(), b.to_vec());
            Ok(())
        }
        fn get(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(self.0.borrow().get(id).cloned())
        }
        fn delete(&self, id: &str) -> Result<(), String> {
            self.0.borrow_mut().remove(id);
            Ok(())
        }
    }
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: Some(Rc::new(Mem::default())) }
}

/// Pulls until the puller says nothing more is waiting.
pub(crate) fn sync(app: &App, p: &MailPuller) -> Result<Report, String> {
    let mut all = Report::default();
    for _ in 0..20 {
        let (r, more) = connectors::pull_with(app, "Mail", p).map_err(|e| e.2)?;
        all.add(r);
        if !more {
            return Ok(all);
        }
    }
    panic!("never finished");
}

pub(crate) fn mail(app: &App, pid: &str) -> Value {
    let it = connectors::item(&app.db, "Mail", pid).unwrap().expect("item kept");
    keelson_core::get_one(&app.db, "Mail", it.record_id.as_deref().expect("has a record")).unwrap()
}

pub(crate) fn mails(app: &App) -> usize {
    handle(&app.db, &app.contract, &root(), "GET", "/api/v1/records/Mail", "").unwrap().1["items"].as_array().unwrap().len()
}

fn audits(app: &App) -> i64 {
    app.db.query_row("SELECT COUNT(*) FROM _audit WHERE entity = 'Mail'", params![], |r| r.get(0)).unwrap()
}

/// Inbox m-1 (paged: m-1, then m-2) and Sent Items m-3, each ending on a delta link.
pub(crate) fn mailbox(s: &Stub) {
    let (m1, m2, m3) = (s.message("m-1", "inbox", "Quote request"), s.message("m-2", "inbox", "Order"), s.message("m-3", "sentitems", "Our quotation"));
    s.page("inbox:initial", vec![m1], Some("inbox-2"), None);
    s.page("inbox-2", vec![m2], None, Some("inbox-d1"));
    s.page("sentitems:initial", vec![m3], None, Some("sent-d1"));
    s.page("inbox-d1", vec![], None, Some("inbox-d2"));
    s.page("sent-d1", vec![], None, Some("sent-d2"));
}

// ---- syncing

#[test]
fn a_first_sync_reads_both_folders_page_by_page_and_a_second_writes_nothing() {
    let s = stub();
    mailbox(&s);
    let app = app();
    let p = s.puller();
    let r = sync(&app, &p).unwrap();
    assert_eq!((r.created, r.failed.len()), (3, 0), "{:?}", r);
    let m1 = mail(&app, "m-1");
    assert_eq!((m1["subject"].as_str(), m1["direction"].as_str(), m1["at"].as_str()), (Some("Quote request"), Some("IN"), Some("2026-11-30T01:00:00Z")));
    assert_eq!(m1["sender"], "ana.buyer@example.test");
    assert_eq!(m1["sender_name"], "Ana Buyer");
    assert_eq!(m1["to"], "shared@example.test, sales@example.test");
    assert_eq!(m1["cc"], "boss@example.test");
    assert_eq!(m1["body"], "Hello, about Quote request.");
    assert_eq!((m1["list"].as_bool(), m1["auto"].as_bool(), m1["removed"].as_bool()), (Some(true), Some(false), Some(false)));
    assert_eq!(m1["message_id"], "<m-1@example.test>");
    let m3 = mail(&app, "m-3");
    assert_eq!((m3["direction"].as_str(), m3["at"].as_str()), (Some("OUT"), Some("2026-11-30T00:59:00Z")), "sent time in Sent Items");
    // the saved links: each folder's delta link, and no secret or token anywhere
    let pos = connectors::position(&app.db, "Mail").unwrap();
    assert_eq!(pos["inbox"], s.link("inbox-d1").0);
    assert_eq!(pos["sentitems"], s.link("sent-d1").0);
    assert_eq!((pos["inbox.state"].as_str(), pos["sentitems.state"].as_str()), ("delta", "delta"));
    assert!(pos.values().all(|v| !v.contains(SECRET) && !v.contains("tok-")), "{:?}", pos);

    // what the requests carried
    let seen = s.seen();
    let token = seen.iter().find(|r| r.method == "POST").unwrap();
    assert!(token.body.contains("grant_type=client_credentials") && token.body.contains("scope=https%3A%2F%2Fgraph.microsoft.com%2F.default"), "{}", token.body);
    let first = seen.iter().find(|r| r.url.contains("/mailFolders/inbox/messages/delta")).unwrap();
    assert!(first.url.contains(&format!("$select={}", m365::SELECT)), "{}", first.url);
    assert!(first.url.contains("$filter=receivedDateTime%20ge%202026-11-01T00:00:00Z"), "{}", first.url);
    let prefer = first.header("Prefer").unwrap();
    assert!(prefer.contains("IdType=\"ImmutableId\"") && prefer.contains("outlook.body-content-type=\"text\""), "{}", prefer);
    assert_eq!(first.header("Authorization"), Some("Bearer tok-1"));
    assert!(seen.iter().filter(|r| r.url.contains("/messages/delta")).count() == 2, "the filter only on each folder's first request");
    assert_eq!(s.w().tokens_issued, 1, "one token, kept");

    // again: the delta links say nothing changed
    let before = audits(&app);
    let r = sync(&app, &p).unwrap();
    assert_eq!((r.created, r.updated, r.removed), (0, 0, 0), "{:?}", r);
    assert_eq!(audits(&app), before);
    let pos = connectors::position(&app.db, "Mail").unwrap();
    assert_eq!((pos["inbox"].clone(), pos["sentitems"].clone()), (s.link("inbox-d2").0, s.link("sent-d2").0));
}

#[test]
fn a_changed_message_updates_only_from_fields_and_a_removed_one_is_kept() {
    let s = stub();
    mailbox(&s);
    let app = app();
    let p = s.puller();
    sync(&app, &p).unwrap();
    let cust = handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Customer", &json!({"name": "Example Trading"}).to_string()).unwrap().1;
    let id = mail(&app, "m-1")["id"].as_str().unwrap().to_string();
    handle(&app.db, &app.contract, &root(), "PATCH", &format!("/api/v1/records/Mail/{}", id), &json!({"customer": cust["id"]}).to_string()).unwrap();
    // the subject changes at the source (say, a category or a correction)
    let changed = s.message("m-1", "inbox", "Quote request (urgent)");
    s.page("inbox-d1", vec![changed], None, Some("inbox-d2"));
    let r = sync(&app, &p).unwrap();
    assert_eq!(r.updated, 1, "{:?}", r);
    let m1 = mail(&app, "m-1");
    assert_eq!((m1["subject"].as_str(), m1["customer"].clone()), (Some("Quote request (urgent)"), cust["id"].clone()));
    // then deleted for good
    s.w().messages.remove("m-1");
    s.page("inbox-d2", vec![removed_entry("m-1")], None, Some("inbox-d3"));
    s.page("sent-d2", vec![], None, Some("sent-d3"));
    let r = sync(&app, &p).unwrap();
    assert_eq!(r.removed, 1, "{:?}", r);
    assert_eq!(mails(&app), 3, "kept");
    assert_eq!(mail(&app, "m-1")["removed"], true);
    assert_eq!(mail(&app, "m-1")["customer"], cust["id"]);
}

#[test]
fn a_message_moved_between_folders_stays_one_record() {
    let s = stub();
    mailbox(&s);
    let app = app();
    let p = s.puller();
    sync(&app, &p).unwrap();
    // m-2 is moved from the Inbox to Sent Items: gone from one delta, new in the other, same immutable id
    let moved = s.message("m-2", "sentitems", "Order");
    s.page("inbox-d1", vec![removed_entry("m-2")], None, Some("inbox-d2"));
    s.page("sent-d1", vec![moved], None, Some("sent-d2"));
    let r = sync(&app, &p).unwrap();
    assert_eq!((r.created, r.removed), (0, 0), "{:?}", r);
    assert_eq!(mails(&app), 3);
    assert_eq!(mail(&app, "m-2")["removed"], false);
    assert_eq!(mail(&app, "m-2")["direction"], "OUT");
    // m-3 is moved to Deleted Items: that is a removal
    let mut gone = s.message("m-3", "deleteditems", "Our quotation");
    gone["parentFolderId"] = json!("fold-deleteditems");
    s.w().messages.insert("m-3".into(), gone);
    s.page("inbox-d2", vec![], None, Some("inbox-d3"));
    s.page("sent-d2", vec![removed_entry("m-3")], None, Some("sent-d3"));
    let r = sync(&app, &p).unwrap();
    assert_eq!(r.removed, 1, "{:?}", r);
    assert_eq!(mail(&app, "m-3")["removed"], true);
}

pub(crate) fn attachment(id: &str, kind: &str, name: &str, size: u64, inline: bool, content: Option<&str>) -> Value {
    let mut a = json!({"@odata.type": format!("#microsoft.graph.{}", kind), "id": id, "name": name, "contentType": "text/plain", "size": size, "isInline": inline});
    if let Some(c) = content {
        a["contentBytes"] = json!(keelson_core::assets::base64(c.as_bytes()));
        a["rawText"] = json!(c);
    }
    a
}

#[test]
fn attachments_are_kept_named_or_retried() {
    let s = stub();
    let mut m1 = s.message("m-1", "inbox", "With files");
    m1["hasAttachments"] = json!(true);
    s.w().messages.get_mut("m-1").unwrap()["hasAttachments"] = json!(true);
    s.w().attachments.insert(
        "m-1".into(),
        vec![
            attachment("a-1", "fileAttachment", "terms.txt", 13, false, Some("made-up terms")),
            attachment("a-2", "fileAttachment", "big.zip", 30 * 1024 * 1024, false, None),
            attachment("a-3", "fileAttachment", "logo.png", 100, true, Some("png")),
            attachment("a-4", "itemAttachment", "Forwarded note", 2000, false, None),
            attachment("a-5", "referenceAttachment", "shared.docx", 0, false, None),
        ],
    );
    s.page("inbox:initial", vec![m1], None, Some("inbox-d1"));
    s.page("sentitems:initial", vec![], None, Some("sent-d1"));
    let app = app();
    let p = s.puller();
    sync(&app, &p).unwrap();
    let m = mail(&app, "m-1");
    let files = m["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "only the file attachment under the cap, not inline: {}", m["files"]);
    assert_eq!(files[0]["name"], "terms.txt");
    assert_eq!(m["file_names"], "terms.txt, big.zip, logo.png, Forwarded note, shared.docx");
    assert!(!s.seen().iter().any(|r| r.url.ends_with("/attachments/a-2")), "a file over the cap is not downloaded");

    // a new mail whose attachments cannot be read: it fails, nothing is saved without them
    let mut m2 = s.message("m-2", "inbox", "Files later");
    m2["hasAttachments"] = json!(true);
    s.w().messages.get_mut("m-2").unwrap()["hasAttachments"] = json!(true);
    s.w().attachments.insert("m-2".into(), vec![attachment("b-1", "fileAttachment", "po.txt", 9, false, Some("made-up"))]);
    s.w().fail_attachments = true;
    s.page("inbox-d1", vec![m2], None, Some("inbox-d2"));
    s.page("sent-d1", vec![], None, Some("sent-d2"));
    let r = sync(&app, &p).unwrap();
    assert_eq!((r.created, r.failed.len()), (0, 1), "{:?}", r);
    assert!(r.failed[0].1.contains("500"), "{:?}", r.failed);
    let it = connectors::item(&app.db, "Mail", "m-2").unwrap().unwrap();
    assert!(it.record_id.is_none() && it.error.is_some());
    // the next pull asks for it again, by id, before the next batch
    s.w().fail_attachments = false;
    s.page("inbox-d2", vec![], None, Some("inbox-d3"));
    s.page("sent-d2", vec![], None, Some("sent-d3"));
    let r = sync(&app, &p).unwrap();
    assert_eq!((r.created, r.failed.len()), (1, 0), "{:?}", r);
    assert_eq!(mail(&app, "m-2")["files"][0]["name"], "po.txt");
    assert!(connectors::item(&app.db, "Mail", "m-2").unwrap().unwrap().error.is_none());
}

#[test]
fn a_changed_message_already_filed_does_not_read_its_attachments_again() {
    let s = stub();
    let mut m1 = s.message("m-1", "inbox", "With files");
    m1["hasAttachments"] = json!(true);
    s.w().messages.get_mut("m-1").unwrap()["hasAttachments"] = json!(true);
    s.w().attachments.insert("m-1".into(), vec![attachment("a-1", "fileAttachment", "terms.txt", 13, false, Some("made-up terms"))]);
    s.page("inbox:initial", vec![m1], None, Some("inbox-d1"));
    s.page("sentitems:initial", vec![], None, Some("sent-d1"));
    let app = app();
    let p = s.puller();
    sync(&app, &p).unwrap();
    let before = mail(&app, "m-1");
    assert_eq!(before["files"][0]["name"], "terms.txt");
    // marked read at the source: delta gives it again
    let mut again = s.message("m-1", "inbox", "With files (read)");
    again["hasAttachments"] = json!(true);
    s.w().messages.get_mut("m-1").unwrap()["hasAttachments"] = json!(true);
    s.page("inbox-d1", vec![again], None, Some("inbox-d2"));
    s.page("sent-d1", vec![], None, Some("sent-d2"));
    let asked = s.seen().len();
    let r = sync(&app, &p).unwrap();
    assert_eq!(r.updated, 1, "{:?}", r);
    assert!(!s.seen()[asked..].iter().any(|r| r.url.contains("/attachments")), "no attachment request for a filed message");
    let after = mail(&app, "m-1");
    assert_eq!(after["subject"], "With files (read)");
    assert_eq!(after["files"], before["files"], "the files stay");
    assert_eq!(after["file_names"], "terms.txt");
}

#[test]
fn a_sender_without_a_usable_address_is_kept_by_name() {
    let s = stub();
    let mut m = s.message("m-1", "inbox", "From inside");
    let full = {
        let mut w = s.w();
        let f = w.messages.get_mut("m-1").unwrap();
        f["from"] = json!({"emailAddress": {"name": "Internal Person", "address": "/O=EXCHANGELABS/OU=EXCHANGE ADMINISTRATIVE GROUP/CN=RECIPIENTS/CN=MADEUP"}});
        f["toRecipients"] = json!([{"emailAddress": {"name": "Odd", "address": "/O=EXCHANGELABS/CN=ODD"}}, {"emailAddress": {"address": "Sales@Example.test"}}]);
        f["ccRecipients"] = json!([{"emailAddress": {"name": "No address"}}]);
        f.clone()
    };
    m["from"] = full["from"].clone();
    s.page("inbox:initial", vec![m], None, Some("inbox-d1"));
    s.page("sentitems:initial", vec![], None, Some("sent-d1"));
    let app = app();
    let r = sync(&app, &s.puller()).unwrap();
    assert_eq!((r.created, r.failed.len()), (1, 0), "{:?}", r);
    let rec = mail(&app, "m-1");
    assert!(rec["sender"].is_null());
    assert_eq!(rec["sender_name"], "Internal Person");
    assert_eq!(rec["to"], "sales@example.test");
    assert!(rec["cc"].is_null());
}

#[test]
fn throttling_is_waited_out_and_a_401_gets_a_new_token_once() {
    let s = stub();
    mailbox(&s);
    let app = app();
    let p = s.puller();
    s.w().throttle_next = 2;
    s.w().unauthorized_next = 1;
    let r = sync(&app, &p).unwrap();
    assert_eq!(r.created, 3);
    let seen = s.seen();
    assert_eq!(s.w().tokens_issued, 2, "the 401 dropped the token and a new one was got");
    assert!(seen.iter().any(|r| r.header("Authorization") == Some("Bearer tok-2")));
    // throttled for longer than the tries: the pull fails and the position stays
    let before = connectors::position(&app.db, "Mail").unwrap();
    s.w().throttle_next = 100;
    let e = connectors::pull_with(&app, "Mail", &p).unwrap_err();
    assert!(e.2.contains("throttled"), "{}", e.2);
    assert_eq!(connectors::position(&app.db, "Mail").unwrap(), before);
    assert_eq!(s.w().throttle_next, 100 - p.tries, "it gave up after its tries");
    // a 401 again after a new token: no third try
    s.w().throttle_next = 0;
    s.w().unauthorized_next = 2;
    let issued = s.w().tokens_issued;
    let e = connectors::pull_with(&app, "Mail", &p).unwrap_err();
    assert!(e.2.contains("401"), "{}", e.2);
    assert_eq!(s.w().tokens_issued, issued + 1, "one new token, once");
    assert_eq!(connectors::position(&app.db, "Mail").unwrap(), before);
}

#[test]
fn an_older_mail_moved_out_of_a_folder_is_not_brought_in() {
    let s = stub();
    mailbox(&s);
    let app = app();
    let p = s.puller();
    sync(&app, &p).unwrap();
    // a message from before the start date, never synced, moved from the Inbox to an archive folder
    let mut old = s.message("m-old", "archive", "Last year");
    old["receivedDateTime"] = json!("2025-06-01T00:00:00Z");
    s.w().messages.insert("m-old".into(), old);
    s.page("inbox-d1", vec![removed_entry("m-old")], None, Some("inbox-d2"));
    let r = sync(&app, &p).unwrap();
    assert_eq!((r.created, r.skipped), (0, 1), "{:?}", r);
    assert_eq!(mails(&app), 3);
}

#[test]
fn no_start_date_no_sync() {
    let s = stub();
    mailbox(&s);
    let app = app();
    let mut settings = s.settings();
    settings.as_object_mut().unwrap().remove("start_date");
    let p = MailPuller::with_settings(settings);
    let e = connectors::pull_with(&app, "Mail", &p).unwrap_err();
    assert!(e.2.contains("no start date"), "{}", e.2);
    assert!(s.seen().is_empty(), "nothing was asked of Microsoft");
    assert_eq!(mails(&app), 0);
}

#[test]
fn check_connection_says_which_step_failed_and_never_the_secret() {
    let s = stub();
    let p = s.puller();
    let ok = p.check_connection("Mail").unwrap();
    assert!(ok.starts_with("Connected") && ok.contains(MAILBOX), "{}", ok);
    let mut said = vec![ok];
    for (code, want) in [
        (90002, "the tenant id was not found"),
        (700016, "the client id (application id) was not found"),
        (7000215, "the client secret is wrong or has expired"),
    ] {
        // the service's own description is never passed on (here it even repeats the secret)
        s.w().token_error = Some(json!({"error": "invalid_request", "error_codes": [code], "error_description": format!("AADSTS{}: made-up text {}", code, SECRET)}));
        let e = s.puller().check_connection("Mail").unwrap_err();
        assert!(e.starts_with("Sign-in failed") && e.contains(want), "{}", e);
        said.push(e);
    }
    s.w().token_error = None;
    for (status, want) in [(404, "was not found. Check the mailbox address"), (403, "Mail.Read")] {
        s.w().mailbox_status = Some(status);
        let e = s.puller().check_connection("Mail").unwrap_err();
        assert!(e.starts_with("Signed in, but") && e.contains(want), "{}", e);
        said.push(e);
    }
    for text in &said {
        assert!(!text.contains(SECRET) && !text.contains("tok-"), "{}", text);
    }
    assert!(!format!("{:?}", m365::Settings::parse(&s.settings()).unwrap()).contains(SECRET), "the settings never print their secret");
}

#[test]
fn the_body_is_cut_at_64_kb_on_a_character_boundary() {
    let s = stub();
    let mut m = s.message("m-1", "inbox", "Long");
    m["body"] = json!({"contentType": "text", "content": "é".repeat(40_000)});
    let f = m365::facts_of("inbox", &m);
    let text = f["text"].as_str().unwrap();
    assert!(text.len() <= 64 * 1024 && text.len() > 64 * 1024 - 2, "{}", text.len());
    assert!(text.chars().all(|c| c == 'é'));
}

// ---- settings, the contract, the build that does not sync, ingest

#[test]
fn settings_are_read_from_a_private_file() {
    let dir = std::env::temp_dir().join(format!("keelson-m365-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(dir.join("connectors")).unwrap();
    assert_eq!(m365::load(&dir, "Mail").unwrap(), None, "no file yet");
    let path = m365::settings_path(&dir, "Mail");
    std::fs::write(&path, json!({"tenant_id": "tenant-1", "client_id": "client-1", "client_secret": SECRET, "mailbox": MAILBOX, "start_date": "2026-11-01"}).to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let e = m365::load(&dir, "Mail").unwrap_err();
        assert!(e.contains("0600") && !e.contains(SECRET), "{}", e);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let s = m365::load(&dir, "Mail").unwrap().unwrap();
    assert_eq!((s.mailboxes[0].address.as_str(), s.mailboxes[0].bare_ids, s.start_date.as_deref()), (MAILBOX, true, Some("2026-11-01")), "a single `mailbox` from before keeps its ids");
    assert!(matches!(s.auth, m365::Auth::App { .. }), "no `auth`: app");
    std::fs::write(&path, json!({"tenant_id": "t", "client_id": "c", "mailbox": MAILBOX}).to_string()).unwrap();
    assert!(m365::load(&dir, "Mail").unwrap_err().contains("missing client_secret"));
    assert!(m365::load(&dir, "../x").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_contract_validates_without_a_puller_and_this_build_does_not_sync() {
    let app = app();
    let e = connectors::pull_once(&app, "Mail").unwrap_err();
    assert_eq!((e.0, e.1), (501, "connector_not_synced"));
    assert!(e.2.contains("this build does not sync `microsoft365.mail`"), "{}", e.2);
    // and the options are checked by the description
    let bad = CONTRACT.replace("folders: [inbox, sent]", "folders: [junk]");
    let errs = keelson_core::changes::parse_and_check(&bad).unwrap_err().join("\n");
    assert!(errs.contains("Mail.source: `folders` must be a list of inbox and sent"), "{}", errs);
}

#[test]
fn ingest_works_in_the_shipped_binary_for_microsoft365_mail() {
    let dir = std::env::temp_dir().join(format!("keelson-m365-ingest-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("contract.yaml"), CONTRACT).unwrap();
    std::fs::write(dir.join("po.txt"), "made-up order").unwrap();
    let changes = json!([
        {"id": "old-1", "facts": {"subject": "Old quote", "from": "ana.buyer@example.test", "at": "2026-10-01T09:00:00+08:00", "direction": "IN", "has_attachments": true,
            "auto_reply": false, "list_mail": false, "attachments": [{"path": "po.txt", "mime": "text/plain"}], "attachment_names": "po.txt"}},
        {"id": "old-2", "facts": {"subject": "Old reply", "at": "2026-10-01T10:00:00Z", "direction": "OUT", "has_attachments": false, "auto_reply": false, "list_mail": false}}
    ]);
    std::fs::write(dir.join("changes.json"), changes.to_string()).unwrap();
    let args: Vec<String> = ["ingest", "Mail", dir.join("changes.json").to_str().unwrap(), "--contract", dir.join("contract.yaml").to_str().unwrap(), "--db", dir.join("k.db").to_str().unwrap()]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = crate::connector_cli::run(&args).unwrap();
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["created"].as_i64(), Some(2), "{}", out);
    let again: Value = serde_json::from_str(&crate::connector_cli::run(&args).unwrap()).unwrap();
    assert_eq!(again["unchanged"].as_i64(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}
