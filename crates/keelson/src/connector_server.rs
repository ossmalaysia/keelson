//! Connectors on the native server: private settings, the sync loop, status
//! kept across restarts, and alerts. REST and MCP reach it through
//! keelson_core::connectors::service (scopes are checked there).
//!
//! Files, in `<data dir>/connectors/` (a private folder, each file 0600 and
//! written atomically):
//! - `<Entity>.json`: the settings (with the secret); never returned.
//! - `<Entity>.status.json`: the last run, totals, alert state; no secret.
//! - `<Entity>.lock`: held while a sync of the entity runs, by the loop,
//!   "sync now" and `keelson connector ingest` alike, so they never overlap.
//!
//! The loop runs in `keelson serve` with a SQLite database only: with
//! PostgreSQL several servers may share one database, and the lock is a file
//! on one machine.
use crate::connector_m365::{self as m365, MailPuller};
use crate::remote_access;
use keelson_core::connectors::sending;
use keelson_core::connectors::{self, service::Host, Puller, Report};
use keelson_core::remote_access::Refusal;
use keelson_core::App;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

mod jobs;

/// Sync failing this long tells the admins.
pub const ALERT_AFTER_MS: u64 = 15 * 60 * 1000;
/// Default and least minutes between runs.
pub const DEFAULT_INTERVAL: u64 = 2;
/// At most this many pulls (pages) in one run; the rest waits for the next.
const MAX_PULLS: usize = 500;
/// At most this many failed items are listed in the status.
const FAILED_LISTED: usize = 20;
/// The settings a caller may change. `login_url` and `graph_url` (tests
/// only) are never taken from a request.
const SETTABLE: [&str; 12] = ["send_from", "auth", "mailboxes", "signin_client_id", "signin_tenant", "tenant_id", "client_id", "client_secret", "mailbox", "start_date", "interval_minutes", "enabled"];
/// Never taken from a request: the test addresses, and the sign-in itself
/// (only a sign-in makes one).
const IGNORED: [&str; 3] = ["login_url", "graph_url", "refresh_token"];

fn bad(msg: impl Into<String>) -> Refusal {
    (400, "invalid_settings", msg.into())
}

fn send_only(edef: &Value) -> bool {
    sending::connector_of(edef) == Some(m365::NAME) && connectors::source_of(edef).is_none()
}

fn signin_reason(error: Option<&str>) -> Option<&str> {
    error?.strip_prefix(m365::RECONNECT)?.strip_prefix(" (")?.strip_suffix(')')
        .filter(|why| !why.is_empty() && *why != "Microsoft no longer accepts the saved sign-in")
}

fn sign_in_id(token: Option<&Value>) -> Option<&Value> {
    token.map(|t| &t["connected_at"])
}

/// What the status file keeps.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct State {
    pub last_run: Option<String>,
    pub last_success: Option<String>,
    pub last_error: Option<String>,
    pub last_counts: Option<Value>,
    pub totals: [u64; 4],
    pub failing_since: Option<u64>,
    pub failing_alerted: bool,
    pub had_failed_items: bool,
    pub next_run: Option<u64>,
    /// The saved sign-in was refused: someone must sign in again.
    pub reconnect_needed: bool,
    /// Resume eligible approved emails after a send-only sign-in recovers.
    pub resend_pending: bool,
}

impl State {
    fn parse(v: &Value) -> State {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
        let t = |k: &str| v.pointer(&format!("/totals/{}", k)).and_then(|x| x.as_u64()).unwrap_or(0);
        State {
            last_run: s("last_run"),
            last_success: s("last_success"),
            last_error: s("last_error"),
            last_counts: v.get("last_counts").filter(|c| c.is_object()).cloned(),
            totals: [t("created"), t("updated"), t("removed"), t("failed")],
            failing_since: v.get("failing_since").and_then(|x| x.as_u64()),
            failing_alerted: v.get("failing_alerted").and_then(|x| x.as_bool()).unwrap_or(false),
            had_failed_items: v.get("had_failed_items").and_then(|x| x.as_bool()).unwrap_or(false),
            next_run: v.get("next_run").and_then(|x| x.as_u64()),
            reconnect_needed: v.get("reconnect_needed").and_then(|x| x.as_bool()).unwrap_or(false),
            resend_pending: v.get("resend_pending").and_then(Value::as_bool).unwrap_or(false),
        }
    }
    fn value(&self) -> Value {
        json!({
            "last_run": self.last_run, "last_success": self.last_success, "last_error": self.last_error, "last_counts": self.last_counts,
            "totals": {"created": self.totals[0], "updated": self.totals[1], "removed": self.totals[2], "failed": self.totals[3]},
            "failing_since": self.failing_since, "failing_alerted": self.failing_alerted, "had_failed_items": self.had_failed_items, "next_run": self.next_run,
            "reconnect_needed": self.reconnect_needed,
            "resend_pending": self.resend_pending,
        })
    }
}

struct Inner {
    dir: PathBuf,
    db: String,
    contract: String,
    mail: MailPuller,
    delivery: connectors::sending::Delivery,
    running: Mutex<HashSet<String>>,
    /// Sign-ins in progress or just ended, per entity (kept in memory: a page
    /// reload asks again; a restart forgets them, and the person starts again).
    signins: Mutex<HashMap<String, SignIn>>,
    /// One read-modify-write of settings or status, or new sign-in, at a time.
    settings_lock: Mutex<()>,
    send_checks: Mutex<HashMap<String, u64>>,
    jobs: jobs::Jobs,
}

/// A sign-in (device code) of one entity.
#[derive(Clone, Debug)]
struct SignIn {
    state: &'static str,
    user_code: String,
    verification_uri: String,
    expires_at: u64,
    interval: u64,
    admin: bool,
    sends: bool,
    message: Option<String>,
    account: Option<Value>,
    generation: u64,
}

impl SignIn {
    fn view(&self) -> Value {
        let mut v = json!({"state": self.state, "admin": self.admin});
        match self.state {
            "waiting" => {
                v["user_code"] = json!(self.user_code);
                v["verification_uri"] = json!(self.verification_uri);
                v["expires_at"] = json!(keelson_core::iso(self.expires_at));
                v["interval"] = json!(self.interval);
            }
            "failed" => v["message"] = json!(self.message),
            _ => v["account"] = self.account.clone().unwrap_or(Value::Null),
        }
        v
    }
}

/// The connector service of one server.
#[derive(Clone)]
pub struct Manager(Arc<Inner>);

/// Held while a sync of an entity runs (in this process and, by the lock
/// file, in any other on this machine).
pub struct RunGuard {
    inner: Arc<Inner>,
    entity: String,
    _file: Option<std::fs::File>,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.inner.running.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.entity);
    }
}

