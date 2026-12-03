//! The runner: works through the queued runs that are due, one action at a
//! time, each action an ordinary request through `handle`.
//!
//! - A run looks its automation up in the live contract: removed or renamed
//!   (or now watching another entity), it is `cancelled`; its record gone, it
//!   is `skipped`; its `if` not true when it starts, `skipped` too.
//! - Each action and the run's `step` are written in one transaction, so a run
//!   that stops part way continues after the last action it completed and
//!   never repeats one. The step is moved on only from the value this runner
//!   read, so two runners on one database never both make an action.
//! - Server and database errors are retried after 1 minute, 10 minutes and an
//!   hour; a refusal by the rules fails the run at once. Failing again with
//!   the same error adds to the run's error count instead of adding a row.
use super::{actor, def_hash, entity_of, get, next_due, set_chain, started, Chain, MAX_WRITES};
use crate::auth::Actor;
use crate::lookups::Loader;
use crate::{get_one, handle, params, unix_millis, work_out, ApiErr, App};
use serde_json::{json, Map, Value};

/// What one call of the runner did.
#[derive(Debug, Default, PartialEq)]
pub struct Slice {
    /// Runs taken up (finished, failed, retried later or left for another runner).
    pub ran: usize,
    /// Runs are still due: call again (after other work).
    pub more: bool,
    /// A run needs file bytes the host must fetch first (Cloudflare R2); it
    /// stays queued and due.
    pub fetch: bool,
}

/// When a run that met a server or database error is tried again, by attempt.
pub const RETRY_MS: [u64; 3] = [60_000, 600_000, 3_600_000];

/// The delay before attempt `attempts + 1`, or `None` once retries are spent.
pub fn retry_delay(attempts: i64) -> Option<u64> {
    usize::try_from(attempts).ok().filter(|a| *a >= 1).and_then(|a| RETRY_MS.get(a - 1).copied())
}

/// Is this a passing failure (a server or database error) rather than a
/// refusal by the rules, which would only fail again?
pub fn transient(e: &ApiErr) -> bool {
    e.0 >= 500 || e.1 == "db_error"
}

struct Run {
    id: String,
    automation: String,
    entity: String,
    record_id: String,
    step: i64,
    attempts: i64,
    error: Option<String>,
    error_count: i64,
    root: String,
    depth: i64,
    fired_by: Option<String>,
    def_hash: Option<String>,
}

/// One request an action makes.
struct Req {
    method: &'static str,
    path: String,
    body: Value,
}

/// How a run ended this time.
enum End {
    Finished,
    /// File bytes must be fetched first; the run stays queued.
    Fetch,
}

/// Runs what is due, up to `max_runs` runs or about `budget_ms` milliseconds,
/// so it never holds up requests for long. The host calls it on a timer and
/// after a request that queued something.
pub fn run_due(app: &App, max_runs: usize, budget_ms: u64) -> Slice {
    crate::set_clock(&app.contract);
    crate::documents::set_store(app.files.clone());
    let saved = crate::ctx();
    let start = unix_millis();
    // the clock first, inside the same budget: backfills of date automations,
    // and schedule slots that have come
    super::clock::tick(app, start + budget_ms);
    let mut slice = Slice::default();
    let mut started: std::collections::HashMap<String, i64> = Default::default();
    'outer: while slice.ran < max_runs {
        let due = due_runs(app, max_runs - slice.ran);
        if due.is_empty() {
            break;
        }
        for run in due {
            if unix_millis().saturating_sub(start) >= budget_ms {
                break 'outer;
            }
            slice.ran += 1;
            if run.fired_by.as_deref() == Some("clock") && !may_start(app, &run, &mut started) {
                continue;
            }
            if matches!(run_one(app, run), End::Fetch) {
                slice.fetch = true;
                break 'outer;
            }
        }
    }
    crate::set_ctx(&saved.0, &saved.1);
    set_chain(None);
    slice.more = next_due(&app.db, &app.contract).map(|d| d <= unix_millis()).unwrap_or(false);
    slice
}

/// Runs the clock fires that one automation may start in a minute. A backlog
/// (a paused date automation resumed, many records due at once) drains over
/// the minutes that follow instead of all at once.
pub const CLOCK_RUNS_PER_MINUTE: i64 = 100;

