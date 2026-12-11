use super::{contract, message::Draft, result_fact, sender, text, Delivery, Lookup, SendOutcome};
use crate::auth::{Actor, Scope};
use crate::db::OptionalExtension;
use crate::{connectors, dberr, get_one, iso, new_id, params, ApiErr, App, Connection};
use serde_json::{json, Value};

pub(crate) const DDL: &str = "
CREATE TABLE IF NOT EXISTS _sends (
    id TEXT PRIMARY KEY, entity TEXT NOT NULL, record TEXT NOT NULL, connector TEXT NOT NULL, record_version INTEGER NOT NULL,
    attempt INTEGER NOT NULL, state TEXT NOT NULL, tag TEXT NOT NULL, mailbox TEXT, recipients TEXT, error TEXT, provider_code TEXT,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL, owner TEXT, due_at BIGINT, attempt_at BIGINT, first_empty BIGINT,
    apply_at BIGINT, apply_error TEXT, sent_at TEXT, message_id TEXT,
    UNIQUE (entity, record, record_version, attempt)
);
CREATE INDEX IF NOT EXISTS _sends_due ON _sends (due_at);
CREATE INDEX IF NOT EXISTS _sends_apply ON _sends (apply_at);
CREATE INDEX IF NOT EXISTS _sends_log ON _sends (entity, created_at, id);
CREATE INDEX IF NOT EXISTS _sends_waiting ON _sends (entity, created_at) WHERE state = 'queued';
";

const MINUTE: i64 = 60_000;
const CLAIM: i64 = 5 * MINUTE;
const POLL: i64 = 30_000;

pub struct Waiting {
    pub waiting: i64,
    pub oldest_at: String,
}

/// Count attempts that have yet to be claimed, grouped by sending entity.
pub fn waiting(db: &Connection) -> Result<std::collections::HashMap<String, Waiting>, ApiErr> {
    let mut stmt = db.prepare("SELECT entity, COUNT(*), MIN(created_at) FROM _sends WHERE state = 'queued' GROUP BY entity").map_err(dberr)?;
    stmt.query_map(params![], |row| Ok((row.get(0)?, Waiting { waiting: row.get(1)?, oldest_at: row.get(2)? })))
        .map_err(dberr)?.collect::<Result<_, _>>().map_err(dberr)
}