impl Manager {
    pub fn new(contract: &str, db: &str) -> Manager {
        let data = remote_access::Paths::for_server(contract, db).dir;
        Manager::with_puller(contract, db, MailPuller::from_dir(data))
    }

    /// With a puller of the caller's (tests shorten its waits); it must read
    /// the same data folder.
    pub fn with_puller(contract: &str, db: &str, mail: MailPuller) -> Manager {
        Self::with_delivery(contract, db, mail, connectors::sending::Delivery::default())
    }

    pub fn for_server(contract: &str, db: &str, delivery: connectors::sending::Delivery) -> Manager {
        let data = remote_access::Paths::for_server(contract, db).dir;
        Self::with_delivery(contract, db, MailPuller::from_dir(data), delivery)
    }

    fn with_delivery(contract: &str, db: &str, mail: MailPuller, delivery: connectors::sending::Delivery) -> Manager {
        let data = remote_access::Paths::for_server(contract, db).dir;
        Manager(Arc::new(Inner {
            dir: data.join("connectors"),
            mail,
            delivery,
            db: db.into(),
            contract: contract.into(),
            running: Mutex::default(),
            signins: Mutex::default(),
            settings_lock: Mutex::default(),
            send_checks: Mutex::default(),
            jobs: jobs::Jobs::default(),
        }))
    }

    fn data_dir(&self) -> &Path {
        self.0.dir.parent().unwrap_or(Path::new("."))
    }

    pub fn mail(&self) -> &MailPuller {
        &self.0.mail
    }
    fn status_path(&self, ent: &str) -> PathBuf {
        self.0.dir.join(format!("{}.status.json", ent))
    }

    /// The puller this build has for a connector.
    fn puller(&self, connector: &str) -> Option<&dyn Puller> {
        (connector == self.mail().connector()).then_some(self.mail() as &dyn Puller)
    }

    fn postgres(&self) -> bool {
        crate::backends::is_postgres_url(&self.0.db)
    }

    fn raw(&self, ent: &str) -> Result<Option<Value>, Refusal> {
        m365::read_raw(self.data_dir(), ent).map_err(|e| (500, "settings_unreadable", e))
    }

    pub fn state(&self, ent: &str) -> State {
        std::fs::read(self.status_path(ent)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(|v| State::parse(&v)).unwrap_or_default()
    }

    fn save_state(&self, ent: &str, st: &State) -> Result<(), Refusal> {
        remote_access::ensure_dir(&self.0.dir).map_err(|_| (500, "state_unwritable", "cannot prepare the private connectors folder".into()))?;
        remote_access::write_private(&self.status_path(ent), &st.value().to_string()).map_err(|_| (500, "state_unwritable", "cannot save the connector status".into()))
    }

    /// Takes the run lock of an entity, or says a sync is running.
    pub fn guard(&self, ent: &str) -> Result<RunGuard, Refusal> {
        let busy = || (409, "sync_running", format!("a sync of {} is running; try again when it has finished", ent));
        if !self.0.running.lock().unwrap_or_else(|e| e.into_inner()).insert(ent.to_string()) {
            return Err(busy());
        }
        let file = remote_access::ensure_dir(&self.0.dir)
            .map_err(|_| (500, "state_unwritable", "cannot prepare the private connectors folder".to_string()))
            .and_then(|_| remote_access::file_lock(&self.0.dir.join(format!("{}.lock", ent)), true).map_err(|_| busy()));
        match file {
            Ok(f) => Ok(RunGuard { inner: self.0.clone(), entity: ent.to_string(), _file: Some(f) }),
            Err(e) => {
                self.0.running.lock().unwrap_or_else(|e| e.into_inner()).remove(ent);
                Err(e)
            }
        }
    }

    fn running(&self, ent: &str) -> bool {
        match self.guard(ent) {
            Ok(_) => false,
            Err(e) => e.1 == "sync_running",
        }
    }

    /// Why this entity does not sync now, if it does not.
    fn blocked(&self, ent: &str, connector: &str, raw: &Option<Value>) -> Option<String> {
        if self.puller(connector).is_none() {
            return Some(format!("this build does not sync `{}`", connector));
        }
        if self.postgres() {
            return Some("connectors sync only with a SQLite database on one server; with PostgreSQL several servers may share the data".into());
        }
        let Some(raw) = raw else {
            return Some(match m365::target_of(&json!({})) {
                Err(e) => e,
                Ok(_) => "not set up yet: sign in with Microsoft".into(),
            });
        };
        if m365::auth_mode(raw) == "signin" {
            if let Err(e) = m365::target_of(raw) {
                return Some(e);
            }
            if self.0.mail.signed_in(ent).ok().flatten().is_none() {
                return Some("not connected: sign in with Microsoft".into());
            }
            if self.state(ent).reconnect_needed {
                return Some(format!("{}: Microsoft no longer accepts the saved sign-in", m365::RECONNECT));
            }
        } else if let Err(e) = m365::Settings::parse(raw) {
            return Some(format!("settings incomplete: {}", e.trim_start_matches("the connector settings are ")));
        }
        if m365::mailboxes_of(raw).is_empty() {
            return Some("no mailbox chosen yet".into());
        }
        if raw.get("start_date").and_then(|d| d.as_str()).filter(|d| !d.trim().is_empty()).is_none() {
            return Some("no start date: nothing is read until one is set".into());
        }
        if raw.get("enabled").and_then(|e| e.as_bool()) != Some(true) {
            return Some("turned off".into());
        }
        None
    }

    fn interval(raw: &Option<Value>) -> u64 {
        raw.as_ref().and_then(|r| r.get("interval_minutes")).and_then(|i| i.as_u64()).filter(|i| *i >= 1).unwrap_or(DEFAULT_INTERVAL)
    }

    /// The settings as anyone with the status may see them: no secret.
    fn public(raw: &Option<Value>, can_send_from: &[String]) -> Value {
        let r = raw.clone().unwrap_or(Value::Null);
        let text = |k: &str| r.get(k).and_then(|v| v.as_str()).map(|s| json!(s)).unwrap_or(Value::Null);
        json!({
            "auth": m365::auth_mode(&r),
            "mailboxes": m365::mailboxes_of(&r).iter().map(|m| json!({"address": m.address, "kind": m.kind.as_str()})).collect::<Vec<_>>(),
            "signin_client_id": text("signin_client_id"), "signin_tenant": text("signin_tenant"),
            "signin_default_client": !m365::DEFAULT_CLIENT_ID.is_empty(),
            "tenant_id": text("tenant_id"), "client_id": text("client_id"), "mailbox": text("mailbox"), "start_date": text("start_date"),
            "interval_minutes": Manager::interval(raw), "enabled": r.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false),
            "send_from": r.get("send_from").cloned().unwrap_or_else(|| json!([])),
            "can_send_from": can_send_from,
            "client_secret_set": r.get("client_secret").and_then(|s| s.as_str()).map(|s| !s.is_empty()).unwrap_or(false),
        })
    }

