//! Time: date triggers and schedules.
//!
//! ```yaml
//! quote_expiry:
//!   run_as: ops_bot
//!   when: { entity: Quotation, date: valid_until, after: 1d }
//!   if: "status == 'Issued'"
//!   do: [ { move: expire } ]
//! sla_escalate:
//!   run_as: ops_bot
//!   every: hourly                   # hourly | daily at HH:MM | weekly on <day> at HH:MM
//!   for: { entity: Job, where: "status == 'Open' and hours_between(opened_at, now()) > 24" }
//!   do: [ { move: escalate } ]
//! ```
//!
//! - **A date trigger is a future queue row.** When a record is written and
//!   its date changes (or it is created), the row for its due time replaces
//!   the one queued for the old date. The key is (automation, record, date
//!   value), so a date fires once per record per value. A date with no time
//!   means 00:00 in `app.timezone`; deleting the record removes its row.
//! - **No firing for history.** When a date automation is added or changed
//!   (`sync`, on every contract load), it is armed from that moment: a pass
//!   pages through the existing records by id (a page per tick, never one
//!   long transaction) and arms those whose due time is still to come.
//! - **Schedules.** `last_slot` per automation: when the latest slot is newer,
//!   one pass over `for:` (paged by id) queues a run per matching record,
//!   keyed (automation, slot, record). After downtime or a pause it catches
//!   up once, with the latest slot, never once per missed slot. A new or
//!   changed schedule starts at the next slot.
//! - All times are in `app.timezone`, a fixed offset from UTC.
use super::{def_hash, insert_run, NewRun};
use crate::db::Db as Connection;
use crate::{params, unix_millis, ApiErr, App};
use serde_json::Value;

/// Records looked at per automation per tick, by a backfill or a schedule pass.
pub const SCAN_PAGE: usize = 300;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// `30d`, `12h`, `15m` as milliseconds.
pub fn duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let unit = match s.chars().last()? {
        'd' => DAY,
        'h' => HOUR,
        'm' => MINUTE,
        _ => return None,
    };
    s[..s.len() - 1].parse::<i64>().ok().filter(|n| (0..=36_500).contains(n)).map(|n| n * unit)
}

/// `when: { date: field, before|after: N }`: the field, and how long after
/// its moment the run is due (negative: before).
pub struct DateTrigger<'a> {
    pub field: &'a str,
    pub offset: i64,
}

pub fn date_trigger(def: &Value) -> Option<DateTrigger<'_>> {
    let when = def.get("when")?;
    let field = when.get("date")?.as_str()?;
    let n = |k: &str| when.get(k).and_then(|v| v.as_str()).and_then(duration);
    let offset = match (n("before"), n("after")) {
        (Some(b), None) => -b,
        (None, Some(a)) => a,
        _ => 0,
    };
    Some(DateTrigger { field, offset })
}

/// The moment a `date` (00:00 that day in the workspace's zone, `tz_min`
/// minutes from UTC) or `datetime` value stands for, in ms since 1970.
pub fn moment(v: &Value, tz_min: i32) -> Option<i64> {
    let s = v.as_str()?;
    let day = |t: &str| -> Option<i64> {
        let n = |r: std::ops::Range<usize>| t.get(r).and_then(|x| x.parse::<i64>().ok());
        Some(keelson_expr::time::days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?))
    };
    if s.len() == 10 {
        return Some(day(s)? * DAY - tz_min as i64 * MINUTE);
    }
    // a datetime, read in UTC (its day too: 07:30+08:00 is the day before in UTC)
    let utc = keelson_expr::normalize_datetime(s)?;
    let n = |r: std::ops::Range<usize>| utc.get(r).and_then(|x| x.parse::<i64>().ok());
    Some(day(&utc)? * DAY + n(11..13)? * HOUR + n(14..16)? * MINUTE + n(17..19)? * 1000)
}

/// A schedule: slots every `period` ms, at `anchor` ms past the local epoch.
#[derive(Debug, PartialEq)]
pub struct Every {
    pub period: i64,
    pub anchor: i64,
}

const DAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];

fn clock_time(s: &str) -> Option<i64> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m) = (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m) && s.trim().len() == 5).then_some(h * HOUR + m * MINUTE)
}

/// `hourly`, `daily at 09:00`, `weekly on monday at 08:30`.
pub fn parse_every(s: &str) -> Option<Every> {
    let s = s.trim().to_lowercase();
    if s == "hourly" {
        return Some(Every { period: HOUR, anchor: 0 });
    }
    if let Some(t) = s.strip_prefix("daily at ") {
        return Some(Every { period: DAY, anchor: clock_time(t)? });
    }
    let rest = s.strip_prefix("weekly on ")?;
    let (day, t) = rest.split_once(" at ")?;
    let d = DAYS.iter().position(|x| *x == day.trim() || x[..3] == *day.trim())? as i64;
    // 1970-01-01 was a Thursday: the first Monday is day 4
    Some(Every { period: 7 * DAY, anchor: ((4 + d) % 7) * DAY + clock_time(t)? })
}

impl Every {
    /// The latest slot at or before `now`, in ms since 1970.
    pub fn latest(&self, now: i64, tz_min: i32) -> i64 {
        let off = tz_min as i64 * MINUTE;
        (now + off - self.anchor).div_euclid(self.period) * self.period + self.anchor - off
    }
    pub fn next(&self, now: i64, tz_min: i32) -> i64 {
        self.latest(now, tz_min) + self.period
    }
}

pub fn every(def: &Value) -> Option<Every> {
    def.get("every").and_then(|e| e.as_str()).and_then(parse_every)
}

fn tz(contract: &Value) -> i32 {
    crate::timezone_offset(contract).unwrap_or(0)
}

/// An automation that runs on time: a date trigger or a schedule.
pub fn timed(def: &Value) -> bool {
    date_trigger(def).is_some() || def.get("every").is_some()
}

// ---- per-automation state, outside the contract

#[derive(Default)]
pub struct State {
    pub paused: bool,
    pub armed_hash: Option<String>,
    pub armed_from: Option<i64>,
    pub last_slot: Option<i64>,
    pub scan_slot: Option<i64>,
    pub scan_cursor: Option<String>,
}

pub fn state(db: &Connection, name: &str) -> State {
    db.query_row(
        "SELECT paused, armed_hash, armed_from, last_slot, scan_slot, scan_cursor FROM _automation_settings WHERE name = ?1",
        params![name],
        |r| Ok(State { paused: r.get::<_, i64>(0)? != 0, armed_hash: r.get(1)?, armed_from: r.get(2)?, last_slot: r.get(3)?, scan_slot: r.get(4)?, scan_cursor: r.get(5)? }),
    )
    .unwrap_or_default()
}

pub fn ensure_state(db: &Connection, name: &str) {
    let _ = db.execute("INSERT INTO _automation_settings (name, paused) VALUES (?1, 0) ON CONFLICT (name) DO NOTHING", params![name]);
}

/// On every contract load: a date automation or schedule that is new or
/// changed is armed from now. A date automation then backfills (records
/// written before it whose due time is still to come); a schedule starts
/// after the slot it is in.
pub fn sync(db: &Connection, contract: &Value) {
    let now = unix_millis() as i64;
    forget_gone(db, contract);
    for (name, def) in super::all(contract) {
        if !timed(def) {
            continue;
        }
        let h = fingerprint(contract, def);
        if state(db, name).armed_hash.as_deref() == Some(h.as_str()) {
            continue;
        }
        ensure_state(db, name);
        let (last_slot, cursor) = match every(def) {
            Some(e) => (Some(e.latest(now, tz(contract))), None),
            None => (None, Some(String::new())),
        };
        let _ = db.execute(
            "UPDATE _automation_settings SET armed_hash = ?2, armed_from = ?3, last_slot = ?4, scan_slot = NULL, scan_cursor = ?5 WHERE name = ?1",
            params![name, h, now, last_slot, cursor],
        );
        super::mark_queued();
    }
}