/// The clock's runs of an automation finished or failed in the last minute:
/// read through the index on (automation, updated_at), so only that minute's
/// rows, however long the history.
pub const RECENT_CLOCK_RUNS: &str = "SELECT COUNT(*) FROM _automation_runs WHERE automation = ?1 AND updated_at > ?2 AND fired_by = 'clock' AND status != 'queued'";

/// May this run the clock fired start now? If its automation has started its
/// share this minute, the run waits a minute.
fn may_start(app: &App, run: &Run, started: &mut std::collections::HashMap<String, i64>) -> bool {
    let now = unix_millis();
    let n = started.entry(run.automation.clone()).or_insert_with(|| {
        app.db
            .query_row(
                RECENT_CLOCK_RUNS,
                params![run.automation, crate::iso(now.saturating_sub(60_000))],
                |r| r.get(0),
            )
            .unwrap_or(0)
    });
    if *n >= CLOCK_RUNS_PER_MINUTE {
        let _ = app.db.execute("UPDATE _automation_runs SET due_at = ?2 WHERE id = ?1 AND status = 'queued'", params![run.id, (now + 60_000) as i64]);
        return false;
    }
    *n += 1;
    true
}

fn due_runs(app: &App, limit: usize) -> Vec<Run> {
    let sql = "SELECT id, automation, entity, record_id, step, attempts, error, error_count, root, depth, fired_by, def_hash FROM _automation_runs \
               WHERE status = 'queued' AND due_at <= ?1 AND automation NOT IN (SELECT name FROM _automation_settings WHERE paused = 1) \
               ORDER BY due_at, id LIMIT ?2";
    let Ok(mut st) = app.db.prepare(sql) else { return vec![] };
    st.query_map(params![unix_millis() as i64, limit as i64], |r| {
        Ok(Run {
            id: r.get(0)?,
            automation: r.get(1)?,
            entity: r.get(2)?,
            record_id: r.get(3)?,
            step: r.get(4)?,
            attempts: r.get(5)?,
            error: r.get(6)?,
            error_count: r.get(7)?,
            root: r.get(8)?,
            depth: r.get(9)?,
            fired_by: r.get(10)?,
            def_hash: r.get(11)?,
        })
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

fn run_one(app: &App, mut run: Run) -> End {
    let contract = &app.contract;
    let def = get(contract, &run.automation).filter(|d| entity_of(d) == run.entity);
    let edef = contract.get("entities").and_then(|e| e.get(&run.entity));
    let (Some(def), Some(edef)) = (def, edef) else {
        return end(app, &run, "cancelled", Some("the automation is no longer in the contract (removed, renamed or watching another entity)".into()));
    };
    // a run part way through continues only the definition it started with:
    // its step counts actions of that list, not of a new one
    let begun = started(&app.db, &run.id, run.step);
    if begun && run.def_hash.as_deref() != Some(def_hash(def).as_str()) {
        return end(app, &run, "cancelled", Some(format!("the automation was changed after this run had made {} of its actions", run.step)));
    }
    let Some(rec) = load(app, &run.entity, edef, &run.record_id) else { return end(app, &run, "skipped", Some("the record no longer exists".into())) };
    if !begun {
        // not started: it runs the definition as it is now, and is held to it
        let h = def_hash(def);
        let _ = app.db.execute("UPDATE _automation_runs SET def_hash = ?2 WHERE id = ?1 AND step = 0", params![run.id, h]);
        run.def_hash = Some(h);
        match condition(app, &run.entity, edef, &rec, def) {
            Ok(true) => {}
            Ok(false) => return end(app, &run, "skipped", Some("its `if` was not true when the run started".into())),
            Err(e) => return fail(app, &run, (422, "rule_error", e, None)),
        }
    }
    let actions = def.get("do").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let who = actor(&run.automation, def);
    for (i, action) in actions.iter().enumerate().skip(run.step.max(0) as usize) {
        if writes(app, &run.root) >= MAX_WRITES {
            let msg = format!("stopped: the automations started by one change may make at most {} writes", MAX_WRITES);
            return fail(app, &run, (422, "too_many_writes", msg, None));
        }
        // each action sees the record as the actions before it left it
        let Some(rec) = load(app, &run.entity, edef, &run.record_id) else { return end(app, &run, "skipped", Some("the record no longer exists".into())) };
        // the linked records, each on its own
        if let Some(fe) = action.get("for_each") {
            match for_each(app, &run, &who, i as i64, def, &rec, fe) {
                Ok(()) => {
                    run.step = i as i64 + 1;
                    continue;
                }
                Err(end) => return end,
            }
        }
        // a notification writes no record: it is queued for the people it names (push.rs)
        if action.get("notify").is_some() {
            if let Err(e) = execute_notify(app, &run, i as i64, def, edef, &rec, action) {
                return match e.1 {
                    "run_moved_on" => End::Finished,
                    _ => fail(app, &run, e),
                };
            }
            run.step = i as i64 + 1;
            continue;
        }
        let req = match request(app, &run.entity, edef, &rec, action) {
            Ok(r) => r,
            Err(msg) => return fail(app, &run, (422, "rule_error", msg, None)),
        };
        if let Err(e) = execute(app, &run, &who, i as i64, &req) {
            return match e.1 {
                // another runner made this step: it carries on with the run
                "run_moved_on" => End::Finished,
                "fetch_needed" => End::Fetch,
                _ => fail(app, &run, e),
            };
        }
        run.step = i as i64 + 1;
    }
    end(app, &run, "done", None)
}

/// The record as rules see it (totals, computed values, links), or `None` if it is gone.
fn load(app: &App, ent: &str, edef: &Value, id: &str) -> Option<Value> {
    let mut rec = get_one(&app.db, ent, id).ok()?;
    work_out(&Loader::new(&app.db, &app.contract), ent, edef, Some(id), &mut rec);
    Some(rec)
}

/// Works expression `src` out on the record, with the links it reads.
fn eval(app: &App, ent: &str, edef: &Value, rec: &Value, src: &str) -> Result<Value, String> {
    let mut r = rec.clone();
    Loader::new(&app.db, &app.contract).attach_for(ent, edef, &mut r, 0, Some(src));
    keelson_expr::parse(src).and_then(|e| keelson_expr::eval(&e, &keelson_engine::bindings(edef, &r))).map_err(|e| format!("`{}` could not be worked out: {}", src, e.0))
}

/// Is `src` (a schedule's `where`) true of `rec`, a record as stored?
pub(super) fn matches(app: &App, ent: &str, edef: &Value, mut rec: Value, src: &str) -> bool {
    let id = rec.get("id").and_then(|i| i.as_str()).map(String::from);
    work_out(&Loader::new(&app.db, &app.contract), ent, edef, id.as_deref(), &mut rec);
    eval(app, ent, edef, &rec, src) == Ok(Value::Bool(true))
}

fn condition(app: &App, ent: &str, edef: &Value, rec: &Value, def: &Value) -> Result<bool, String> {
    let Some(src) = def.get("if").and_then(|i| i.as_str()) else { return Ok(true) };
    match eval(app, ent, edef, rec, src)? {
        Value::Bool(b) => Ok(b),
        Value::Null => Ok(false),
        other => Err(format!("`if` must give true or false, but gave {}", keelson_expr::kind_of(&other))),
    }
}

fn values(app: &App, ent: &str, edef: &Value, rec: &Value, set: Option<&Value>) -> Result<Value, String> {
    let mut out = Map::new();
    for (k, src) in set.and_then(|s| s.as_object()).into_iter().flatten() {
        out.insert(k.clone(), eval(app, ent, edef, rec, src.as_str().unwrap_or(""))?);
    }
    Ok(Value::Object(out))
}

/// The record an action changes: the record that fired, or (`record:`) the
/// parent its `part_of` field points at.
fn target(edef: &Value, ent: &str, rec: &Value, record: Option<&Value>) -> Result<(String, String), String> {
    let id = rec.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
    let Some(field) = record.and_then(|r| r.as_str()) else { return Ok((ent.to_string(), id)) };
    let pent = crate::lookups::ref_target(edef, field).ok_or_else(|| format!("`{}` is not a link of {}", field, ent))?;
    let pid = rec.get(field).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| format!("`{}` is empty, so there is no {} to change", field, pent))?;
    Ok((pent.to_string(), pid.to_string()))
}

fn request(app: &App, ent: &str, edef: &Value, rec: &Value, action: &Value) -> Result<Req, String> {
    if let Some(u) = action.get("update") {
        let (tent, tid) = target(edef, ent, rec, u.get("record"))?;
        let body = values(app, ent, edef, rec, u.get("set"))?;
        return Ok(Req { method: "PATCH", path: format!("/api/v1/records/{}/{}", tent, tid), body });
    }
    if let Some(name) = action.get("move").and_then(|m| m.as_str()) {
        let (tent, tid) = target(edef, ent, rec, action.get("record"))?;
        let tdef = app.contract.pointer(&format!("/entities/{}", tent)).ok_or_else(|| format!("`{}` is not an entity", tent))?;
        let field = tdef.pointer("/lifecycle/field").and_then(|f| f.as_str()).ok_or_else(|| format!("{} has no lifecycle", tent))?;
        let cur = if tent == ent && tid == rec["id"].as_str().unwrap_or("") { rec.clone() } else { get_one(&app.db, &tent, &tid).map_err(|e| e.2)? };
        let to = named_move(tdef, &tent, field, &cur, name)?;
        return Ok(Req { method: "PATCH", path: format!("/api/v1/records/{}/{}", tent, tid), body: json!({ field: to }) });
    }
    if let Some(c) = action.get("create") {
        let tent = c.get("entity").and_then(|e| e.as_str()).unwrap_or("");
        let body = values(app, ent, edef, rec, c.get("data"))?;
        return Ok(Req { method: "POST", path: format!("/api/v1/records/{}", tent), body });
    }
    Err("an action must be update, move or create".into())
}

/// The state move `name` leads to, if it is exactly the move a write to that
/// state would make from where the record is now (the write path finds a move
/// by its from and to states, so another move to the same state must not be
/// the one it picks).
fn named_move(tdef: &Value, tent: &str, field: &str, cur: &Value, name: &str) -> Result<Value, String> {
    let ts = tdef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).map(|a| a.as_slice()).unwrap_or(&[]);
    let t = ts.iter().find(|t| t.get("name").and_then(|n| n.as_str()) == Some(name)).ok_or_else(|| format!("`{}` is not a move of {}", name, tent))?;
    let to = t.get("to").cloned().unwrap_or(Value::Null);
    let state = cur.get(field).cloned().unwrap_or(Value::Null);
    let from = t.get("from").and_then(|f| f.as_array());
    if !from.map(|f| f.contains(&state)).unwrap_or(false) {
        return Err(format!("cannot {}: this {} is {}, and {} starts from {}", name, tent, state, name, t.get("from").cloned().unwrap_or(Value::Null)));
    }
    let picked = keelson_engine::find_move(tdef, Some(cur), &json!({ field: to.clone() }));
    if picked.and_then(|p| p.get("name")) != t.get("name") {
        return Err(format!("cannot {}: from {} the move to {} is another one", name, state, to));
    }
    Ok(to)
}

/// Makes one action and moves the run's step on, together. The writes the
/// action makes fire further automations as part of this run's chain.
fn execute(app: &App, run: &Run, who: &Actor, step: i64, req: &Req) -> Result<(), ApiErr> {
    let db = &app.db;
    set_chain(Some(Chain { root: run.root.clone(), depth: run.depth, fired_by: run.fired_by.clone() }));
    crate::set_ctx(&who.name, &format!("automation run {}", run.id));
    let done = db.transaction(|| -> Result<(), ApiErr> {
        handle(db, &app.contract, who, req.method, &req.path, &req.body.to_string())?;
        let n = db
            .execute("UPDATE _automation_runs SET step = ?2, updated_at = ?3 WHERE id = ?1 AND step = ?4 AND status = 'queued'", params![run.id, step + 1, crate::now(), step])
            .map_err(crate::dberr)?;
        if n != 1 {
            return Err((409, "run_moved_on", "another runner already made this step".into(), None));
        }
        Ok(())
    });
    set_chain(None);
    match done {
        Ok(r) => r,
        Err(e) => Err((503, "db_error", e.message, None)),
    }
}

/// Queues one `notify` action's notifications and moves the run's step on, together.
fn execute_notify(app: &App, run: &Run, step: i64, def: &Value, edef: &Value, rec: &Value, action: &Value) -> Result<(), ApiErr> {
    let db = &app.db;
    let done = db.transaction(|| -> Result<(), ApiErr> {
        crate::push::notify(app, &run.automation, def, &run.entity, edef, rec, action)?;
        let n = db
            .execute("UPDATE _automation_runs SET step = ?2, updated_at = ?3 WHERE id = ?1 AND step = ?4 AND status = 'queued'", params![run.id, step + 1, crate::now(), step])
            .map_err(crate::dberr)?;
        if n != 1 {
            return Err((409, "run_moved_on", "another runner already made this step".into(), None));
        }
        Ok(())
    });
    match done {
        Ok(r) => r,
        Err(e) => Err((503, "db_error", e.message, None)),
    }
}

/// How many writes the runs of one root event have made: their steps, and
/// the actions made on each linked record of a `for_each`.
fn writes(app: &App, root: &str) -> i64 {
    let steps: i64 = app.db.query_row("SELECT COALESCE(SUM(step), 0) FROM _automation_runs WHERE root = ?1", params![root], |r| r.get(0)).unwrap_or(0);
    let children: i64 = app.db.query_row("SELECT COALESCE(SUM(writes), 0) FROM _automation_children WHERE root = ?1", params![root], |r| r.get(0)).unwrap_or(0);
    steps + children
}

/// The records of `ent` whose ref `via` points at `id`, oldest first.
fn linked(app: &App, ent: &str, via: &str, id: &str) -> Result<Vec<Value>, ApiErr> {
    let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE {} = ?1 ORDER BY created_at, id", ent, app.db.data_field(via));
    let mut st = app.db.prepare(&sql).map_err(crate::dberr)?;
    let rows = st
        .query_map(params![id], |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?)))
        .map_err(crate::dberr)?;
    Ok(rows.flatten().collect())
}