    fn contract(&self) -> Result<Value, Refusal> {
        let text = std::fs::read_to_string(&self.0.contract).map_err(|_| (500, "no_contract", "cannot read the contract".into()))?;
        keelson_core::changes::parse_and_check(&text).map_err(|_| (500, "no_contract", "the contract does not validate".into()))
    }

    fn open(&self) -> Result<App, String> {
        crate::open_app(&self.0.contract, &self.0.db)
    }

    /// The failed items of an entity (at most `FAILED_LISTED`) and how many there are.
    fn failed(&self, app: Option<&App>, ent: &str) -> (Vec<Value>, i64) {
        let Some(app) = app else { return (vec![], 0) };
        let db = &app.db;
        let count: i64 = db.query_row("SELECT COUNT(*) FROM _connector_items WHERE entity = ?1 AND error IS NOT NULL", keelson_core::params![ent], |r| r.get(0)).unwrap_or(0);
        let items = db
            .prepare("SELECT provider_id, error, last_seen FROM _connector_items WHERE entity = ?1 AND error IS NOT NULL ORDER BY last_seen DESC, provider_id LIMIT ?2")
            .and_then(|mut st| {
                st.query_map(keelson_core::params![ent, FAILED_LISTED as i64], |r| Ok(json!({"id": r.get::<_, String>(0)?, "error": r.get::<_, String>(1)?, "at": r.get::<_, String>(2)?})))
                    .map(|it| it.filter_map(|x| x.ok()).collect::<Vec<_>>())
            })
            .unwrap_or_default();
        (items, count)
    }

    /// The status of one connector entity.
    fn entity_status(&self, app: Option<&App>, ent: &str, connector: &str) -> Value {
        let raw = self.raw(ent).ok().flatten();
        let st = self.state(ent);
        let edef = app.map(|a| &a.contract["entities"][ent]);
        let reads = edef.and_then(connectors::source_of).is_some();
        let sends = edef.and_then(connectors::sending::connector_of) == Some(connector);
        let blocked = if sends && !reads && connector == m365::NAME {
            if st.reconnect_needed {
                let why = signin_reason(st.last_error.as_deref()).map(|why| format!(" ({})", why)).unwrap_or_default();
                Some(format!("Microsoft no longer accepts the saved sign-in{}. Sign in again so emails can be sent.", why))
            } else {
                sending::Sender::ready(self.mail(), ent, &Map::new()).err()
            }
        } else {
            self.blocked(ent, connector, &raw)
        };
        let (failed, failed_count) = self.failed(app, ent);
        let rereading = app.and_then(|a| connectors::rereading(&a.db, ent).ok()).unwrap_or(0);
        // the signed-in account (never the token), and each mailbox's last read
        let token = self.0.mail.signed_in(ent).ok().flatten();
        let can_send_from = if connector == m365::NAME {
            m365::can_send_from(raw.as_ref().unwrap_or(&Value::Null), token.as_ref())
        } else { vec![] };
        let position = app.and_then(|a| connectors::position(&a.db, ent).ok()).unwrap_or_default();
        let mailboxes: Vec<Value> = raw.as_ref().map(m365::mailboxes_of).unwrap_or_default().iter().map(|m| {
            let pos = |k: &str| position.get(&format!("{}.{}", m.address, k)).filter(|v| !v.is_empty()).cloned();
            json!({"address": m.address, "kind": m.kind.as_str(), "last_success": pos("ok"), "error": pos("error")})
        }).collect();
        json!({
            "auth": raw.as_ref().map(m365::auth_mode).unwrap_or("signin"),
            "account": token.as_ref().and_then(|t| t.get("account")).cloned().unwrap_or(Value::Null),
            "connected": token.is_some(),
            "signin_ready": m365::target_of(raw.as_ref().unwrap_or(&json!({}))).is_ok(),
            "group_access": token.as_ref().and_then(|t| t.get("scopes")).and_then(|x| x.as_str()).map(|x| x.contains("Group-Conversation.Read.All")).unwrap_or(false),
            "reconnect_needed": st.reconnect_needed,
            "mailboxes": mailboxes,
            "can_send_from": can_send_from,
            "entity": ent, "connector": connector,
            "syncs": self.puller(connector).is_some() && !self.postgres() && reads,
            "reason": blocked,
            "enabled": raw.as_ref().and_then(|r| r.get("enabled")).and_then(|e| e.as_bool()).unwrap_or(false),
            "start_date": raw.as_ref().and_then(|r| r.get("start_date")).cloned().unwrap_or(Value::Null),
            "settings_complete": raw.as_ref().map(|r| m365::Settings::parse(r).is_ok()).unwrap_or(false),
            "settings": Manager::public(&raw, &can_send_from),
            "running": self.running(ent),
            "last_run": st.last_run, "last_success": st.last_success, "last_error": st.last_error,
            "last_counts": st.last_counts,
            "totals": {"created": st.totals[0], "updated": st.totals[1], "removed": st.totals[2], "failed": st.totals[3]},
            "failed_items": failed, "failed_count": failed_count,
            "rereading": rereading,
            "next_run": if blocked.is_none() { st.next_run.map(keelson_core::iso) } else { None },
        })
    }

    pub fn status(&self, contract: &Value) -> Value {
        let app = self.open().ok();
        let list: Vec<Value> = connectors::service::configured(contract).iter().map(|(e, c)| self.entity_status(app.as_ref(), e, c)).collect();
        json!({"available": true, "connectors": list})
    }