/// What arming depends on: the definition and the workspace's time zone, so a
/// changed zone re-arms (due times are worked out again).
fn fingerprint(contract: &Value, def: &Value) -> String {
    format!("{}@{}", def_hash(def), tz(contract))
}

/// An automation that is no longer a date automation or schedule in the
/// contract forgets how it was armed: if it comes back (a rollback, or removed
/// and added again), it is armed again from then, with a backfill.
fn forget_gone(db: &Connection, contract: &Value) {
    let Ok(mut st) = db.prepare("SELECT name FROM _automation_settings WHERE armed_hash IS NOT NULL") else { return };
    let names: Vec<String> = st.query_map(params![], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default();
    for name in names.iter().filter(|n| !super::get(contract, n).map(timed).unwrap_or(false)) {
        let _ = db.execute("UPDATE _automation_settings SET armed_hash = NULL, armed_from = NULL, last_slot = NULL, scan_slot = NULL, scan_cursor = NULL WHERE name = ?1", params![name]);
    }
}

// ---- date rows

/// After a write: a created record, or one whose date changed, is armed again.
pub fn on_write(db: &Connection, contract: &Value, name: &str, def: &Value, ev: &super::Event) -> Result<(), ApiErr> {
    let Some(dt) = date_trigger(def) else { return Ok(()) };
    let new = ev.new.get(dt.field).cloned().unwrap_or(Value::Null);
    if ev.old.as_ref().map(|o| o.get(dt.field).cloned().unwrap_or(Value::Null) == new).unwrap_or(false) {
        return Ok(());
    }
    arm(db, contract, name, def, &ev.entity, &ev.id, &new)
}

/// Queues the run for a record's date (`value`), replacing a row queued for
/// another date. A run already made for this date is not made again; a due
/// time before the automation was armed is history and is not queued.
pub fn arm(db: &Connection, contract: &Value, name: &str, def: &Value, ent: &str, id: &str, value: &Value) -> Result<(), ApiErr> {
    let Some(dt) = date_trigger(def) else { return Ok(()) };
    let key = format!("{}/{}/{}/date:{}", name, ent, id, value.as_str().unwrap_or(""));
    db.execute(
        "DELETE FROM _automation_runs WHERE automation = ?1 AND entity = ?2 AND record_id = ?3 AND status = 'queued' AND step = 0 AND \"key\" != ?4",
        params![name, ent, id, key],
    )
    .map_err(crate::dberr)?;
    let Some(due) = moment(value, tz(contract)).map(|m| m + dt.offset) else { return Ok(()) };
    let existing = db.query_row("SELECT status, step FROM _automation_runs WHERE \"key\" = ?1", params![key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).ok();
    match existing {
        // the trigger's offset may have changed
        Some((s, 0)) if s == "queued" => {
            db.execute("UPDATE _automation_runs SET due_at = ?2 WHERE \"key\" = ?1", params![key, due]).map_err(crate::dberr)?;
            Ok(())
        }
        Some(_) => Ok(()),
        None if due < state(db, name).armed_from.unwrap_or(i64::MIN) => Ok(()),
        None => insert_run(db, &NewRun::timed(name, def, ent, id, key, due)).map(|_| ()),
    }
}

/// A deleted record's future date rows go with it.
pub fn on_delete(db: &Connection, ent: &str, id: &str) {
    let _ = db.execute("DELETE FROM _automation_runs WHERE entity = ?1 AND record_id = ?2 AND status = 'queued' AND step = 0 AND \"key\" LIKE '%/date:%'", params![ent, id]);
}

// ---- the tick: backfills and schedule passes

/// One page of `ent`'s records after `cursor`, by id.
fn page(db: &Connection, ent: &str, cursor: &str) -> Vec<Value> {
    let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE id > ?1 ORDER BY id LIMIT ?2", ent);
    let Ok(mut st) = db.prepare(&sql) else { return vec![] };
    st.query_map(params![cursor, SCAN_PAGE as i64], |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?)))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

/// Where a pass stands after a page: the last id, or `None` when it is done.
fn advance(db: &Connection, name: &str, recs: &[Value]) {
    let next = if recs.len() < SCAN_PAGE { None } else { recs.last().and_then(|r| r["id"].as_str()).map(String::from) };
    let _ = db.execute("UPDATE _automation_settings SET scan_cursor = ?2 WHERE name = ?1", params![name, next]);
}

/// Before the runs: a page of each backfill, and each schedule whose slot has
/// come (a page of its pass). Paused schedules wait, and catch up once.
pub fn tick(app: &App, deadline: u64) {
    let now = unix_millis() as i64;
    for (name, def) in super::all(&app.contract) {
        if unix_millis() >= deadline {
            return; // the rest next tick
        }
        let st = state(&app.db, name);
        if date_trigger(def).is_some() {
            if let Some(cursor) = st.scan_cursor.as_deref() {
                backfill(app, name, def, cursor);
            }
        } else if let (Some(e), false) = (every(def), st.paused) {
            schedule(app, name, def, &e, st, now);
        }
    }
}

fn backfill(app: &App, name: &str, def: &Value, cursor: &str) {
    let (Some(dt), ent) = (date_trigger(def), super::entity_of(def)) else { return };
    let recs = page(&app.db, ent, cursor);
    for r in &recs {
        let _ = arm(&app.db, &app.contract, name, def, ent, r["id"].as_str().unwrap_or(""), r.get(dt.field).unwrap_or(&Value::Null));
    }
    advance(&app.db, name, &recs);
}

fn schedule(app: &App, name: &str, def: &Value, e: &Every, st: State, now: i64) {
    let latest = e.latest(now, tz(&app.contract));
    let (slot, cursor) = match st.last_slot {
        None => {
            ensure_state(&app.db, name);
            let _ = app.db.execute("UPDATE _automation_settings SET last_slot = ?2 WHERE name = ?1", params![name, latest]);
            return;
        }
        // a new slot: one pass, for the latest slot only
        Some(last) if latest > last => {
            let _ = app.db.execute("UPDATE _automation_settings SET last_slot = ?2, scan_slot = ?2, scan_cursor = '' WHERE name = ?1", params![name, latest]);
            (latest, String::new())
        }
        _ => match (st.scan_slot, st.scan_cursor) {
            (Some(s), Some(c)) => (s, c),
            _ => return,
        },
    };
    let ent = super::entity_of(def);
    let Some(edef) = app.contract.pointer(&format!("/entities/{}", ent)) else { return };
    let filter = def.pointer("/for/where").and_then(|w| w.as_str());
    let recs = page(&app.db, ent, &cursor);
    for r in &recs {
        let id = r["id"].as_str().unwrap_or("");
        let wanted = match filter {
            None => true,
            Some(src) => super::run::matches(app, ent, edef, r.clone(), src),
        };
        if wanted {
            let _ = insert_run(&app.db, &NewRun::timed(name, def, ent, id, format!("{}/slot:{}/{}", name, crate::iso(slot as u64), id), now));
        }
    }
    advance(&app.db, name, &recs);
}

/// When the clock next has something to do for these automations: now for a
/// pass under way or a slot not yet taken, else the next slot. Paused
/// schedules are left out (their runs wait).
pub fn next_tick(db: &Connection, contract: &Value) -> Option<i64> {
    let now = unix_millis() as i64;
    let mut out: Option<i64> = None;
    for (name, def) in super::all(contract).into_iter().filter(|(_, d)| timed(d)) {
        let st = state(db, name);
        let at = match every(def) {
            _ if st.scan_cursor.is_some() && !(st.paused && every(def).is_some()) => Some(now),
            Some(_) if st.paused => None,
            Some(e) if st.last_slot.map(|l| e.latest(now, tz(contract)) > l).unwrap_or(true) => Some(now),
            Some(e) => Some(e.next(now, tz(contract))),
            None => None,
        };
        out = match (out, at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    out
}
