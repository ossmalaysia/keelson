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
    /// The records its `create ... as: <name>` steps made: name → {entity, id}.
    named: Map<String, Value>,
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
    let sql = "SELECT id, automation, entity, record_id, step, attempts, error, error_count, root, depth, fired_by, def_hash, named FROM _automation_runs \
               WHERE status = 'queued' AND due_at <= ?1 AND automation NOT IN (SELECT name FROM _automation_settings WHERE paused = 1) \
               ORDER BY due_at, id LIMIT ?2";
    runs_where(app, sql, params![unix_millis() as i64, limit as i64])
}

/// The queued run with this key, paused or not (a dry run's).
fn run_by_key(app: &App, key: &str) -> Option<Run> {
    let sql = "SELECT id, automation, entity, record_id, step, attempts, error, error_count, root, depth, fired_by, def_hash, named FROM _automation_runs WHERE \"key\" = ?1 AND ?2 = ?2";
    runs_where(app, sql, params![key, 0i64]).into_iter().next()
}

fn runs_where(app: &App, sql: &str, p: Vec<crate::db::Param>) -> Vec<Run> {
    let Ok(mut st) = app.db.prepare(sql) else { return vec![] };
    st.query_map(p, |r| {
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
            named: r.get::<_, Option<String>>(12)?.and_then(|t| serde_json::from_str::<Map<String, Value>>(&t).ok()).unwrap_or_default(),
        })
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

thread_local! {
    /// A dry run's trace (`try_run`): what each step did, collected here while it runs.
    static TRACE: std::cell::RefCell<Option<Vec<Value>>> = const { std::cell::RefCell::new(None) };
    /// The run being made on this thread: the role its `find` and `count` read
    /// as, and how many it has made (`lookups::MAX_FINDS`).
    static FINDING: std::cell::RefCell<Option<(Actor, std::cell::Cell<usize>)>> = const { std::cell::RefCell::new(None) };
}

/// Adds an event to the dry run's trace, when one is being collected.
pub(crate) fn trace(event: Value) {
    TRACE.with(|t| {
        if let Some(v) = t.borrow_mut().as_mut() {
            v.push(event);
        }
    });
}

fn tracing() -> bool {
    TRACE.with(|t| t.borrow().is_some())
}

fn run_one(app: &App, run: Run) -> End {
    let who = get(&app.contract, &run.automation).map(|d| actor(&run.automation, d));
    FINDING.with(|f| *f.borrow_mut() = who.map(|w| (w, std::cell::Cell::new(0))));
    let end = run_steps(app, run);
    FINDING.with(|f| *f.borrow_mut() = None);
    end
}

fn run_steps(app: &App, mut run: Run) -> End {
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
    // `let`: named values, worked out once, on the record as it is when the run starts, and kept
    // with the run, so a run made again after it stopped sees the same values
    let lets = match run.named.get(LETS).and_then(|l| l.as_object()) {
        Some(kept) if begun => kept.clone(),
        _ => match named_values(app, &run.entity, edef, &rec, def) {
            Ok(l) => {
                if !l.is_empty() {
                    run.named.insert(LETS.into(), Value::Object(l.clone()));
                    let _ = app.db.execute("UPDATE _automation_runs SET named = ?2 WHERE id = ?1", params![run.id, Value::Object(run.named.clone()).to_string()]);
                }
                l
            }
            Err(e) => return fail(app, &run, (422, "rule_error", e, None)),
        },
    };
    let rec = with_lets(rec, &lets);
    if !begun {
        // not started: it runs the definition as it is now, and is held to it
        let h = def_hash(def);
        let _ = app.db.execute("UPDATE _automation_runs SET def_hash = ?2 WHERE id = ?1 AND step = 0", params![run.id, h]);
        run.def_hash = Some(h);
        let held = condition(app, &run.entity, edef, &rec, def);
        if let Some(src) = def.get("if").and_then(|i| i.as_str()) {
            trace(json!({"kind": "if", "expression": src, "value": held.as_ref().ok()}));
        }
        match held {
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
        // each action sees the record as the actions before it left it, and the records earlier steps made (`as:`)
        let Some(rec) = load(app, &run.entity, edef, &run.record_id) else { return end(app, &run, "skipped", Some("the record no longer exists".into())) };
        let rec = with_lets(with_named(app, def, &run, &who, rec), &lets);
        // a step's own `if`: not true, the step is passed over (it still counts as made, so it is never weighed again)
        let kind = ["update", "move", "create", "notify", "for_each"].into_iter().find(|k| action.get(*k).is_some()).unwrap_or("?");
        if let Some(src) = action.get("if").and_then(|c| c.as_str()) {
            let held = truth(app, &run.entity, edef, &rec, src, "the step's `if`");
            if tracing() {
                let why = match &held {
                    Ok(true) => "its `if` is true".to_string(),
                    Ok(false) => "its `if` is not true".to_string(),
                    Err(e) => e.clone(),
                };
                trace(json!({"kind": "step", "step": i, "action": kind, "ran": held == Ok(true), "if": src, "value": held.as_ref().ok(), "why": why}));
            }
            match held {
                Ok(true) => {}
                Ok(false) => {
                    let n = app.db.execute(
                        "UPDATE _automation_runs SET step = ?2, updated_at = ?3 WHERE id = ?1 AND step = ?4 AND status = 'queued'",
                        params![run.id, i as i64 + 1, crate::now(), i as i64],
                    );
                    match n {
                        Ok(1) => {}
                        Ok(_) => return End::Finished,
                        Err(e) => return fail(app, &run, crate::dberr(e)),
                    }
                    run.step = i as i64 + 1;
                    continue;
                }
                Err(e) => return fail(app, &run, (422, "rule_error", e, None)),
            }
        }
        if action.get("if").is_none() {
            trace(json!({"kind": "step", "step": i, "action": kind, "ran": true, "why": "it has no `if`"}));
        }
        // the linked records, each on its own
        if action.get("for_each").is_some() {
            match for_each(app, &run, &who, i as i64, def, &rec, action) {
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
        let name = action.pointer("/create/as").and_then(|n| n.as_str());
        trace(json!({"kind": "write", "step": i, "action": match req.method { "POST" => "create", _ => if action.get("move").is_some() { "move" } else { "update" } },
            "entity": req.path.trim_start_matches("/api/v1/records/").split('/').next().unwrap_or(""),
            "id": req.path.trim_start_matches("/api/v1/records/").split('/').nth(1), "fields": req.body, "as": name}));
        match execute(app, &run, &who, i as i64, &req, name) {
            Ok(Some(made)) => {
                run.named.insert(name.unwrap_or_default().to_string(), made);
            }
            Ok(None) => {}
            Err(e) => {
                return match e.1 {
                    // another runner made this step: it carries on with the run
                    "run_moved_on" => End::Finished,
                    "fetch_needed" => End::Fetch,
                    _ => fail(app, &run, e),
                }
            }
        }
        run.step = i as i64 + 1;
    }
    end(app, &run, "done", None)
}

/// Where a run keeps its `let` values, beside the records its steps named.
const LETS: &str = "$let";

/// An automation's `let`: each name's value, in the order written, each
/// seeing the ones before it.
fn named_values(app: &App, ent: &str, edef: &Value, rec: &Value, def: &Value) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for (name, src) in def.get("let").and_then(|l| l.as_object()).into_iter().flatten() {
        let v = eval(app, ent, edef, &with_lets(rec.clone(), &out), src.as_str().unwrap_or("null")).map_err(|e| format!("let {}: {}", name, e))?;
        trace(json!({"kind": "let", "name": name, "expression": src, "value": v}));
        out.insert(name.clone(), v);
    }
    Ok(out)
}

fn with_lets(mut rec: Value, lets: &Map<String, Value>) -> Value {
    if let Some(o) = rec.as_object_mut() {
        for (k, v) in lets {
            o.insert(k.clone(), v.clone());
        }
    }
    rec
}

/// The record that fired with, under each name an earlier `create ... as:`
/// step gives, the record it made, as the run's role may read it; a name
/// whose step was passed over (or is still to come) is a record with no
/// values, so `lead.id` is null.
fn with_named(app: &App, def: &Value, run: &Run, who: &Actor, mut rec: Value) -> Value {
    for a in def.get("do").and_then(|d| d.as_array()).into_iter().flatten() {
        let (Some(name), Some(ent)) = (a.pointer("/create/as").and_then(|n| n.as_str()), a.pointer("/create/entity").and_then(|n| n.as_str())) else { continue };
        let Some(tdef) = app.contract.pointer(&format!("/entities/{}", ent)) else { continue };
        let made = run.named.get(name).and_then(|m| m.get("id")).and_then(|i| i.as_str()).and_then(|id| load(app, ent, tdef, id));
        let mut found = match made {
            Some(r) if crate::access::can(&app.db, &app.contract, tdef, who, "read", &r) => crate::visible(tdef, r),
            _ => serde_json::json!({ "id": null }),
        };
        crate::access::strip(&mut found, &crate::access::hidden(&app.contract, tdef, who));
        if let Some(o) = rec.as_object_mut() {
            o.insert(name.to_string(), crate::lookups::bound(tdef, found));
        }
    }
    rec
}

/// The record as rules see it (totals, computed values, links), or `None` if it is gone.
fn load(app: &App, ent: &str, edef: &Value, id: &str) -> Option<Value> {
    let mut rec = get_one(&app.db, ent, id).ok()?;
    work_out(&Loader::new(&app.db, &app.contract), ent, edef, Some(id), &mut rec);
    Some(rec)
}

/// Works expression `src` out on the record, with the links it reads. During
/// a run, `find` and `count` read records as the run's role.
fn eval(app: &App, ent: &str, edef: &Value, rec: &Value, src: &str) -> Result<Value, String> {
    let mut r = rec.clone();
    Loader::new(&app.db, &app.contract).attach_for(ent, edef, &mut r, 0, Some(src));
    let b = keelson_engine::bindings(edef, &r);
    let out = keelson_expr::parse(src).and_then(|e| {
        FINDING.with(|f| match f.borrow().as_ref() {
            Some((who, used)) => keelson_expr::eval_with(&e, &b, &crate::lookups::Finding { db: &app.db, contract: &app.contract, actor: who, used }),
            None => keelson_expr::eval(&e, &b),
        })
    });
    out.map_err(|e| format!("`{}` could not be worked out: {}", src, e.0))
}

/// Is `src` (a schedule's `where`) true of `rec`, a record as stored?
pub(super) fn matches(app: &App, ent: &str, edef: &Value, mut rec: Value, src: &str) -> bool {
    let id = rec.get("id").and_then(|i| i.as_str()).map(String::from);
    work_out(&Loader::new(&app.db, &app.contract), ent, edef, id.as_deref(), &mut rec);
    eval(app, ent, edef, &rec, src) == Ok(Value::Bool(true))
}

fn condition(app: &App, ent: &str, edef: &Value, rec: &Value, def: &Value) -> Result<bool, String> {
    let Some(src) = def.get("if").and_then(|i| i.as_str()) else { return Ok(true) };
    truth(app, ent, edef, rec, src, "`if`")
}

/// An `if`: true, or not (false, or no value yet).
fn truth(app: &App, ent: &str, edef: &Value, rec: &Value, src: &str, what: &str) -> Result<bool, String> {
    match eval(app, ent, edef, rec, src)? {
        Value::Bool(b) => Ok(b),
        Value::Null => Ok(false),
        other => Err(format!("{} must give true or false, but gave {}", what, keelson_expr::kind_of(&other))),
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
pub(crate) fn named_move(tdef: &Value, tent: &str, field: &str, cur: &Value, name: &str) -> Result<Value, String> {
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
/// A `create ... as: <name>` step (`name`) records the record it made with
/// the step, so a run that stops after it still knows it; the record is
/// returned as {entity, id}.
fn execute(app: &App, run: &Run, who: &Actor, step: i64, req: &Req, name: Option<&str>) -> Result<Option<Value>, ApiErr> {
    let db = &app.db;
    set_chain(Some(Chain { root: run.root.clone(), depth: run.depth, fired_by: run.fired_by.clone() }));
    crate::set_ctx(&who.name, &format!("automation run {}", run.id));
    let done = db.transaction(|| -> Result<Option<Value>, ApiErr> {
        let (_, out) = handle(db, &app.contract, who, req.method, &req.path, &req.body.to_string())?;
        let made = name.map(|_| json!({"entity": req.path.rsplit('/').next().unwrap_or(""), "id": out.get("id").cloned().unwrap_or(Value::Null)}));
        let mut named = run.named.clone();
        if let (Some(n), Some(m)) = (name, &made) {
            named.insert(n.to_string(), m.clone());
        }
        let named_text = if named.is_empty() { None } else { Some(Value::Object(named).to_string()) };
        let n = db
            .execute(
                "UPDATE _automation_runs SET step = ?2, updated_at = ?3, named = ?5 WHERE id = ?1 AND step = ?4 AND status = 'queued'",
                params![run.id, step + 1, crate::now(), step, named_text],
            )
            .map_err(crate::dberr)?;
        if n != 1 {
            return Err((409, "run_moved_on", "another runner already made this step".into(), None));
        }
        Ok(made)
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
        // what decided it is sent: the automation's conditions, and the step's own `if`
        trace(json!({"kind": "notify", "step": step, "to": action.pointer("/notify/to"), "title": action.pointer("/notify/title")}));
        let mut deciding = crate::push::conditions(def);
        deciding.extend(action.get("if").and_then(|c| c.as_str()).map(String::from));
        crate::push::notify_deciding(app, &run.automation, &deciding, &run.entity, edef, rec, action)?;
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
    reached_rows(app, ent, &format!("{} = ?1", app.db.data_field(via)), params![id], "")
}

fn reached_rows(app: &App, ent: &str, filter: &str, args: Vec<crate::db::Param>, lock: &str) -> Result<Vec<Value>, ApiErr> {
    let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE {} ORDER BY created_at, id{}", ent, filter, lock);
    let mut st = app.db.prepare(&sql).map_err(crate::dberr)?;
    let rows = st
        .query_map(args, |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?)))
        .map_err(crate::dberr)?;
    Ok(rows.flatten().collect())
}

/// The records a `for_each` reaches from `rec` (the record that fired), oldest
/// first: those of `ent` whose `via` points at it, or at the record its `from`
/// link points at; a `via` through another record (`bin.zone`) walks that link
/// first. `None` when `from` is empty: nothing to reach.
fn reached(app: &App, ent: &str, edef: &Value, fe: &Value, rec: &Value) -> Result<Vec<Value>, ApiErr> {
    if let Some(same) = fe.get("same").and_then(Value::as_array) {
        let mut args = params![rec["id"].as_str().unwrap_or("")];
        let mut filter = String::from("id <> ?1");
        for field in same.iter().filter_map(Value::as_str) {
            let Some(value) = rec.get(field).filter(|v| !v.is_null()) else { return Ok(vec![]) };
            args.extend(params![app.db.json_key(field), value.to_string()]);
            filter.push_str(" AND ");
            filter.push_str(&app.db.json_equals("data", args.len() - 1, args.len()));
        }
        return reached_rows(app, ent, &filter, args, "");
    }
    let start = match fe.get("from").and_then(Value::as_str) {
        None => rec.get("id").and_then(Value::as_str),
        Some(f) => rec.get(f).and_then(Value::as_str),
    };
    let Some(start) = start.filter(|s| !s.is_empty()) else { return Ok(vec![]) };
    let via = fe.get("via").and_then(Value::as_str).unwrap_or("");
    let Some((first, rest)) = via.split_once('.') else { return linked(app, ent, via, start) };
    // `bin.zone`: the bins in the zone, then the records of each bin
    let Some(mid) = crate::lookups::ref_target(edef, first) else { return Ok(vec![]) };
    let mut out: Vec<Value> = vec![];
    for m in linked(app, mid, rest, start)? {
        if let Some(mid_id) = m.get("id").and_then(Value::as_str) {
            out.extend(linked(app, ent, first, mid_id)?);
        }
    }
    out.sort_by(|a, b| (a["created_at"].as_str(), a["id"].as_str()).cmp(&(b["created_at"].as_str(), b["id"].as_str())));
    Ok(out)
}

fn same_fields(peer: &Value, trigger: &Value, fields: &[Value]) -> bool {
    fields.iter().filter_map(Value::as_str).all(|f| {
        !peer[f].is_null() && !trigger[f].is_null() && crate::same_value(&peer[f], &trigger[f])
    })
}

fn child_matches(app: &App, ent: &str, edef: &Value, mut child: Value, cond: Option<&str>, trigger: Option<&Value>) -> bool {
    let Some(cond) = cond else { return true };
    if let (Some(fields), Some(trigger)) = (edef.get("fields").and_then(Value::as_object), trigger) {
        child["trigger"] = Value::Object(fields.keys().map(|name| (name.clone(), trigger[name].clone())).collect());
    }
    matches(app, ent, edef, child, cond)
}

/// The conditions that decide whether a linked record's notification is
/// sent, as expressions on that record: the `for_each`'s `where`, and the
/// conditions on the firing record read through the link back (`deal.amount`
/// for `amount`).
fn child_conditions(source_conditions: &[String], via: &str, cond: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = cond.map(String::from).into_iter().collect();
    for src in source_conditions {
        let Ok(ast) = keelson_expr::parse(src) else {
            out.push(src.clone());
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
fn for_each(app: &App, run: &Run, who: &Actor, step: i64, def: &Value, rec: &Value, action: &Value) -> Result<(), End> {
    let fe = &action["for_each"];
    let ent = fe.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let via = fe.get("via").and_then(|e| e.as_str()).unwrap_or("");
    let cond = fe.get("where").and_then(|w| w.as_str());
    let same = fe.get("same").and_then(Value::as_array);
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
    let all = match reached(app, ent, cdef, fe, rec) {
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
        if same.is_some_and(|fields| !same_fields(&c, rec, fields))
            || !crate::access::can(&app.db, &app.contract, cdef, who, "read", &c)
        {
            continue;
        }
        if !child_matches(app, ent, cdef, c, cond, same.map(|_| rec)) {
            continue;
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
    let mut source_conditions = crate::push::conditions(def);
    source_conditions.extend(action["if"].as_str().map(String::from));
    let deciding = if same.is_some() { cond.map(String::from).into_iter().collect() } else { child_conditions(&source_conditions, via, cond) };
    let mut refused: Vec<String> = vec![];
    let mut template_error = false;
    let mut hidden_templates = false;
    for (cid, made) in &todo {
        if writes(app, &run.root) + actions.len() as i64 - made > MAX_WRITES {
            let msg = format!("stopped: the automations started by one change may make at most {} writes", MAX_WRITES);
            return Err(fail(app, run, (422, "too_many_writes", msg, None)));
        }
        set_chain(Some(Chain { root: run.root.clone(), depth: run.depth, fired_by: run.fired_by.clone() }));
        crate::set_ctx(&who.name, &format!("automation run {}", run.id));
        let done = app.db.transaction(|| -> Result<(), ApiErr> {
            crate::documents::lock_template_writes(&app.db, &app.contract)?;
            let _access = crate::documents::scope_template_write_access(&crate::lookups::Loader::new(&app.db, &app.contract), who)?;
            if let Some(fields) = same {
                // A peer may have been edited or moved since selection. Keep it
                // stable during the check and write; SQLite serializes writers
                // and the Worker runs this synchronously in its Durable Object.
                let lock = if app.db.is_postgres() { " FOR UPDATE" } else { "" };
                let current = reached_rows(app, ent, "id = ?1", params![cid], lock)?.pop();
                if *made == 0 && !current.is_some_and(|c| {
                    same_fields(&c, rec, fields) && crate::access::can(&app.db, &app.contract, cdef, who, "read", &c)
                        && child_matches(app, ent, cdef, c, cond, Some(rec))
                }) {
                    app.db.execute(
                        "INSERT INTO _automation_children (run_id, step, entity, record_id, root, status, error, writes, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'skipped', ?6, 0, ?7) \
                         ON CONFLICT (run_id, step, entity, record_id) DO UPDATE SET status = 'skipped', error = ?6, updated_at = ?7 \
                         WHERE _automation_children.status <> 'done' AND _automation_children.writes = 0",
                        params![run.id, step, ent, cid, run.root, "no longer reached: deleted, not readable, or no longer matches", crate::now()],
                    ).map_err(crate::dberr)?;
                    return Ok(());
                }
            }
            for (k, a) in actions.iter().enumerate().skip(*made as usize) {
                // each action sees the record as the ones before it left it
                let Some(c) = load(app, ent, cdef, cid) else { return Err((404, "not_found", "the record no longer exists".into(), None)) };
                if a.get("notify").is_some() {
                    crate::push::notify_from(app, &run.automation, &deciding, ent, cdef, &c, a, same.map(|s| (rec, s.as_slice(), source_conditions.as_slice())))?;
                } else {
                    let mut req = request(app, ent, cdef, &c, a).map_err(|m| (422, "rule_error", m, None))?;
                    // a line of the record that fired: `link` points the new record at it
                    if let (Some(link), Value::Object(b)) = (a.pointer("/create/link").and_then(Value::as_str), &mut req.body) {
                        b.insert(link.to_string(), json!(id));
                    }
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
                template_error |= e.1 == crate::documents::TEMPLATE_ERROR_CODE;
                let msg = run_error(&e);
                let n = app.db.execute(
                    "INSERT INTO _automation_children (run_id, step, entity, record_id, root, status, error, writes, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'failed', ?6, 0, ?7) \
                     ON CONFLICT (run_id, step, entity, record_id) DO UPDATE SET status = 'failed', error = ?6, updated_at = ?7 WHERE _automation_children.status <> 'done'",
                    params![run.id, step, ent, cid, run.root, msg, crate::now()],
                );
                match n {
                    // another runner finished this record meanwhile: it carries on with the run
                    Ok(0) => return Err(End::Finished),
                    Ok(_) => {
                        let mut detail = Vec::new();
                        for line in msg.lines() {
                            if line == crate::documents::WRITE_ERROR {
                                hidden_templates = true;
                            } else {
                                detail.push(line);
                            }
                        }
                        if !detail.is_empty() {
                            refused.push(format!("{} `{}`: {}", ent, cid, detail.join("\n")));
                        }
                    }
                    Err(e) => return Err(fail(app, run, crate::dberr(e))),
                }
            }
        }
    }
    if !refused.is_empty() {
        let shown: Vec<&str> = refused.iter().take(5).map(|s| s.as_str()).collect();
        let more = if refused.len() > 5 { format!("; and {} more", refused.len() - 5) } else { String::new() };
        let mut msg = format!("for_each: {} of {} {} records were refused: {}{}", refused.len(), todo.len(), ent, shown.join("; "), more);
        if hidden_templates {
            msg.push('\n');
            msg.push_str(crate::documents::WRITE_ERROR);
        }
        let code = if template_error { crate::documents::TEMPLATE_ERROR_CODE } else { "records_refused" };
        return Err(fail(app, run, (422, code, msg, None)));
    }
    if hidden_templates {
        return Err(fail(app, run, (422, crate::documents::TEMPLATE_ERROR_CODE, crate::documents::WRITE_ERROR.into(), None)));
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
    trace(json!({"kind": "end", "status": status, "note": note}));
    let _ = app.db.execute(
        "UPDATE _automation_runs SET status = ?2, error = ?3, updated_at = ?4 WHERE id = ?1 AND status = 'queued' AND step = ?5",
        params![run.id, status, note.or_else(|| if status == "done" { None } else { run.error.clone() }), crate::now(), run.step],
    );
    End::Finished
}

/// A failed attempt: queued again later for a passing error while retries
/// remain, otherwise `failed`. The same error again adds to the count.
fn fail(app: &App, run: &Run, e: ApiErr) -> End {
    let msg = run_error(&e);
    trace(json!({"kind": "end", "status": "failed", "note": msg}));
    let count = if run.error.as_deref() == Some(msg.as_str()) { run.error_count + 1 } else { 1 };
    let attempts = run.attempts + 1;
    let retry = if transient(&e) { retry_delay(attempts) } else { None };
    let (status, due) = match retry {
        Some(ms) => ("queued", unix_millis() + ms),
        None => ("failed", unix_millis()),
    };
    let ended = app.db.execute(
        "UPDATE _automation_runs SET status = ?2, error = ?3, error_count = ?4, attempts = ?5, due_at = ?6, updated_at = ?7 WHERE id = ?1 AND status = 'queued' AND step = ?8",
        params![run.id, status, msg, count, attempts, due as i64, crate::now(), run.step],
    );
    if status == "failed" && matches!(ended, Ok(1)) {
        alert_owners(app, run, &msg, e.1);
    }
    End::Finished
}

fn run_error(e: &ApiErr) -> String {
    if e.1 == crate::documents::TEMPLATE_ERROR_CODE {
        e.2.clone()
    } else {
        format!("{} ({})", e.2, e.1)
    }
}

/// A run ended as failed: each owner gets one notification, linking to Build >
/// Automations, unless another run of the same automation is already failed
/// (one alert per burst; it comes again once those are retried or settled).
/// Keep template diagnostics in the run, where access is checked at read time.
fn alert_owners(app: &App, run: &Run, msg: &str, code: &str) {
    let others: i64 = app
        .db
        .query_row("SELECT COUNT(*) FROM _automation_runs WHERE automation = ?1 AND status = 'failed' AND id <> ?2", params![run.automation, run.id], |r| r.get(0))
        .unwrap_or(0);
    if others > 0 {
        return;
    }
    let _ = crate::push::ensure(&app.db);
    let rule = get(&app.contract, &run.automation).and_then(|d| d.get("title")).and_then(|t| t.as_str()).filter(|t| !t.is_empty()).unwrap_or(&run.automation).to_string();
    let ent = app.contract.pointer(&format!("/entities/{}/title", run.entity)).and_then(|t| t.as_str()).filter(|t| !t.is_empty()).unwrap_or(&run.entity).to_string();
    let title = format!("{} failed on one {}", rule, ent);
    let short: String = if code == crate::documents::TEMPLATE_ERROR_CODE {
        crate::documents::WRITE_ERROR.into()
    } else if msg.chars().count() > 200 {
        format!("{}...", msg.chars().take(200).collect::<String>())
    } else {
        msg.to_string()
    };
    let body = format!("Ask your AI client to check it, or open Build > Automations to see why. The error: {}", short);
    let owners: Vec<String> = app
        .db
        .prepare("SELECT name FROM _users WHERE role = 'owner'")
        .and_then(|mut q| q.query_map(params![], |r| r.get::<_, String>(0)).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default();
    for name in owners {
        let id = format!("automation-failed-{}-{}-{}", run.id, run.attempts + 1, name);
        let _ = app.db.execute(
            "INSERT INTO _notifications (id, \"user\", title, body, url, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (id) DO NOTHING",
            params![id, name, title, body, "#/Automations", crate::now()],
        );
    }
}

// ---- the dry run

/// `POST /api/v1/automations/{name}/try` (and `keelson automation try`): runs
/// one automation on one existing record and reports everything it would do,
/// step by step, inside a transaction that is always rolled back. Nothing is
/// kept: no record, audit row, run, notification or push; with no file store
/// set, a document it would keep is reported, not made. Automations its writes
/// would fire are listed under `would_then_run`, not run. Under `contract`
/// (a proposed one) the tables it needs are made inside the same transaction.
pub fn try_run(app: &mut App, name: &str, id: &str, contract: Option<Value>) -> Result<Value, ApiErr> {
    if !app.db.transactional() {
        return Err((409, "not_here", "a dry run needs a database that can undo a write; this one cannot (Cloudflare Worker)".into(), None));
    }
    let live = contract.map(|c| std::mem::replace(&mut app.contract, c));
    let out = try_inner(app, name, id, live.is_some());
    if let Some(c) = live {
        app.contract = c;
    }
    out
}

fn try_inner(app: &App, name: &str, id: &str, proposed: bool) -> Result<Value, ApiErr> {
    let def = super::get(&app.contract, name).ok_or((404, "not_found", format!("no automation named `{}`", name), None))?;
    let ent = entity_of(def).to_string();
    let saved_store = crate::documents::current_store();
    let saved_ctx = crate::ctx();
    crate::documents::set_store(None);
    TRACE.with(|t| *t.borrow_mut() = Some(vec![]));
    let mut found: Option<Result<Value, ApiErr>> = None;
    let _ = app.db.transaction(|| -> Result<(), ()> {
        found = Some((|| {
            if proposed {
                crate::ensure_tables(&app.db, &app.contract).map_err(|e| (422, "bad_contract", e, None::<String>))?;
            } else {
                // kept computed values the records lack (loaded by an import since the last start), as a start would fill them; undone too
                crate::refresh_stored(&app.db, &app.contract);
            }
            get_one(&app.db, &ent, id).map_err(|_| (404, "not_found", format!("no {} `{}`", ent, id), None))?;
            let key = format!("try/{}/{}/{}", name, id, crate::new_id());
            let row = super::NewRun { name, def, entity: &ent, id, root: key.clone(), key: key.clone(), due_at: unix_millis() as i64, status: "queued", error: None, fired_by: Some(saved_ctx.0.clone()), depth: 1, trigger: Some("dry run".into()) };
            super::insert_run(&app.db, &row)?;
            let run = run_by_key(app, &key).ok_or((500, "db_error", "the dry run's row was not found".to_string(), None))?;
            let run_id = run.id.clone();
            run_one(app, run);
            let (status, error): (String, Option<String>) = app.db.query_row("SELECT status, error FROM _automation_runs WHERE id = ?1", params![run_id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(crate::dberr)?;
            let mut then: Vec<Value> = vec![];
            if let Ok(mut st) = app.db.prepare("SELECT automation, entity, record_id, \"trigger\" FROM _automation_runs WHERE root = ?1 AND id <> ?2 ORDER BY created_at, id") {
                if let Ok(rows) = st.query_map(params![key, run_id], |r| Ok(json!({"automation": r.get::<_, String>(0)?, "entity": r.get::<_, String>(1)?, "record_id": r.get::<_, String>(2)?, "trigger": r.get::<_, String>(3)?}))) {
                    then = rows.flatten().collect();
                }
            }
            Ok(json!({"automation": name, "entity": ent, "record_id": id, "status": status, "error": error, "would_then_run": then, "linked_records": super::children(&app.db, &run_id, true)}))
        })());
        Err(()) // always undone
    });
    let steps = TRACE.with(|t| t.borrow_mut().take()).unwrap_or_default();
    crate::documents::set_store(saved_store);
    crate::set_ctx(&saved_ctx.0, &saved_ctx.1);
    set_chain(None);
    let _ = super::take_queued(); // what it queued was undone
    let mut out = found.unwrap_or_else(|| Err((500, "db_error", "the dry run could not start a transaction".into(), None)))?;
    out["steps"] = Value::Array(steps);
    out["proposed"] = json!(proposed);
    out["note"] = json!("A dry run: nothing was saved, and nothing was sent.");
    Ok(out)
}