    /// Saves settings: only the settable fields; a secret left out or empty keeps the saved one.
    pub fn update(&self, ent: &str, body: &Value) -> Result<Value, Refusal> {
        let mut one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let fields = body.as_object().ok_or_else(|| bad("settings must be an object"))?;
        let previous = self.raw(ent)?;
        let mut raw = previous.as_ref().and_then(Value::as_object).cloned().unwrap_or_default();
        for (k, v) in fields {
            if IGNORED.contains(&k.as_str()) {
                continue;
            }
            if !SETTABLE.contains(&k.as_str()) {
                return Err(bad(format!("`{}` is not a connector setting (use {})", k, SETTABLE.join(", "))));
            }
            match k.as_str() {
                "client_secret" => match v {
                    Value::Null => {}
                    Value::String(s) if s.is_empty() => {}
                    Value::String(_) => {
                        raw.insert(k.clone(), v.clone());
                    }
                    _ => return Err(bad("client_secret must be text")),
                },
                "enabled" => {
                    raw.insert(k.clone(), json!(v.as_bool().ok_or_else(|| bad("enabled must be true or false"))?));
                }
                "auth" => match v.as_str() {
                    Some(a @ ("signin" | "app")) => {
                        raw.insert(k.clone(), json!(a));
                    }
                    _ => return Err(bad("auth must be signin or app")),
                },
                "send_from" => {
                    let list = v.as_array().ok_or_else(|| bad("send_from must be a list of email addresses"))?;
                    let mut addresses = vec![];
                    for value in list {
                        let address = value.as_str().map(str::trim).filter(|a| keelson_core::is_email(a))
                            .ok_or_else(|| bad("send_from must be a list of email addresses"))?.to_ascii_lowercase();
                        if !addresses.contains(&address) { addresses.push(address); }
                    }
                    raw.insert(k.clone(), json!(addresses));
                }
                "mailboxes" => {
                    // checked below, once the other fields are in place
                    v.as_array().ok_or_else(|| bad("mailboxes must be a list of addresses"))?;
                }
                "interval_minutes" => {
                    let n = v.as_u64().filter(|n| *n >= 1 && *n <= 24 * 60).ok_or_else(|| bad("interval_minutes must be a whole number of minutes from 1 to 1440"))?;
                    raw.insert(k.clone(), json!(n));
                }
                "start_date" => match v {
                    Value::Null => {
                        raw.remove(k);
                    }
                    Value::String(d) if d.trim().is_empty() => {
                        raw.remove(k);
                    }
                    Value::String(d) => {
                        m365::start_time(d).ok_or_else(|| bad("start_date must be a date (YYYY-MM-DD) or a date and time with a time zone"))?;
                        raw.insert(k.clone(), json!(d.trim()));
                    }
                    _ => return Err(bad("start_date must be a date (YYYY-MM-DD)")),
                },
                _ => {
                    let s = v.as_str().ok_or_else(|| bad(format!("{} must be text", k)))?;
                    raw.insert(k.clone(), json!(s.trim()));
                }
            }
        }
        // the chosen mailboxes: one kept as it was saved, a new one checked now (readable, and its kind)
        if let Some(list) = fields.get("mailboxes").and_then(|m| m.as_array()) {
            let sign_in = self.mail().signed_in(ent).ok().flatten();
            drop(one);
            let saved = m365::mailboxes_of(&Value::Object(raw.clone()));
            let settings = m365::Settings::parse(&Value::Object(raw.clone())).map_err(|e| (409, "not_connected", format!("connect first: {}", e)))?;
            let mut chosen: Vec<m365::Mailbox> = vec![];
            for entry in list {
                let address = entry.as_str().or_else(|| entry.get("address").and_then(|a| a.as_str())).map(|a| a.trim().to_lowercase()).filter(|a| !a.is_empty()).ok_or_else(|| bad("each mailbox is an address"))?;
                if chosen.iter().any(|m| m.address == address) {
                    continue;
                }
                let mb = match saved.iter().find(|m| m.address == address) {
                    Some(m) => m.clone(),
                    None => self.0.mail.detect(ent, &settings, &address).map_err(|(code, words)| (422, code, words))?,
                };
                chosen.push(mb);
            }
            raw.insert("mailboxes".into(), Value::Array(chosen.iter().map(|m| m.value()).collect()));
            raw.remove("mailbox");
            one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
            let current = self.mail().signed_in(ent).ok().flatten();
            if self.raw(ent)? != previous || sign_in_id(sign_in.as_ref()) != sign_in_id(current.as_ref()) {
                return Err((409, "conflict", "The connector changed while the mailboxes were checked. Try again.".into()));
            }
        }
        let contract = self.contract()?;
        let raw = Value::Object(raw);
        if connectors::sending::connector_of(&contract["entities"][ent]) == Some(m365::NAME) {
            let token = self.mail().signed_in(ent).ok().flatten();
            let allowed = m365::can_send_from(&raw, token.as_ref());
            for address in raw["send_from"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                if !allowed.iter().any(|a| a.eq_ignore_ascii_case(address)) {
                    return Err(bad(format!("{} is not one of the connector's sender choices", address)));
                }
            }
        }
        self.write_settings(ent, raw)?;
        // a change of settings is tried at once (on the loop's next turn)
        let mut st = self.state(ent);
        st.next_run = Some(keelson_core::unix_millis());
        self.save_state(ent, &st)?;
        drop(one);
        let connector = connectors::service::configured(&contract).into_iter().find(|(e, _)| e == ent).map(|(_, c)| c).unwrap_or_default();
        Ok(self.entity_status(self.open().ok().as_ref(), ent, &connector))
    }

    /// The secrets of an entity (the client secret, the refresh token), to scrub from any text shown.
    fn secrets(&self, ent: &str) -> Vec<String> {
        let mut out = vec![];
        if let Some(s) = self.raw(ent).ok().flatten().and_then(|r| r.get("client_secret").and_then(|s| s.as_str()).map(String::from)) {
            out.push(s);
        }
        if let Some(t) = self.0.mail.signed_in(ent).ok().flatten().and_then(|t| t.get("refresh_token").and_then(|s| s.as_str()).map(String::from)) {
            out.push(t);
        }
        out
    }

    fn write_settings(&self, ent: &str, raw: Value) -> Result<(), Refusal> {
        remote_access::ensure_dir(&self.0.dir).map_err(|_| (500, "state_unwritable", "cannot prepare the private connectors folder".into()))?;
        remote_access::write_private(&m365::settings_path(self.data_dir(), ent), &raw.to_string()).map_err(|_| (500, "state_unwritable", "cannot save the connector settings".into()))
    }

    // ---- signing in with Microsoft (device code), on the server