/// The conditions that decide whether a linked record's notification is
/// sent, as expressions on that record: the `for_each`'s `where`, and the
/// automation's own (`if`, a date, a schedule's `where`) read through the
/// link back (`deal.amount` for `amount`).
fn child_conditions(def: &Value, via: &str, cond: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = cond.map(String::from).into_iter().collect();
    for src in crate::push::conditions(def) {
        let Ok(ast) = keelson_expr::parse(&src) else {
            out.push(src);
            continue;
        };
        for p in keelson_expr::paths(&ast).iter().filter(|p| !matches!(p[0].as_str(), "null" | "true" | "false")) {
            out.push(format!("{}.{}", via, p.join(".")));
        }
    }
    out
}

/// A `for_each` action: its actions on each record of `entity` linked to the
/// record that fired through `via` (and `where` holds), as `run_as`. Each
/// record's actions are made together, in one transaction with a row
/// counting them (`_automation_children`), so a record done is never done
/// again, by a resumed run or another runner. A refusal by the rules undoes
/// that record's actions only: it is recorded and the others go on; at the
/// end the run fails, naming them, and "Run again" retries just those (a
/// record no longer reached is marked `skipped`). A server or database error
/// stops the run for a retry as any action's does. Where a write cannot be
/// undone (the Cloudflare Worker), the row counts each action as it is made,
/// so a retry finishes that record from the next one.
fn for_each(app: &App, run: &Run, who: &Actor, step: i64, def: &Value, rec: &Value, fe: &Value) -> Result<(), End> {
    let ent = fe.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let via = fe.get("via").and_then(|e| e.as_str()).unwrap_or("");
    let cond = fe.get("where").and_then(|w| w.as_str());
    let actions = fe.get("do").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let Some(cdef) = app.contract.pointer(&format!("/entities/{}", ent)) else {
        return Err(fail(app, run, (422, "rule_error", format!("`{}` is not an entity", ent), None)));
    };
    let id = rec.get("id").and_then(|i| i.as_str()).unwrap_or("");
    // what this step did before, per record: (status, actions made)
    let before: std::collections::HashMap<String, (String, i64)> = {
        let mut st = match app.db.prepare("SELECT record_id, status, writes FROM _automation_children WHERE run_id = ?1 AND step = ?2") {
            Ok(s) => s,
            Err(e) => return Err(fail(app, run, crate::dberr(e))),
        };
        let rows: Vec<(String, String, i64)> = st.query_map(params![run.id, step], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map(|r| r.flatten().collect()).unwrap_or_default();
        rows.into_iter().map(|(i, s, w)| (i, (s, w))).collect()
    };
    let all = match linked(app, ent, via, id) {
        Ok(a) => a,
        Err(e) => return Err(fail(app, run, e)),
    };
    // the records the automation's role may read, not done yet in this run, where `where` holds; and
    // one it began on a database that cannot undo (some of its actions made), to finish whatever it holds now
    let mut todo: Vec<(String, i64)> = vec![];
    for c in all {
        let cid = c.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
        match before.get(&cid) {
            Some((s, _)) if s == "done" => continue,
            Some((_, w)) if *w > 0 => {
                todo.push((cid, *w));
                continue;
            }
            _ => {}
        }
        if !crate::access::can(&app.db, &app.contract, cdef, who, "read", &c) {
            continue;
        }
        if let Some(src) = cond {
            if !matches(app, ent, cdef, c.clone(), src) {
                continue;
            }
        }
        todo.push((cid, 0));
    }
    if todo.len() > super::MAX_CHILDREN {
        let msg = format!("for_each: {} {} records match, and one for_each goes through at most {}; nothing was changed", todo.len(), ent, super::MAX_CHILDREN);
        return Err(fail(app, run, (422, "too_many_records", msg, None)));
    }
    // a record refused before that this step no longer reaches (deleted, `where` no longer holds): not retried
    for (cid, (s, _)) in &before {
        if s != "done" && s != "skipped" && !todo.iter().any(|(t, _)| t == cid) {
            let _ = app.db.execute(
                "UPDATE _automation_children SET status = 'skipped', error = ?5, updated_at = ?6 WHERE run_id = ?1 AND step = ?2 AND entity = ?3 AND record_id = ?4 AND status <> 'done'",
                params![run.id, step, ent, cid, "no longer reached: deleted, not readable, or `where` no longer holds", crate::now()],
            );
        }
    }
    let deciding = child_conditions(def, via, cond);
    let mut refused: Vec<String> = vec![];
    for (cid, made) in &todo {
        if writes(app, &run.root) + actions.len() as i64 - made > MAX_WRITES {
            let msg = format!("stopped: the automations started by one change may make at most {} writes", MAX_WRITES);
            return Err(fail(app, run, (422, "too_many_writes", msg, None)));
        }
        set_chain(Some(Chain { root: run.root.clone(), depth: run.depth, fired_by: run.fired_by.clone() }));
        crate::set_ctx(&who.name, &format!("automation run {}", run.id));
        let done = app.db.transaction(|| -> Result<(), ApiErr> {
            for (k, a) in actions.iter().enumerate().skip(*made as usize) {
                // each action sees the record as the ones before it left it
                let Some(c) = load(app, ent, cdef, cid) else { return Err((404, "not_found", "the record no longer exists".into(), None)) };
                if a.get("notify").is_some() {
                    crate::push::notify_deciding(app, &run.automation, &deciding, ent, cdef, &c, a)?;
                } else {
                    let req = request(app, ent, cdef, &c, a).map_err(|m| (422, "rule_error", m, None))?;
                    handle(&app.db, &app.contract, who, req.method, &req.path, &req.body.to_string())?;
                }
                // with the action, as the run's step is: where a write cannot be undone (the
                // Cloudflare Worker), a retry continues after the last action made, never repeats one
                let status = if k + 1 == actions.len() { "done" } else { "running" };
                let n = app
                    .db
                    .execute(
                        "INSERT INTO _automation_children (run_id, step, entity, record_id, root, status, error, writes, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8) \
                         ON CONFLICT (run_id, step, entity, record_id) DO UPDATE SET status = ?6, error = NULL, writes = ?7, updated_at = ?8 \
                         WHERE _automation_children.status <> 'done' AND _automation_children.writes = ?9",
                        params![run.id, step, ent, cid, run.root, status, k as i64 + 1, crate::now(), k as i64],
                    )
                    .map_err(crate::dberr)?;
                if n != 1 {
                    return Err((409, "run_moved_on", "another runner already made this step".into(), None));
                }
            }
            Ok(())
        });
        set_chain(None);
        let outcome = match done {
            Ok(r) => r,
            Err(e) => Err((503, "db_error", e.message, None)),
        };
        match outcome {
            Ok(()) => {}
            Err(e) if e.1 == "run_moved_on" => return Err(End::Finished),
            Err(e) if e.1 == "fetch_needed" => return Err(End::Fetch),
            Err(e) if transient(&e) => return Err(fail(app, run, e)),
            Err(e) => {
                // refused by the rules: this record's actions are undone; recorded, never forced
                let msg = format!("{} ({})", e.2, e.1);
                let n = app.db.execute(
                    "INSERT INTO _automation_children (run_id, step, entity, record_id, root, status, error, writes, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'failed', ?6, 0, ?7) \
                     ON CONFLICT (run_id, step, entity, record_id) DO UPDATE SET status = 'failed', error = ?6, updated_at = ?7 WHERE _automation_children.status <> 'done'",
                    params![run.id, step, ent, cid, run.root, msg, crate::now()],
                );
                match n {
                    // another runner finished this record meanwhile: it carries on with the run
                    Ok(0) => return Err(End::Finished),
                    Ok(_) => refused.push(format!("{} `{}`: {}", ent, cid, msg)),
                    Err(e) => return Err(fail(app, run, crate::dberr(e))),
                }
            }
        }
    }
    if !refused.is_empty() {
        let shown: Vec<&str> = refused.iter().take(5).map(|s| s.as_str()).collect();
        let more = if refused.len() > 5 { format!("; and {} more", refused.len() - 5) } else { String::new() };
        let msg = format!("for_each: {} of {} {} records were refused: {}{}", refused.len(), todo.len(), ent, shown.join("; "), more);
        return Err(fail(app, run, (422, "records_refused", msg, None)));
    }
    // all done: the run moves on past this action
    let n = app
        .db
        .execute("UPDATE _automation_runs SET step = ?2, updated_at = ?3 WHERE id = ?1 AND step = ?4 AND status = 'queued'", params![run.id, step + 1, crate::now(), step]);
    match n {
        Ok(1) => Ok(()),
        Ok(_) => Err(End::Finished),
        Err(e) => Err(fail(app, run, crate::dberr(e))),
    }
}

fn end(app: &App, run: &Run, status: &str, note: Option<String>) -> End {
    let _ = app.db.execute(
        "UPDATE _automation_runs SET status = ?2, error = ?3, updated_at = ?4 WHERE id = ?1 AND status = 'queued' AND step = ?5",
        params![run.id, status, note.or_else(|| if status == "done" { None } else { run.error.clone() }), crate::now(), run.step],
    );
    End::Finished
}

/// A failed attempt: queued again later for a passing error while retries
/// remain, otherwise `failed`. The same error again adds to the count.
fn fail(app: &App, run: &Run, e: ApiErr) -> End {
    let msg = format!("{} ({})", e.2, e.1);
    let count = if run.error.as_deref() == Some(msg.as_str()) { run.error_count + 1 } else { 1 };
    let attempts = run.attempts + 1;
    let retry = if transient(&e) { retry_delay(attempts) } else { None };
    let (status, due) = match retry {
        Some(ms) => ("queued", unix_millis() + ms),
        None => ("failed", unix_millis()),
    };
    let _ = app.db.execute(
        "UPDATE _automation_runs SET status = ?2, error = ?3, error_count = ?4, attempts = ?5, due_at = ?6, updated_at = ?7 WHERE id = ?1 AND status = 'queued' AND step = ?8",
        params![run.id, status, msg, count, attempts, due as i64, crate::now(), run.step],
    );
    End::Finished
}