/// For a readable record in its queue stage, report a stall only if its
/// latest attempt has yet to be claimed. The record's own queue time is the
/// time of its approval move. No worker diagnostics are needed here.
pub(crate) fn stalled_record(db: &Connection, ent: &str, edef: &Value, id: &str, record: &Value) -> Option<(u64, String)> {
    let since = connectors::service::stalled_since()?;
    let connector = super::connector_of(edef)?;
    let stage = record.get(edef["lifecycle"]["field"].as_str()?)?;
    if stage != &contract::on_move(edef)?["to"] { return None; }
    let (state, at, provider): (String, String, String) = db.query_row(
        "SELECT latest.state, COALESCE(first.created_at, latest.created_at), latest.connector
         FROM _sends AS latest LEFT JOIN _sends AS first ON first.entity = latest.entity AND first.record = latest.record
             AND first.record_version = latest.record_version AND first.attempt = 1
         WHERE latest.entity = ?1 AND latest.record = ?2 ORDER BY latest.record_version DESC, latest.attempt DESC LIMIT 1",
        params![ent, id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional().ok().flatten()?;
    (state == "queued" && provider == connector).then_some((since, at))
}

pub(crate) fn enqueue(db: &Connection, ent: &str, edef: &Value, id: &str, version: i64, mv: Option<&Value>, actor: &Actor) -> Result<(), ApiErr> {
    let Some(connector) = super::connector_of(edef) else { return Ok(()) };
    if !is_on(edef, mv) { return Ok(()); }
    let tag = new_id();
    db.execute(
        "INSERT INTO _sends (id, entity, record, connector, record_version, attempt, state, tag, created_at, updated_at, owner, due_at) VALUES (?1, ?2, ?3, ?4, ?5, 1, 'queued', ?1, ?6, ?6, ?7, ?8)",
        params![tag, ent, id, connector, version, crate::now(), actor.owner, crate::unix_millis() as i64],
    ).map_err(dberr)?;
    Ok(())
}

pub(crate) fn is_on(edef: &Value, mv: Option<&Value>) -> bool {
    mv.is_some_and(|m| edef.pointer("/send/on").is_some_and(|on| m.get("name") == Some(on)))
}

struct Attempt {
    id: String,
    entity: String,
    record: String,
    connector: String,
    attempt: i64,
    state: String,
    mailbox: Option<String>,
    due_at: Option<i64>,
    attempt_at: Option<i64>,
    first_empty: Option<i64>,
    apply_at: Option<i64>,
    error: Option<String>,
    sent_at: Option<String>,
    message_id: Option<String>,
    owner: Option<String>,
}

fn due(db: &Connection, now: i64) -> Result<Vec<Attempt>, ApiErr> {
    let mut st = db.prepare("SELECT id, entity, record, connector, attempt, state, mailbox, due_at, attempt_at, first_empty, apply_at, error, sent_at, message_id, owner
        FROM _sends WHERE due_at <= ?1 OR apply_at <= ?1 ORDER BY COALESCE(apply_at, due_at), id LIMIT 50").map_err(dberr)?;
    st.query_map(params![now], |r| Ok(Attempt {
        id: r.get(0)?, entity: r.get(1)?, record: r.get(2)?, connector: r.get(3)?,
        attempt: r.get(4)?, state: r.get(5)?, mailbox: r.get(6)?, due_at: r.get(7)?, attempt_at: r.get(8)?,
        first_empty: r.get(9)?, apply_at: r.get(10)?, error: r.get(11)?, sent_at: r.get(12)?, message_id: r.get(13)?, owner: r.get(14)?,
    })).map_err(dberr)?.collect::<Result<_, _>>().map_err(dberr)
}

impl Attempt {
    fn is_latest(&self, db: &Connection) -> Result<bool, ApiErr> {
        db.query_row(
            "SELECT id FROM _sends WHERE entity = ?1 AND record = ?2 ORDER BY record_version DESC, attempt DESC LIMIT 1",
            params![self.entity, self.record], |r| r.get::<_, String>(0),
        ).map(|id| id == self.id).map_err(dberr)
    }

    // The original state and due time are the compare-and-set. The new due
    // time is the lease; a late answer cannot overwrite another worker.
    fn claim(&self, db: &Connection, state: &str, now: i64) -> Result<Option<i64>, ApiErr> {
        let lease = now + CLAIM;
        let started = (self.state == "queued").then_some(now).or(self.attempt_at);
        let n = db.execute(
            "UPDATE _sends SET state = ?2, due_at = ?3, attempt_at = ?4, updated_at = ?5 WHERE id = ?1 AND state = ?6 AND due_at = ?7",
            params![self.id, state, lease, started, iso(now as u64), self.state, self.due_at],
        ).map_err(dberr)?;
        Ok((n == 1).then_some(lease))
    }
}

/// The settings that the host uses for sending, and words to scrub from errors.
#[derive(Default)]
pub struct Settings {
    pub send_from: Vec<String>,
    pub secrets: Vec<String>,
}

impl Settings {
    pub(super) fn allows(&self, mailbox: &str) -> bool {
        super::message::address_ok(mailbox) && self.send_from.iter().any(|a| a.eq_ignore_ascii_case(mailbox))
    }

    fn redact(&self, mut error: String) -> String {
        for secret in self.secrets.iter().filter(|s| !s.is_empty()) {
            error = error.replace(secret, "(hidden)");
        }
        error
    }
}

/// Run due sends and apply any recorded outcomes. The clock is read again
/// after talking to a provider, so delays start when its answer arrived.
pub fn tick(app: &App, delivery: &Delivery, clock: impl Fn() -> i64, settings: impl Fn(&str) -> Settings) -> Result<(), ApiErr> {
    for row in due(&app.db, clock())? {
        let now = clock();
        if row.apply_at.is_some_and(|t| t <= now) {
            apply(app, &row, now)?;
            continue;
        }
        if !row.due_at.is_some_and(|t| t <= now) { continue; }
        let edef = &app.contract["entities"][&row.entity];
        match row.state.as_str() {
            "queued" => {
                if let Some(lease) = row.claim(&app.db, "sending", now)? {
                    let settings = settings(&row.entity);
                    let (outcome, down) = send(app, &row, edef, delivery, &settings, lease)?;
                    let error = match &outcome { SendOutcome::Failed { error, .. } => Some(settings.redact(error.clone())), _ => None };
                    let last_sent = last_sent(&app.db, &row.entity);
                    let after = clock();
                    let done = finish(app, &row, "sending", lease, outcome, &settings, now, after)?;
                    connection_alerts(app, &row, done, down, error.as_deref(), last_sent.as_deref(), after);
                }
            }
            "sending" => {
                if let Some(lease) = row.claim(&app.db, "sending", now)? {
                    let outcome = SendOutcome::Unknown { error: "The server stopped before the send result was saved".into() };
                    finish(app, &row, "sending", lease, outcome, &Settings::default(), row.attempt_at.unwrap_or(now), now)?;
                }
            }
            "unknown" => {
                if let Some(lease) = row.claim(&app.db, "unknown", now)? {
                    reconcile(app, &row, edef, lease, &clock)?;
                }
            }
            _ => {}
        }
    }
    // Apply outcomes written by this turn without waiting for the next poll.
    let now = clock();
    for row in due(&app.db, now)?.into_iter().filter(|row| row.apply_at.is_some_and(|t| t <= now)) {
        apply(app, &row, now)?;
    }
    Ok(())
}

/// The outcome, and whether it shows that the connector cannot send at all
/// (it is not ready, or the provider refused the sign-in), rather than a
/// problem with this one email.
fn send(app: &App, row: &Attempt, edef: &Value, delivery: &Delivery, settings: &Settings, lease: i64) -> Result<(SendOutcome, bool), ApiErr> {
    let failed = |error| Ok((SendOutcome::Failed { error, code: None, retry_after: None }, false));
    if super::connector_of(edef) != Some(row.connector.as_str()) {
        return failed("The record's sending connector has changed".into());
    }
    let stage = text(&edef["lifecycle"], "field");
    let Some(on) = contract::on_move(edef) else { return failed("The send move no longer exists".into()) };
    let rec = match get_one(&app.db, &row.entity, &row.record) {
        Ok(rec) if rec[stage] == on["to"] && row.is_latest(&app.db)? => rec,
        _ => return failed("The record is no longer waiting for this send".into()),
    };
    let draft = match Draft::load(app, &row.entity, edef, &row.record, &row.id, rec, None) {
        Ok(draft) => draft,
        Err(error) => return failed(error),
    };
    let mailbox = &draft.message.from;
    let recipients = draft.message.recipients.clone();
    let logged = app.db.execute("UPDATE _sends SET mailbox = ?2, recipients = ?3 WHERE id = ?1 AND state = 'sending' AND due_at = ?4",
        params![row.id, mailbox, recipients.log().to_string(), lease]).map_err(dberr)?;
    if logged == 0 { return failed("The send claim expired".into()); }
    let redirect = match delivery.target() { Ok(target) => target, Err(error) => return failed(error) };
    let Some(sender) = sender(&row.connector) else { return failed("This server has no sender for the connector".into()) };
    let Some(options) = edef["send"].as_object() else { return failed("The sending connector has no options".into()) };
    if let Err(error) = sender.ready(&row.entity, options) {
        return Ok((SendOutcome::Failed { error, code: None, retry_after: None }, true));
    }
    if !settings.allows(mailbox) {
        return failed(super::MAILBOX_NOT_ALLOWED.into());
    }
    match draft.finish(app, &row.connector, redirect, row.owner.as_deref()) {
        Ok((message, intended)) => {
            // A reply can get its To address from the answered email.
            if intended != recipients {
                let logged = app.db.execute("UPDATE _sends SET recipients = ?2 WHERE id = ?1 AND state = 'sending' AND due_at = ?3",
                    params![row.id, intended.log().to_string(), lease]).map_err(dberr)?;
                if logged == 0 { return failed("The send claim expired".into()); }
            }
            let outcome = sender.send(&row.entity, options, &message);
            let down = matches!(&outcome, SendOutcome::Failed { code: Some(c), .. } if c == "401" || c == "403");
            Ok((outcome, down))
        }
        Err(error) => failed(error),
    }
}

fn retry_ms(attempt: i64, code: Option<&str>, after: Option<std::time::Duration>) -> Option<i64> {
    let code = code.and_then(|c| c.parse::<u16>().ok());
    if after.is_none() && !code.is_some_and(|c| c == 429 || (500..600).contains(&c)) { return None; }
    let delay = match attempt {
        1 => MINUTE,
        2 => 5 * MINUTE,
        3 => 30 * MINUTE,
        _ => return None,
    };
    Some(delay.max(after.map(|d| d.as_millis().min(i64::MAX as u128) as i64).unwrap_or(0)))
}

#[allow(clippy::too_many_arguments)]
/// Saves the outcome. Returns the final state when this attempt settled the
/// send (`sent`, `failed` or `unknown`), `None` when another attempt follows
/// or the claim had expired.
fn finish(app: &App, row: &Attempt, held: &str, lease: i64, outcome: SendOutcome, settings: &Settings, started: i64, now: i64) -> Result<Option<&'static str>, ApiErr> {
    let (state, error, code, sent_at, message_id, next, retry) = match outcome {
        SendOutcome::Sent { sent_at, message_id } => ("sent", None, None, Some(sent_at), Some(message_id), None, None),
        SendOutcome::Unknown { error } => ("unknown", Some(settings.redact(error)), None, None, None, Some(now), None),
        SendOutcome::Failed { error, code, retry_after } => {
            let retry = (held == "sending").then(|| retry_ms(row.attempt, code.as_deref(), retry_after)).flatten();
            ("failed", Some(settings.redact(error)), code.map(|c| settings.redact(c)), None, None, None, retry)
        }
    };
    let db = &app.db;
    let at = iso(now as u64);
    db.transaction(|| {
        let apply = retry.is_none().then_some(now);
        let n = db.execute(
            "UPDATE _sends SET state = ?2, error = ?3, provider_code = ?4, sent_at = ?5, message_id = ?6, due_at = ?7, apply_at = ?8, apply_error = NULL, updated_at = ?9, attempt_at = ?10
             WHERE id = ?1 AND state = ?11 AND due_at = ?12",
            params![row.id, state, error, code, sent_at, message_id, next, apply, at, started, held, lease],
        ).map_err(dberr)?;
        if n == 0 { return Ok(None); }
        if let Some(delay) = retry {
            let tag = new_id();
            let due = now.saturating_add(delay);
            db.execute(
                "INSERT INTO _sends (id, entity, record, connector, record_version, attempt, state, tag, mailbox, recipients, created_at, updated_at, owner, due_at)
                 SELECT ?2, entity, record, connector, record_version, attempt + 1, 'queued', ?2, mailbox, recipients, ?3, ?3, owner, ?4 FROM _sends WHERE id = ?1",
                params![row.id, tag, at, due],
            ).map_err(dberr)?;
            return Ok(None);
        } else if matches!(state, "failed" | "unknown") {
            notify(app, row, state, error.as_deref())?;
        }
        Ok(Some(state))
    }).map_err(dberr)?
}

/// When the entity last sent an email (`sent_at` of its latest sent email),
/// the mark of one stretch of sending that works.
fn last_sent(db: &Connection, entity: &str) -> Option<String> {
    db.query_row("SELECT MAX(sent_at) FROM _sends WHERE entity = ?1 AND state = 'sent'", params![entity], |r| r.get::<_, Option<String>>(0)).ok().flatten()
}

/// Tells the admins once when sending stops because the connector cannot
/// send at all, and once when an email goes out again after that. One
/// stretch of failures is keyed by the last email sent before it, so a
/// hundred failed emails tell them once.
fn connection_alerts(app: &App, row: &Attempt, done: Option<&str>, down: bool, error: Option<&str>, last_sent: Option<&str>, now: i64) {
    let mark = last_sent.unwrap_or("never");
    let down_id = format!("send-down-{}-{}", row.entity, mark);
    match done {
        Some("failed") if down => {
            // the mailbox is logged during the attempt, after `row` was read
            let mailbox: Option<String> = app.db.query_row("SELECT mailbox FROM _sends WHERE id = ?1", params![row.id], |r| r.get(0)).ok().flatten();
            let from = mailbox.or_else(|| row.mailbox.clone()).filter(|m| !m.is_empty()).map(|m| format!(" from {}", m)).unwrap_or_default();
            let error = error.unwrap_or("the connector is not ready").trim().trim_end_matches('.');
            let body = format!(
                "An email{} could not be sent at {}: {}. Every email will fail the same way until this is fixed, and the person who sent each one is told. Open Settings > Connectors and press Connect again.",
                from, crate::local_time(&app.contract, now.max(0) as u64), error,
            );
            crate::push::notify_admins(&app.db, &down_id, "Email sending stopped", &body, "#/Connectors");
        }
        Some("sent") if crate::push::admins_told(&app.db, &down_id) => {
            let body = format!("An email went out again at {}. Emails that failed while it was stopped are not sent again by themselves: send them again from their records.",
                crate::local_time(&app.contract, now.max(0) as u64));
            crate::push::notify_admins(&app.db, &format!("send-up-{}-{}", row.entity, mark), "Email sending working again", &body, "#/Connectors");
        }
        _ => {}
    }
}

fn reconcile(app: &App, row: &Attempt, edef: &Value, lease: i64, clock: &impl Fn() -> i64) -> Result<(), ApiErr> {
    let started = row.attempt_at.unwrap_or_else(clock);
    let since = iso(started.saturating_sub(2 * MINUTE).max(0) as u64);
    let lookup = match (sender(&row.connector), edef["send"].as_object(), row.mailbox.as_deref()) {
        (Some(sender), Some(options), Some(mailbox)) if super::connector_of(edef) == Some(row.connector.as_str()) => {
            sender.lookup(&row.entity, options, mailbox, &row.id, &since)
        }
        _ => Lookup::CannotLook,
    };
    let now = clock();
    let (next, first) = match lookup {
        Lookup::Found { sent_at, message_id } => {
            return finish(app, row, "unknown", lease, SendOutcome::Sent { sent_at, message_id }, &Settings::default(), started, now).map(|_| ());
        }
        Lookup::CannotLook => (None, row.first_empty),
        Lookup::NotFound { complete: false } => (Some(now + POLL), row.first_empty),
        Lookup::NotFound { complete: true } => match row.first_empty {
            Some(first) if now >= first + 10 * MINUTE => {
                let outcome = SendOutcome::Failed { error: "The email did not leave".into(), code: None, retry_after: None };
                return finish(app, row, "unknown", lease, outcome, &Settings::default(), started, now).map(|_| ());
            }
            Some(first) => (Some(first + 10 * MINUTE), Some(first)),
            None if now >= started + 3 * MINUTE => (Some(now + 10 * MINUTE), Some(now)),
            None => (Some(started + 3 * MINUTE), None),
        },
    };
    app.db.execute("UPDATE _sends SET due_at = ?2, first_empty = ?3 WHERE id = ?1 AND state = 'unknown' AND due_at = ?4",
        params![row.id, next, first, lease]).map_err(dberr)?;
    Ok(())
}

fn apply(app: &App, row: &Attempt, now: i64) -> Result<(), ApiErr> {
    let db = &app.db;
    let res = db.transaction(|| {
        let n = db.execute("UPDATE _sends SET apply_at = NULL, apply_error = NULL WHERE id = ?1 AND apply_at = ?2 AND state = ?3",
            params![row.id, row.apply_at, row.state]).map_err(dberr)?;
        if n == 0 || !row.is_latest(db)? { return Ok(()); }
        let edef = &app.contract["entities"][&row.entity];
        if super::connector_of(edef) != Some(row.connector.as_str()) { return Ok(()); }
        let Some(on) = contract::on_move(edef) else { return Ok(()) };
        let field = text(&edef["lifecycle"], "field");
        let to = text(&edef["send"]["results"], &row.state);
        let Ok(rec) = get_one(db, &row.entity, &row.record) else { return Ok(()) };
        let from = text(&rec, field);
        if from == to || (rec[field] != on["to"] && rec[field] != edef["send"]["results"]["unknown"]) { return Ok(()); }
        if !contract::moves(edef).any(|m| contract::from(m, from) && m["to"] == to && contract::allows_connector(m)) {
            return Err((422, "transition_not_allowed", "The record has no connector move for this send result".into(), None));
        }
        let mut body = json!({(field): to, "version": rec["version"]});
        for (f, _, fact) in connectors::from_fields(edef).into_iter().filter(|(_, _, f)| result_fact(edef, f).is_some()) {
            body[f] = match fact {
                "error" => json!(row.error),
                "sent_at" => json!(row.sent_at),
                "internet_message_id" => json!(row.message_id),
                _ => Value::Null,
            };
        }
        let actor = connectors::actor(&row.connector);
        let (name, surface) = crate::ctx();
        crate::set_ctx(&actor.name, "connector");
        let path = format!("/api/v1/records/{}/{}", row.entity, crate::path_encode(&row.record));
        let store = crate::documents::current_store();
        crate::documents::set_store(app.files.clone());
        let saved = crate::handle(db, &app.contract, &actor, "PATCH", &path, &body.to_string());
        crate::documents::set_store(store);
        crate::set_ctx(&name, &surface);
        saved.map(|_| ())
    }).map_err(dberr)?;
    if let Err(e) = res {
        let error = if e.1 == "transition_not_allowed" { "The record has no connector move for this send result" } else { "The record refused the send result move" };
        db.execute("UPDATE _sends SET apply_at = ?2, apply_error = ?3 WHERE id = ?1 AND apply_at = ?4 AND state = ?5",
            params![row.id, now + POLL, error, row.apply_at, row.state]).map_err(dberr)?;
    }
    Ok(())
}

/// Tells the person who sent it. The body names the email and gives the
/// error itself (already redacted), so the notification alone says what
/// happened; both only when the person may still read the email.
fn notify(app: &App, row: &Attempt, state: &str, error: Option<&str>) -> Result<(), ApiErr> {
    let Some(user) = row.owner.as_deref().and_then(|u| crate::users::actor_for(&app.db, u)) else { return Ok(()) };
    let edef = &app.contract["entities"][&row.entity];
    let rec = get_one(&app.db, &row.entity, &row.record).ok().filter(|rec| crate::access::can(&app.db, &app.contract, edef, &user, "read", rec));
    let can_open = rec.is_some();
    let (title, next) = if state == "failed" {
        ("Email send failed", "Open the email to check it and send it again.")
    } else {
        ("Email send result unknown", "Check the email log before trying to send again.")
    };
    let error = error.map(|e| e.trim().trim_end_matches('.')).filter(|e| !e.is_empty());
    let body = match (&rec, error) {
        (Some(rec), Some(error)) => {
            let name = crate::labels::template_for(&app.contract, edef, &user).and_then(|t| crate::labels::name(&app.db, edef, &t, rec));
            let name = name.map(|n| format!("“{}”: ", n.chars().take(120).collect::<String>())).unwrap_or_default();
            format!("{}{}. {}", name, error, next)
        }
        _ if state == "failed" => "Open the record or email log to see what happened.".to_string(),
        _ => next.to_string(),
    };
    let id = format!("send-{}-{}", row.id, state);
    let url = format!("#/{}/{}", row.entity, crate::path_encode(&row.record));
    let record = can_open.then_some((row.entity.as_str(), row.record.as_str()));
    crate::push::enqueue(&app.db, &user.name, &id, (title, Some(body.as_str()), can_open.then_some(url.as_str())), record, None)
}

pub(crate) fn list(app: &App, actor: &Actor, entity: &str, query: &str) -> Result<Value, ApiErr> {
    crate::need(actor, Scope::Build)?;
    let def = app.contract["entities"].get(entity).ok_or_else(|| (404, "unknown_entity", format!("unknown entity `{}`", entity), None))?;
    if super::connector_of(def).is_none() {
        return Err((422, "not_a_connector_entity", format!("{} has no `send` connector", entity), None));
    }
    let q: std::collections::HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
    let num = |name: &str, default| match q.get(name) {
        Some(v) => v.parse::<i32>().ok().filter(|n| *n >= 0).ok_or_else(|| (400, "bad_request", format!("{} must be a non-negative number", name), Some(name.into()))),
        None => Ok(default),
    };
    let limit = num("limit", 100)?.clamp(1, 500);
    let offset = num("offset", 0)?;
    let mut st = app.db.prepare("SELECT id, created_at, record, mailbox, recipients, state, COALESCE(error, apply_error), provider_code
        FROM _sends WHERE entity = ?1 ORDER BY created_at DESC, record_version DESC, attempt DESC, id DESC LIMIT ?2 OFFSET ?3").map_err(dberr)?;
    let items: Vec<Value> = st.query_map(params![entity, limit + 1, offset], |r| {
        let recipients = r.get::<_, Option<String>>(4)?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
        Ok(json!({"id": r.get::<_, String>(0)?, "when": r.get::<_, String>(1)?, "record": r.get::<_, String>(2)?, "mailbox": r.get::<_, Option<String>>(3)?,
            "recipients": recipients, "state": r.get::<_, String>(5)?, "error": r.get::<_, Option<String>>(6)?, "provider_code": r.get::<_, Option<String>>(7)?}))
    }).map_err(dberr)?.collect::<Result<_, _>>().map_err(dberr)?;
    let next = (items.len() as i32 > limit).then_some(i64::from(offset) + i64::from(limit));
    // a line shows recipients and mailbox: only for an email record the caller may read
    // (the page may then hold fewer lines than `limit`; `next_offset` still pages the log)
    let template = crate::labels::template_for(&app.contract, def, actor);
    let items: Vec<Value> = items.into_iter().take(limit as usize).filter_map(|mut item| {
        let record = get_one(&app.db, entity, text(&item, "record")).ok();
        if !actor.all_data && !record.as_ref().is_some_and(|r| crate::access::can(&app.db, &app.contract, def, actor, "read", r)) {
            return None;
        }
        item["label"] = json!(template.as_deref().zip(record.as_ref()).and_then(|(t, r)| crate::labels::name(&app.db, def, t, r)));
        Some(item)
    }).collect();
    Ok(json!({"items": items, "next_offset": next}))
}