    /// Starts a sign-in, or gives the one still waiting. `admin`: ask for the
    /// group permissions too (an administrator's sign-in).
    pub fn connect(&self, ent: &str, admin: bool, sends: bool) -> Result<Value, Refusal> {
        let raw = self.raw(ent)?.unwrap_or_else(|| json!({}));
        let target = m365::target_of(&raw).map_err(|e| (409, "no_client_id", e))?;
        let now = keelson_core::unix_millis();
        let generation = {
            let all = self.0.signins.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(si) = all.get(ent) {
                if si.state == "waiting" && si.expires_at > now && si.admin == admin && si.sends == sends {
                    return Ok(si.view());
                }
            }
            all.get(ent).map(|s| s.generation + 1).unwrap_or(1)
        };
        let mut scopes = vec![m365::BASE_SCOPES];
        if sends { scopes.push(m365::SEND_SCOPE); }
        if admin { scopes.push(m365::GROUP_SCOPES); }
        let code = self.0.mail.device_start(&target, &scopes.join(" ")).map_err(|e| (502, "signin_failed", e))?;
        let si = SignIn {
            state: "waiting",
            user_code: code.user_code.clone(),
            verification_uri: code.verification_uri.clone(),
            expires_at: now + code.expires_in * 1000,
            interval: code.interval,
            admin,
            sends,
            message: None,
            account: None,
            generation,
        };
        let view = si.view();
        self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).insert(ent.to_string(), si);
        let (me, ent2) = (self.clone(), ent.to_string());
        std::thread::spawn(move || me.poll_sign_in(&ent2, &target, &code, generation));
        Ok(view)
    }

    /// Asks Microsoft until the person signs in, declines, or the code expires.
    fn poll_sign_in(&self, ent: &str, target: &m365::Target, code: &m365::DeviceCode, generation: u64) {
        let finish = |state: &'static str, message: Option<String>, account: Option<Value>| {
            if let Some(si) = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get_mut(ent).filter(|s| s.generation == generation) {
                si.state = state;
                si.message = message;
                si.account = account;
            }
        };
        let mut wait = std::time::Duration::from_secs(code.interval);
        loop {
            std::thread::sleep(wait);
            let current = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get(ent).map(|s| s.generation == generation && s.state == "waiting").unwrap_or(false);
            if !current {
                return;
            }
            let expires_at = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get(ent).map(|s| s.expires_at).unwrap_or(0);
            if keelson_core::unix_millis() > expires_at {
                return finish("failed", Some("The code expired before anyone signed in. Start again.".into()), None);
            }
            match self.0.mail.device_poll(target, &code.device_code) {
                m365::Poll::Pending => {}
                m365::Poll::SlowDown => wait += self.0.mail.slow_down_step,
                m365::Poll::Declined => return finish("failed", Some("The sign-in was declined.".into()), None),
                m365::Poll::Expired => return finish("failed", Some("The code expired before anyone signed in. Start again.".into()), None),
                m365::Poll::Failed(w) => return finish("failed", Some(format!("Sign-in failed: {}.", w)), None),
                m365::Poll::Done { refresh_token, access_token, scopes } => {
                    let (name, address) = self.0.mail.account(target, &access_token).unwrap_or_default();
                    let account = json!({"name": name, "address": address});
                    let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
                    if !self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get(ent)
                        .is_some_and(|si| si.generation == generation && si.state == "waiting") { return; }
                    let mut raw = match self.raw(ent) {
                        Ok(raw) => raw.unwrap_or_else(|| json!({})),
                        Err(e) => return finish("failed", Some(e.2), None),
                    };
                    let now = keelson_core::unix_millis();
                    let at = keelson_core::iso(now);
                    let former = self.mail().signed_in(ent).ok().flatten();
                    let at = if former.as_ref().and_then(|t| t["connected_at"].as_str()) == Some(&at) {
                        keelson_core::iso(now + 1)
                    } else { at };
                    let saved = json!({"refresh_token": refresh_token, "scopes": scopes, "account": account, "connected_at": at});
                    if self.0.mail.save_sign_in(ent, &saved).is_err() {
                        return finish("failed", Some("Signed in, but the sign-in could not be saved on this server.".into()), None);
                    }
                    // from now on this entity reads with the sign-in
                    raw["auth"] = json!("signin");
                    if self.write_settings(ent, raw).is_err() {
                        return finish("failed", Some("Signed in, but the connector settings could not be saved.".into()), None);
                    }
                    let mut st = self.state(ent);
                    if self.contract().ok().is_some_and(|c| send_only(&c["entities"][ent])) {
                        st.last_error = None;
                        st.resend_pending = true;
                        self.0.send_checks.lock().unwrap_or_else(|e| e.into_inner()).remove(ent);
                    }
                    st.reconnect_needed = false;
                    st.next_run = Some(keelson_core::unix_millis());
                    if self.save_state(ent, &st).is_err() {
                        return finish("failed", Some("Signed in, but the connector status could not be saved.".into()), None);
                    }
                    return finish("connected", None, Some(account));
                }
            }
        }
    }

    /// The sign-in's state: waiting (with its code), connected, needs_admin, failed, not_connected.
    pub fn connect_state(&self, ent: &str) -> Value {
        if let Some(si) = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get(ent) {
            if si.state == "waiting" || si.state == "failed" {
                return si.view();
            }
        }
        let Some(token) = self.0.mail.signed_in(ent).ok().flatten() else { return json!({"state": "not_connected"}) };
        let account = token.get("account").cloned().unwrap_or(Value::Null);
        let group_access = token.get("scopes").and_then(|x| x.as_str()).map(|x| x.contains("Group-Conversation.Read.All")).unwrap_or(false);
        let has_group = self.raw(ent).ok().flatten().map(|r| m365::mailboxes_of(&r).iter().any(|m| m.kind == m365::Kind::Group)).unwrap_or(false);
        if has_group && !group_access {
            return json!({"state": "needs_admin", "account": account, "message": "A group mailbox is chosen: an administrator must sign in once to approve group access."});
        }
        json!({"state": "connected", "account": account, "group_access": group_access, "reconnect_needed": self.state(ent).reconnect_needed})
    }

    /// Forgets the sign-in (and stops one in progress). Records are kept.
    pub fn disconnect(&self, ent: &str) -> Result<Value, Refusal> {
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(si) = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get_mut(ent) {
            si.generation += 1;
            si.state = "failed";
            si.message = Some("Disconnected.".into());
        }
        self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).remove(ent);
        self.0.mail.forget_sign_in(ent).map_err(|e| (500, "state_unwritable", e))?;
        self.0.send_checks.lock().unwrap_or_else(|e| e.into_inner()).remove(ent);
        Ok(json!({"state": "not_connected"}))
    }

    /// The mailboxes the signed-in account may choose, or one address checked.
    pub fn mailboxes(&self, ent: &str, verify: Option<&str>) -> Result<Value, Refusal> {
        let raw = self.raw(ent)?.unwrap_or_else(|| json!({}));
        let settings = m365::Settings::parse(&raw).map_err(|e| (409, "not_connected", format!("connect first: {}", e)))?;
        if let Some(address) = verify.filter(|a| !a.trim().is_empty()) {
            let mb = self.0.mail.detect(ent, &settings, address).map_err(|(code, words)| (422, code, words))?;
            return Ok(json!({"address": mb.address, "kind": mb.kind.as_str(), "group_id": mb.group_id}));
        }
        if m365::auth_mode(&raw) != "signin" {
            return Ok(json!({"account": null, "choices": [], "shared_hint": "With an app registration, type each mailbox's address."}));
        }
        let mut out = self.0.mail.choices(ent, &settings).map_err(|e| (502, "not_listed", e))?;
        let chosen: Vec<String> = m365::mailboxes_of(&raw).iter().map(|m| m.address.clone()).collect();
        for c in out["choices"].as_array_mut().into_iter().flatten() {
            c["chosen"] = json!(chosen.iter().any(|a| Some(a.as_str()) == c["address"].as_str()));
        }
        Ok(out)
    }

    /// "Check connection" with the saved settings.
    fn check(&self, ent: &str, connector: &str) -> Result<Value, Refusal> {
        if connector != self.0.mail.connector() {
            return Err((409, "not_synced", format!("this build does not sync `{}`", connector)));
        }
        let secret = self.secrets(ent);
        Ok(match self.0.mail.check_connection(ent) {
            Ok(m) => json!({"ok": true, "message": redact(&m, &secret)}),
            Err(m) => json!({"ok": false, "message": redact(&m, &secret)}),
        })
    }

    /// One run: pull until nothing more is waiting, then record how it went.
    pub fn run(&self, ent: &str) -> Result<Value, Refusal> {
        let contract = self.contract()?;
        let connector = connectors::service::entities(&contract).into_iter().find(|(e, _)| e == ent).map(|(_, c)| c).ok_or_else(|| (422, "not_a_connector_entity", format!("{} is not filled by a connector", ent)))?;
        let raw = self.raw(ent)?;
        if let Some(why) = self.blocked(ent, &connector, &raw) {
            return Err((409, "not_ready", format!("{} does not sync: {}", ent, why)));
        }
        let _guard = self.guard(ent)?;
        self.run_held(ent, &connector, &raw)
    }

    fn run_held(&self, ent: &str, connector: &str, raw: &Option<Value>) -> Result<Value, Refusal> {
        let secret = self.secrets(ent);
        let puller = self.puller(connector).ok_or_else(|| (409, "not_synced", format!("this build does not sync `{}`", connector)))?;
        let now = keelson_core::unix_millis();
        let sign_in = self.mail().signed_in(ent).ok().flatten();
        let mut report = Report::default();
        let app = self.open();
        let result: Result<(), String> = match &app {
            Err(_) => Err("the database could not be opened".into()),
            Ok(app) => (|| {
                for _ in 0..MAX_PULLS {
                    let (r, more) = connectors::pull_with(app, ent, puller).map_err(|e| e.2)?;
                    report.add(r);
                    if !more {
                        break;
                    }
                }
                Ok(())
            })(),
        };
        let reply = || match &result {
            Ok(()) => Ok(json!({"report": report.to_json()})),
            Err(e) => Err((502, "sync_failed", redact(e, &secret))),
        };
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.mail().signed_in(ent).ok().flatten();
        if sign_in_id(sign_in.as_ref()) != sign_in_id(current.as_ref()) { return reply(); }
        let mut st = self.state(ent);
        st.last_run = Some(keelson_core::iso(now));
        st.last_counts = Some(json!({"created": report.created, "updated": report.updated, "unchanged": report.unchanged, "removed": report.removed, "failed": report.failed.len()}));
        st.totals[0] += report.created as u64;
        st.totals[1] += report.updated as u64;
        st.totals[2] += report.removed as u64;
        st.totals[3] += report.failed.len() as u64;
        st.next_run = Some(now + Manager::interval(raw) * 60_000);
        let contract = app.as_ref().map(|a| a.contract.clone()).unwrap_or(Value::Null);
        let mut alerts: Vec<(&str, String, String)> = vec![];
        match &result {
            Ok(()) => {
                st.last_success = st.last_run.clone();
                st.last_error = None;
                st.reconnect_needed = false;
                if st.failing_alerted {
                    alerts.push(("recovered", format!("{} sync is working again", ent), format!(
                        "{} read {} again at {}. {} new item(s) came in on this run.",
                        ent, self.sources(raw), keelson_core::local_time(&contract, now), report.created,
                    )));
                }
                st.failing_since = None;
                st.failing_alerted = false;
            }
            Err(e) => {
                let error = redact(e, &secret);
                st.last_error = Some(error.clone());
                let since = *st.failing_since.get_or_insert(now);
                // the saved sign-in was refused: it cannot come back by itself, so tell the admins at once
                if e.contains(m365::RECONNECT) {
                    st.reconnect_needed = true;
                    if !st.failing_alerted {
                        st.failing_alerted = true;
                        let (title, body) = self.signin_alert(ent, raw, &contract, since, &error);
                        alerts.push(("signin", title, body));
                    }
                } else if !st.failing_alerted && now.saturating_sub(since) >= ALERT_AFTER_MS {
                    st.failing_alerted = true;
                    alerts.push(("failing", format!("{} sync failing for 15 minutes", ent), format!(
                        "{} has not read {} since {}. Last error: {} It keeps trying every {} minute(s). If this goes on, open Settings > Connectors > {} and press Check connection.",
                        ent, self.sources(raw), keelson_core::local_time(&contract, since), sentence(&error), Manager::interval(raw), ent,
                    )));
                }
            }
        }
        let failed_now = self.failed(app.as_ref().ok(), ent).1;
        if failed_now > 0 && !st.had_failed_items {
            alerts.push(("items", format!("{} {} item(s) could not be synced", failed_now, ent), "Open Settings > Connectors to see which and why; they are tried again on each run.".into()));
        }
        st.had_failed_items = failed_now > 0;
        self.save_state(ent, &st)?;
        if let Ok(app) = &app {
            for (kind, title, body) in alerts {
                notify(app, ent, kind, &st.last_run.clone().unwrap_or_default(), &title, &body);
            }
        }
        reply()
    }

    /// What the entity reads, for people: its mailboxes, or the entity's name.
    fn sources(&self, raw: &Option<Value>) -> String {
        let r = raw.clone().unwrap_or(Value::Null);
        let mut list: Vec<String> = r["mailboxes"].as_array().into_iter().flatten()
            .filter_map(|m| m["address"].as_str().or(m.as_str()).map(String::from)).collect();
        if list.is_empty() {
            if let Some(m) = r["mailbox"].as_str().filter(|m| !m.trim().is_empty()) { list.push(m.to_string()); }
        }
        if list.is_empty() { "its source".into() } else { list.join(", ") }
    }

    /// The alert for a sign-in the provider no longer accepts.
    fn signin_alert(&self, ent: &str, raw: &Option<Value>, contract: &Value, since: u64, error: &str) -> (String, String) {
        let account = self.connect_state(ent).pointer("/account/address").and_then(|a| a.as_str()).map(|a| format!(" for {}", a)).unwrap_or_default();
        // "reconnect: sign in again (a multi-factor sign-in is required again)" → the part in brackets
        let why = error.split_once('(').and_then(|(_, r)| r.rsplit_once(')')).map(|(w, _)| w.trim().to_string()).filter(|w| !w.is_empty());
        let sends = if self.send_from(ent).is_empty() { "" } else { ", and email sent from the app fails" };
        (
            format!("{} sync stopped: sign in to Microsoft again", ent),
            format!(
                "{} stopped reading {} at {}. Microsoft no longer accepts the saved sign-in{}{}. Nothing new comes in{} until someone signs in again. Open Settings > Connectors > {} and press Connect again.",
                ent, self.sources(raw), keelson_core::local_time(contract, since), account,
                why.map(|w| format!(": {}", w)).unwrap_or_default(), sends, ent,
            ),
        )
    }

    /// A sync stopped by a refused sign-in is not run again, so the loop tells
    /// the admins here (once) when the run itself did not (a state saved
    /// before this check existed, or a refusal seen outside a run).
    fn alert_blocked_signin(&self, ent: &str, raw: &Option<Value>) {
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = self.state(ent);
        if !st.reconnect_needed || st.failing_alerted { return; }
        let Ok(app) = self.open() else { return };
        let now = keelson_core::unix_millis();
        let since = *st.failing_since.get_or_insert(now);
        st.failing_alerted = true;
        if self.save_state(ent, &st).is_err() { return; }
        let error = st.last_error.clone().unwrap_or_else(|| m365::RECONNECT.into());
        let (title, body) = self.signin_alert(ent, raw, &app.contract, since, &error);
        notify(&app, ent, "signin", &keelson_core::iso(since), &title, &body);
    }

    /// "Read again": marks the entity's items (with `since`, those first seen
    /// on or after that date) to be read again from the source by the next
    /// runs, without counting them as failed.
    pub fn reread(&self, ent: &str, body: &Value) -> Result<Value, Refusal> {
        let since = match body.get("since") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if valid_since(s) => Some(s.trim().to_string()),
            Some(_) => return Err((400, "bad_request", "`since` must be a date (YYYY-MM-DD) or a datetime".into())),
        };
        let app = self.open().map_err(|_| (500, "db_error", "the database could not be opened".to_string()))?;
        let marked = connectors::mark_reread(&app.db, ent, since.as_deref()).map_err(|e| (e.0, e.1, e.2))?;
        let rereading = connectors::rereading(&app.db, ent).map_err(|e| (e.0, e.1, e.2))?;
        Ok(json!({"entity": ent, "marked": marked, "rereading": rereading}))
    }

    /// "Sync now": checked here, then run in the background.
    fn sync_now(&self, ent: &str, connector: &str) -> Result<Value, Refusal> {
        let raw = self.raw(ent)?;
        if let Some(why) = self.blocked(ent, connector, &raw) {
            return Err((409, "not_ready", format!("{} does not sync: {}", ent, why)));
        }
        let guard = self.guard(ent)?;
        let (me, ent2, connector) = (self.clone(), ent.to_string(), connector.to_string());
        std::thread::spawn(move || {
            let _guard = guard;
            let _ = me.run_held(&ent2, &connector, &raw);
        });
        Ok(json!({"started": true, "entity": ent}))
    }

    pub(crate) fn send_tick(&self, app: &App, clock: impl Fn() -> i64) -> Result<(), keelson_core::ApiErr> {
        let mut error = None;
        let mut checked = HashMap::new();
        for (ent, def) in app.contract["entities"].as_object().into_iter().flatten() {
            if !send_only(def) || !self.signin_mode(ent) { continue; }
            let token = match self.mail().signed_in(ent) {
                Ok(token) => token,
                Err(e) => { error.get_or_insert((500, "state_unreadable", e, None)); continue; }
            };
            if let Some(token) = &token {
                let due = self.0.send_checks.lock().unwrap_or_else(|e| e.into_inner()).get(ent).copied().unwrap_or(0);
                if !self.postgres() && due <= clock().max(0) as u64 {
                    if let Err(e) = self.check_send_signin(app, ent, Some(token), false, &clock) { error.get_or_insert(e); }
                }
            }
            if let Err(e) = self.resend_pending(app, ent, clock()) { error.get_or_insert(e); }
            checked.insert(ent.clone(), token);
        }
        let refused = sending::tick(app, &self.0.delivery, &clock, |entity| sending::Settings {
            send_from: self.send_from(entity), secrets: self.secrets(entity),
            signin_managed: checked.contains_key(entity),
            reconnect_needed: checked.contains_key(entity) && self.state(entity).reconnect_needed,
        })?;
        for ent in refused {
            if let Some(token) = checked.get(&ent) {
                if let Err(e) = self.check_send_signin(app, &ent, token.as_ref(), true, &clock) { error.get_or_insert(e); }
            }
        }
        error.map_or(Ok(()), Err)
    }

    fn signin_mode(&self, ent: &str) -> bool {
        self.raw(ent).is_ok_and(|raw| m365::auth_mode(raw.as_ref().unwrap_or(&Value::Null)) == "signin")
    }

    fn check_send_signin(&self, app: &App, ent: &str, checked: Option<&Value>, refused_send: bool,
        clock: &impl Fn() -> i64) -> Result<(), keelson_core::ApiErr> {
        let answer = checked.map(|t| self.mail().check_sign_in(ent, t)).unwrap_or(Err(m365::GErr::NotConnected));
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.mail().signed_in(ent).map_err(|e| (500, "state_unreadable", e, None))?;
        if !self.signin_mode(ent) || sign_in_id(checked) != sign_in_id(current.as_ref()) { return Ok(()); }
        let mut st = self.state(ent);
        let mut next = match answer {
            Ok(()) | Err(m365::GErr::Reconnect(_)) => 60,
            Err(_) => 5,
        };
        let result = (|| {
            let before = st.clone();
            if let Err(e @ m365::GErr::Reconnect(_)) = &answer {
                st.last_error = Some(redact(&e.words(), &self.secrets(ent)));
                st.reconnect_needed = true;
            } else if refused_send {
                st.reconnect_needed = true;
            } else if answer.is_ok() {
                st.resend_pending |= st.reconnect_needed;
                st.reconnect_needed = false;
                st.last_error = None;
            }
            if st != before { self.save_state(ent, &st).map_err(|e| (e.0, e.1, e.2, None))?; }
            if st.reconnect_needed && (refused_send || matches!(answer, Err(m365::GErr::Reconnect(_)))) {
                let for_account = current.as_ref().and_then(|t| ["address", "name"].into_iter().find_map(|f|
                    t["account"][f].as_str().filter(|a| !a.is_empty()))).map(|a| format!(" for {}", a)).unwrap_or_default();
                let why = signin_reason(st.last_error.as_deref()).map(|why| format!(": {}", why)).unwrap_or_default();
                let title = app.contract["entities"][ent]["title"].as_str().unwrap_or(ent);
                let body = format!("Emails cannot be sent. Microsoft no longer accepts the saved sign-in{}{}. Sign in again in Settings > Connectors > {}. Approved emails that fail only because of the sign-in are sent again automatically after that if still eligible.",
                    for_account, why, title);
                sending::connection_down(app, ent, &body)?;
            } else if before.reconnect_needed && !st.reconnect_needed {
                sending::connection_up(app, ent)?;
            }
            Ok(())
        })();
        if result.is_err() { next = 5; }
        self.0.send_checks.lock().unwrap_or_else(|e| e.into_inner()).insert(ent.into(), clock().max(0) as u64 + next * 60_000);
        result
    }

    fn resend_pending(&self, app: &App, ent: &str, now: i64) -> Result<(), keelson_core::ApiErr> {
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = self.state(ent);
        if !st.resend_pending || st.reconnect_needed || !self.signin_mode(ent) { return Ok(()); }
        let def = &app.contract["entities"][ent];
        let Some(options) = def["send"].as_object() else { return Ok(()) };
        if sending::Sender::ready(self.mail(), ent, options).is_err() { return Ok(()); }
        let raw = self.raw(ent).map_err(|e| (e.0, e.1, e.2, None))?.unwrap_or(Value::Null);
        let token = self.mail().signed_in(ent).map_err(|e| (500, "state_unreadable", e, None))?;
        let choices = m365::can_send_from(&raw, token.as_ref());
        sending::connection_up(app, ent)?;
        let settings = sending::Settings { send_from: self.send_from(ent), ..sending::Settings::default() };
        sending::resend_refused(app, ent, now, &settings, |mailbox| choices.iter().any(|a| a.eq_ignore_ascii_case(mailbox)))?;
        st.resend_pending = false;
        self.save_state(ent, &st).map_err(|e| (e.0, e.1, e.2, None))
    }

    /// One turn of the loop: every entity that is due and ready is run.
    pub(crate) fn tick(&self) -> bool {
        let report = |message: String| {
            self.job_error(message, keelson_core::unix_millis());
        };
        // A fresh server may be waiting for someone to set up its contract.
        if matches!(Path::new(&self.0.contract).try_exists(), Ok(false)) { return false; }
        let contract = match self.contract() {
            Ok(contract) => contract,
            Err(e) => { report(e.2); return true; }
        };
        let mut failed = false;
        if contract["entities"].as_object().is_some_and(|e| e.values().any(|d| connectors::sending::connector_of(d).is_some())) {
            self.0.jobs.lock().send_last_run = Some(keelson_core::unix_millis());
            match self.open() {
                Ok(app) => {
                    keelson_core::set_clock(&app.contract);
                    if let Err(e) = self.send_tick(&app, || keelson_core::unix_millis() as i64) {
                        report(format!("Email send worker: {}", e.2));
                        failed = true;
                    }
                }
                Err(_) => {
                    report("Email send worker: the database could not be opened".into());
                    failed = true;
                }
            }
        }
        if self.postgres() { return failed; }
        // Syncs have their own schedule. Record their errors without delaying the next tick.
        let now = keelson_core::unix_millis();
        for (ent, connector) in connectors::service::entities(&contract) {
            let raw = match self.raw(&ent) {
                Ok(r) => r,
                Err(e) => { report(format!("{} sync: {}", ent, e.2)); continue; }
            };
            if self.blocked(&ent, &connector, &raw).is_some() {
                self.alert_blocked_signin(&ent, &raw);
                continue;
            }
            if self.state(&ent).next_run.is_some_and(|t| t > now) {
                continue;
            }
            // a sync already running (sync now, ingest) is left to finish
            let _guard = match self.guard(&ent) {
                Ok(guard) => guard,
                Err(e) if e.1 == "sync_running" => continue,
                Err(e) => { report(format!("{} sync: {}", ent, e.2)); continue; }
            };
            if let Err(e) = self.run_held(&ent, &connector, &raw) {
                report(format!("{} sync: {}", ent, e.2));
            }
        }
        failed
    }
}

/// A date `YYYY-MM-DD`, optionally followed by a time (`T...`).
fn valid_since(s: &str) -> bool {
    let s = s.trim();
    let b = s.as_bytes();
    s.len() >= 10
        && s.is_char_boundary(10)
        && b[..10].iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
        && (s.len() == 10 || b[10] == b'T' || b[10] == b' ')
}

/// Never a secret in a message, whatever the source said.
fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for s in secrets.iter().filter(|s| s.len() >= 4) {
        out = out.replace(s.as_str(), "(hidden)");
    }
    out
}

/// An error as the end of a sentence.
fn sentence(error: &str) -> String {
    let e = error.trim();
    if e.ends_with(['.', '!', '?']) { e.to_string() } else { format!("{}.", e) }
}

/// A notification for every admin, in the app and as a push to their
/// devices, once (a stable id per event).
fn notify(app: &App, ent: &str, kind: &str, at: &str, title: &str, body: &str) {
    keelson_core::push::notify_admins(&app.db, &format!("connector-{}-{}-{}", ent, kind, at), title, body, "#/Connectors");
}

impl Host for Manager {
    fn jobs_status(&self, app: &App) -> Value {
        self.background_jobs(app)
    }

    fn stalled_since(&self) -> Option<u64> {
        self.0.jobs.lock().stalled_since
    }

    fn send_from(&self, entity: &str) -> Vec<String> {
        let raw = self.raw(entity).ok().flatten().unwrap_or(Value::Null);
        raw["send_from"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
    }

    fn call(&self, contract: &Value, action: &str, entity: Option<&str>, body: &Value) -> Result<Value, Refusal> {
        let connector = entity.and_then(|e| connectors::service::entities(contract).into_iter().find(|(n, _)| n == e).map(|(_, c)| c)).unwrap_or_default();
        match (action, entity) {
            ("status", _) => Ok(self.status(contract)),
            ("restart_jobs", None) => self.restart_jobs(),
            ("settings", Some(e)) => self.update(e, body),
            ("check", Some(e)) => self.check(e, &connector),
            ("sync", Some(e)) => self.sync_now(e, &connector),
            ("reread", Some(e)) => self.reread(e, body),
            ("connect", Some(e)) => self.connect(e, body.get("admin").and_then(|a| a.as_bool()).unwrap_or(false),
                connectors::sending::connector_of(&contract["entities"][e]) == Some(m365::NAME)),
            ("connect_state", Some(e)) => Ok(self.connect_state(e)),
            ("disconnect", Some(e)) => self.disconnect(e),
            ("mailboxes", Some(e)) => self.mailboxes(e, body.get("verify").and_then(|v| v.as_str())),
            _ => Err((400, "bad_request", "unknown connector action".into())),
        }
    }
}

/// For `keelson connector status|sync`: the manager and a contract read from disk.
pub fn local(rest: &[String]) -> Result<(Manager, Value), String> {
    let contract_path = crate::opt(rest, "--contract", "contract.yaml");
    let db = crate::database_target(rest, "keelson.db");
    let m = Manager::new(&contract_path, &db);
    let contract = m.contract().map_err(|e| e.2)?;
    Ok((m, contract))
}
