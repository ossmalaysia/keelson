//! Contract tests: cases kept beside the contract, each run in a scratch
//! database of its own (plan `docs/plans/contract-tests.md`, guide
//! `docs/contract-tests.md`).
//!
//! ```yaml
//! - name: a mail from a known contact is filed to that contact's customer
//!   given:
//!     Customer: [{ id: c1, name: Example Trading, customer_code: EXT }]
//!     Contact:  [{ id: p1, customer: c1, name: Dana, email: dana@example.test }]
//!   when:
//!     create: { entity: Mail, as: connector, data: { sender: Dana@Example.test, subject: Hello } }
//!   expect:
//!     Mail: { customer: c1, contact: p1, filing: FILED }
//! ```
//!
//! - **Isolation.** A case never sees the app's database: the runner opens
//!   its own from the host's scratch factory (`set_scratch`: SQLite in
//!   memory on the native program), checks it is empty, and drops it when the
//!   case ends. It is given no file store, and nothing it queues is delivered
//!   (no push is sent, no connector pulls): notifications are rows in that
//!   scratch database, read by `expect: notified` and then thrown away.
//! - **The real rules.** Each action is a request through `handle`, as the
//!   person, role or connector the case names; then every automation it
//!   fired (and those they fired) runs to the end before `expect` is read.
use crate::auth::{Actor, Scope};
use crate::db::Db;
use crate::{get_one, handle, params, ApiErr, App};
use serde_json::{json, Map, Value};

/// Opens an empty scratch database for one case.
pub type Scratch = fn() -> Result<Db, String>;

static SCRATCH: std::sync::OnceLock<Scratch> = std::sync::OnceLock::new();

/// The host's scratch databases (the native program: SQLite in memory).
pub fn set_scratch(f: Scratch) {
    let _ = SCRATCH.set(f);
}

/// Can contract tests run here (the host gave a scratch database)?
pub fn available() -> bool {
    SCRATCH.get().is_some()
}

fn scratch() -> Result<Db, String> {
    let f = SCRATCH.get().ok_or("contract tests need a scratch database, which this server cannot make (run them with `keelson test`)")?;
    let db = f()?;
    // never a database with anything in it: a case starts from nothing
    if db.query_row("SELECT COUNT(*) FROM _users", params![], |r| r.get::<_, i64>(0)).is_ok() {
        return Err("the scratch database is not empty; a contract test runs only on an empty one".into());
    }
    Ok(db)
}

/// The cases in a YAML text: a list of cases, or one case.
pub fn parse(text: &str) -> Result<Vec<Value>, String> {
    let v: Value = serde_yaml::from_str(text).map_err(|e| format!("not YAML: {}", e))?;
    Ok(match v {
        Value::Null => vec![],
        Value::Array(a) => a,
        o @ Value::Object(_) => vec![o],
        _ => return Err("a case file is a list of cases (each starts with `- name:`)".into()),
    })
}

/// Two cases with one name, as words (empty: none).
pub fn duplicates(cases: &[Value]) -> Vec<String> {
    let mut seen: Vec<&str> = vec![];
    let mut out = vec![];
    for c in cases {
        let n = c.get("name").and_then(|n| n.as_str()).unwrap_or("");
        if seen.contains(&n) && !out.iter().any(|o: &String| o == n) {
            out.push(n.to_string());
        }
        seen.push(n);
    }
    out
}

/// The cases as YAML text (for files and `keelson pull`).
pub fn to_yaml(cases: &[Value]) -> String {
    serde_yaml::to_string(cases).unwrap_or_default()
}

const KINDS: [&str; 7] = ["create", "update", "delete", "move", "run", "view", "merge"];
const KEYWORDS: [&str; 5] = ["count", "refused", "notified", "failed_runs", "view"];

fn entity<'a>(c: &'a Value, name: &str) -> Option<&'a Value> {
    c.get("entities").and_then(|e| e.get(name))
}

/// The actions of a case's `when`: one, or a list.
fn actions(case: &Value) -> Vec<Value> {
    match case.get("when") {
        Some(Value::Array(a)) => a.clone(),
        Some(v @ Value::Object(_)) => vec![v.clone()],
        _ => vec![],
    }
}

fn kind_of(a: &Value) -> Option<(&'static str, &Value)> {
    KINDS.iter().find_map(|k| a.get(*k).map(|v| (*k, v)))
}

/// What is wrong with a case, in words (empty: nothing).
pub fn check(contract: &Value, case: &Value) -> Vec<String> {
    let mut errs = vec![];
    let Some(o) = case.as_object() else { return vec!["a case is a map with name, given, when and expect".into()] };
    if o.get("name").and_then(|n| n.as_str()).map(str::trim).unwrap_or("").is_empty() {
        errs.push("give the case a `name`".into());
    }
    for k in o.keys() {
        if !["name", "notes", "clock", "as", "given", "when", "expect"].contains(&k.as_str()) {
            errs.push(format!("`{}` is not part of a case (use name, notes, clock, as, given, when, expect)", k));
        }
    }
    if let Some(c) = o.get("clock") {
        if c.as_str().and_then(millis).is_none() {
            errs.push("clock: a date and time with a zone, e.g. 2026-12-04T09:00:00+08:00".into());
        }
    }
    let mut ids: Vec<String> = vec![];
    for (ent, rows) in o.get("given").and_then(|g| g.as_object()).into_iter().flatten() {
        let Some(edef) = entity(contract, ent) else {
            errs.push(format!("given: `{}` is not an entity", ent));
            continue;
        };
        let Some(rows) = rows.as_array() else {
            errs.push(format!("given.{}: a list of records, e.g. [{{ id: c1, name: Example }}]", ent));
            continue;
        };
        for r in rows {
            for (f, _) in r.as_object().into_iter().flatten() {
                if f != "id" && edef.pointer(&format!("/fields/{}", f)).is_none() {
                    errs.push(format!("given.{}: `{}` is not a field of {}", ent, f, ent));
                }
            }
            if let Some(id) = r.get("id").map(text) {
                ids.push(id);
            }
        }
    }
    if o.get("given").is_some_and(|g| !g.is_object()) {
        errs.push("given: records by entity, e.g. { Customer: [{ id: c1, name: Example }] }".into());
    }
    let acts = actions(case);
    if acts.is_empty() {
        errs.push("when: an action (create, update, delete, move, run, view or merge), or a list of them".into());
    }
    for (i, a) in acts.iter().enumerate() {
        let at = format!("when[{}]", i);
        let Some((kind, body)) = kind_of(a) else {
            errs.push(format!("{}: one of create, update, delete, move, run, view or merge", at));
            continue;
        };
        if kind == "view" {
            let name = body["name"].as_str().unwrap_or("");
            if contract["views"].get(name).is_none() { errs.push(format!("{at}.view: `{name}` is not a view")); }
            match crate::views::action_args(body) {
                Err(e) => errs.push(format!("{at}.view: {}", e.2)),
                Ok(args) => {
                    let v = &contract["views"][name];
                    let calendar = v["layout"] == "calendar";
                    let args = args.as_object().unwrap();
                    if calendar {
                        if let Err(e) = crate::views::calendar_bounds(args) {
                            errs.push(format!("{at}.view: {}", e.2));
                        }
                    }
                    for (k, value) in args {
                        match k.as_str() {
                            "from" | "to" if calendar => {}
                            "from" | "to" => {
                                if let Some(f) = v["date"].as_str() {
                                    if !value.is_string() || crate::listing::prepare_filter(&contract["entities"][v["on"].as_str().unwrap_or("")], &format!("{f}.{k}"), text(value), crate::timezone_offset(contract).unwrap_or(0)).is_err() {
                                        errs.push(format!("{at}.view: {k} must be a date or datetime"));
                                    }
                                } else { errs.push(format!("{at}.view: this view has no date field")); }
                            }
                            "group" if calendar => errs.push(format!("{at}.view: group is not allowed for a calendar")),
                            "group" => {
                                let groups: Vec<&str> = v["group_by"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                                if value.as_object().is_none_or(|o| o.len() != groups.len() || o.keys().any(|k| !groups.contains(&k.as_str())) || o.values().any(|x| x.is_array() || x.is_object())) { errs.push(format!("{at}.view: group must name exactly the group_by entries with scalar values")); }
                            }
                            _ => {
                                if !v["filters"].as_array().is_some_and(|fs| fs.contains(&json!(k))) || value.is_array() || value.is_object() { errs.push(format!("{at}.view: unknown or invalid filter `{k}`")); }
                            }
                        }
                    }
                }
            }
            if let Some(e) = body.get("as").or(o.get("as")).and_then(|a| actor_error(contract, a)) { errs.push(format!("{at}.as: {e}")); }
            continue;
        }
        if kind == "run" {
            let name = body.get("automation").and_then(|n| n.as_str()).unwrap_or("");
            if crate::automations::get(contract, name).is_none() {
                errs.push(format!("{}.run: `{}` is not an automation", at, name));
            }
            if body.get("id").is_none() {
                errs.push(format!("{}.run: give the record it runs on, `id:`", at));
            }
            continue;
        }
        let ent = body.get("entity").and_then(|e| e.as_str()).unwrap_or("");
        if entity(contract, ent).is_none() {
            errs.push(format!("{}.{}: `{}` is not an entity", at, kind, ent));
        }
        if kind != "create" && body.get("id").is_none() {
            errs.push(format!("{}.{}: give the record, `id:`", at, kind));
        }
        if kind == "move" && body.get("name").and_then(|n| n.as_str()).is_none() {
            errs.push(format!("{}.move: give the move's `name`", at));
        }
        if kind == "merge" && body.get("drop").is_none() {
            errs.push(format!("{}.merge: give the record kept, `id:`, and the one merged into it, `drop:`", at));
        }
        if let Some(n) = body.get("name").and_then(|n| n.as_str()).filter(|_| kind == "create") {
            ids.push(n.to_string());
        }
        if let Some(e) = body.get("as").or(o.get("as")).and_then(|a| actor_error(contract, a)) {
            errs.push(format!("{}.as: {}", at, e));
        }
    }
    let Some(exp) = o.get("expect").and_then(|e| e.as_object()) else {
        errs.push("expect: what must be true afterwards, e.g. { Mail: { filing: FILED } }".into());
        return errs;
    };
    for (k, v) in exp {
        match k.as_str() {
            "refused" if !v.is_string() => errs.push("expect.refused: the code of the refusal, e.g. forbidden".into()),
            "notified" | "failed_runs" if !(v.is_array() || v.is_string()) => errs.push(format!("expect.{}: a list of names", k)),
            "view" => {
                if v.as_object().is_none_or(|o| o.keys().any(|k| !["rows", "records"].contains(&k.as_str())))
                    || v.get("rows").is_some_and(|r| r.as_array().is_none_or(|a| a.iter().any(|x| !x.is_object())))
                    || v.get("records").is_some_and(|r| !r.is_u64()) {
                    errs.push("expect.view: { rows: [field maps], records: number }".into());
                }
            }
            "count" => {
                for (ent, n) in v.as_object().into_iter().flatten() {
                    if entity(contract, ent).is_none() {
                        errs.push(format!("expect.count: `{}` is not an entity", ent));
                    }
                    if !(n.is_u64() || n.get("is").is_some_and(Value::is_u64)) {
                        errs.push(format!("expect.count.{}: a number, or {{ where: {{ field: value }}, is: number }}", ent));
                    }
                }
            }
            k if KEYWORDS.contains(&k) => {}
            k if entity(contract, k).is_some() || ids.iter().any(|i| i == k) => {
                if !v.is_object() {
                    errs.push(format!("expect.{}: field values, e.g. {{ status: Done }}", k));
                }
            }
            k => errs.push(format!("expect: `{}` is neither an entity, a record of the case (an `id` in given, a `name` on a create) nor count, refused, notified or failed_runs", k)),
        }
    }
    errs
}

fn actor_error(contract: &Value, a: &Value) -> Option<String> {
    match a {
        Value::String(r) if contract.pointer(&format!("/roles/{}", r)).is_some() => None,
        Value::String(s) if s == "connector" => None,
        Value::String(r) => Some(format!("`{}` is not a role (use a role of the contract, {{ user, roles }} or connector; leave `as` out for an administrator)", r)),
        Value::Object(o) => {
            let roles: Vec<&str> = o.get("roles").and_then(|r| r.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
            if o.get("user").and_then(|u| u.as_str()).is_none() {
                return Some("give `user` (a made-up name) and `roles`".into());
            }
            roles.iter().find(|r| contract.pointer(&format!("/roles/{}", r)).is_none()).map(|r| format!("`{}` is not a role", r))
        }
        _ => Some("a role, { user, roles } or connector".into()),
    }
}

/// A scalar as text (ids may be written as numbers).
fn text(v: &Value) -> String {
    v.as_str().map(String::from).unwrap_or_else(|| v.to_string())
}

/// Milliseconds of a date and time with a zone.
fn millis(s: &str) -> Option<u64> {
    let utc = keelson_expr::normalize_datetime(s)?; // YYYY-MM-DDTHH:MM:SSZ
    let n = |a: usize, b: usize| utc.get(a..b).and_then(|x| x.parse::<i64>().ok());
    let days = keelson_expr::time::days_from_civil(n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let secs = days * 86_400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    u64::try_from(secs * 1000).ok()
}

/// Puts back what a case changes on this thread: the time, the clock, the audit context, the file store.
struct Restore {
    time: Option<u64>,
    clock: Option<keelson_engine::Clock>,
    ctx: (String, String),
    store: Option<std::rc::Rc<dyn crate::files::FileStore>>,
}

impl Restore {
    fn new() -> Restore {
        Restore { time: crate::fixed_time(), clock: keelson_engine::clock(), ctx: crate::ctx(), store: crate::documents::current_store() }
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        crate::set_time(self.time);
        keelson_engine::set_clock(self.clock);
        crate::set_ctx(&self.ctx.0, &self.ctx.1);
        crate::documents::set_store(self.store.take());
        crate::automations::set_chain(None);
        let _ = crate::automations::take_queued();
    }
}

/// Runs every case; `{passed, failed, results}`.
pub fn run_all(contract: &Value, cases: &[Value]) -> Value {
    results_for(run_for_report(contract, cases), true)
}

pub(crate) fn run_for_report(contract: &Value, cases: &[Value]) -> Value {
    let results: Vec<Value> = cases.iter().map(|c| {
        let (mut result, diagnostic) = crate::documents::case_diagnostics(|| run_case(contract, c));
        if let Some(message) = diagnostic {
            result["_template_diagnostic"] = json!(message);
        }
        result
    }).collect();
    let passed = results.iter().filter(|r| r["passed"] == json!(true)).count();
    json!({"passed": passed, "failed": results.len() - passed, "results": results})
}

pub(crate) fn results_for(mut report: Value, all_data: bool) -> Value {
    for result in report.get_mut("results").and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(result) = result.as_object_mut() else { continue };
        let diagnostic = result.remove("_template_diagnostic");
        if all_data {
            continue;
        }
        let Some(message) = diagnostic else { continue };
        if let Some(refused) = result.get_mut("refused").and_then(Value::as_object_mut) {
            refused.insert("message".into(), message.clone());
            refused.insert("field".into(), Value::Null);
        }
        if result.get("failures").and_then(Value::as_array).is_some_and(|f| !f.is_empty()) {
            result.insert("failures".into(), json!([message]));
        }
        result.insert("runs".into(), json!([]));
    }
    report
}

/// Runs one case in a scratch database of its own: `{name, passed, failures, refused, runs}`.
pub fn run(contract: &Value, case: &Value) -> Value {
    crate::documents::case_diagnostics(|| run_case(contract, case)).0
}

fn run_case(contract: &Value, case: &Value) -> Value {
    let name = case.get("name").and_then(|n| n.as_str()).unwrap_or("(no name)").to_string();
    let invalid = check(contract, case);
    if !invalid.is_empty() {
        return json!({"name": name, "passed": false, "failures": invalid.iter().map(|e| format!("the case is not valid: {}", e)).collect::<Vec<_>>(), "refused": null, "runs": []});
    }
    let _restore = Restore::new();
    let db = match scratch() {
        Ok(d) => d,
        Err(e) => return json!({"name": name, "passed": false, "failures": [e], "refused": null, "runs": []}),
    };
    match Case::new(db, contract, case).and_then(|mut c| c.go()) {
        Ok(v) => {
            let mut v = v;
            v["name"] = json!(name);
            v
        }
        Err(e) => json!({"name": name, "passed": false, "failures": [e], "refused": null, "runs": []}),
    }
}

struct Case<'a> {
    app: App,
    case: &'a Value,
    /// The case's names for records (ids in given, `name:` on a create) and their real ids.
    names: Vec<(String, String)>,
    /// The record the last action on each entity acted on.
    acted: Map<String, Value>,
    last_view: Option<Value>,
}

impl<'a> Case<'a> {
    fn new(db: Db, contract: &Value, case: &'a Value) -> Result<Case<'a>, String> {
        crate::auth::ensure(&db)?;
        crate::users::ensure(&db)?;
        crate::changes::ensure(&db)?;
        crate::ensure_tables(&db, contract)?;
        crate::documents::set_store(None);
        if let Some(t) = case.get("clock").and_then(|c| c.as_str()).and_then(millis) {
            crate::set_time(Some(t));
        }
        crate::set_clock(contract);
        let app = App { db, contract: contract.clone(), contract_path: String::new(), throttle: Default::default(), files: None };
        Ok(Case { app, case, names: vec![], acted: Map::new(), last_view: None })
    }

    fn real(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => self.names.iter().find(|(n, _)| n == s).map(|(_, id)| json!(id)).unwrap_or_else(|| v.clone()),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.real(x)).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), self.real(x))).collect()),
            _ => v.clone(),
        }
    }

    /// An id as the case says it: its local name, or "a record made in the case".
    fn shown(&self, v: &Value) -> String {
        match v {
            Value::String(s) => self.names.iter().find(|(_, id)| id == s).map(|(n, _)| n.clone()).unwrap_or_else(|| s.clone()),
            Value::Null => "empty".into(),
            other => other.to_string(),
        }
    }

    /// The person, role or connector an action is made as; accounts are made for people.
    fn actor(&self, spec: Option<&Value>, ent: &str) -> Result<Actor, String> {
        let person = |name: &str, roles: Vec<String>| -> Result<Actor, String> {
            self.account(name, &roles)?;
            Ok(Actor { via: crate::auth::Via::Screen, client: None, owner: Some(name.into()), name: name.into(), scope: Scope::Use, roles, all_data: false, key: false })
        };
        match spec {
            None => {
                self.account("test-admin", &[])?;
                Ok(Actor { via: crate::auth::Via::Screen, client: None, owner: Some("test-admin".into()), name: "test-admin".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false })
            }
            // a role the contract declares, even one called `connector`
            Some(Value::String(role)) if self.app.contract.pointer(&format!("/roles/{}", role)).is_some() => person(&format!("{}-user", role), vec![role.clone()]),
            Some(Value::String(s)) if s == "connector" => {
                let edef = entity(&self.app.contract, ent).ok_or(format!("`{}` is not an entity", ent))?;
                let c = crate::connectors::source_of(edef).or_else(|| crate::connectors::sending::connector_of(edef)).ok_or(format!("{} is not filled by a connector, so nothing can act as `connector` on it", ent))?;
                Ok(crate::connectors::actor(c))
            }
            Some(Value::String(role)) => person(&format!("{}-user", role), vec![role.clone()]),
            Some(Value::Object(o)) => {
                let roles = o.get("roles").and_then(|r| r.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let mut actor = person(o.get("user").and_then(|u| u.as_str()).unwrap_or("someone"), roles)?;
                // the same person through an AI agent's MCP or API sign-in, for `user.via` rules
                actor.via = match o.get("via").and_then(|v| v.as_str()) {
                    None | Some("screen") => crate::auth::Via::Screen,
                    Some("mcp") => crate::auth::Via::Mcp,
                    Some("api") => crate::auth::Via::Api,
                    Some(other) => return Err(format!("`as.via`: `{}` is not screen, mcp or api", other)),
                };
                if let Some(client) = o.get("client").and_then(|c| c.as_str()) {
                    actor.client = Some(client.into());
                }
                Ok(actor)
            }
            Some(_) => Err("`as`: a role, { user, roles, via, client } or connector".into()),
        }
    }

    /// An account in the scratch database (no password: no one can sign in to it).
    fn account(&self, name: &str, roles: &[String]) -> Result<(), String> {
        let db = &self.app.db;
        let have: i64 = db.query_row("SELECT COUNT(*) FROM _users WHERE name = ?1", params![name], |r| r.get(0)).unwrap_or(0);
        if have == 0 {
            db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, 'use', '', '', 1, ?2)", params![name, crate::now()]).map_err(|e| e.message)?;
        }
        if !roles.is_empty() {
            let mut all: Vec<String> = crate::users::list(db).into_iter().find(|u| u.0 == name).map(|u| u.3).unwrap_or_default();
            for r in roles {
                if !all.contains(r) {
                    all.push(r.clone());
                }
            }
            crate::users::set_roles(db, name, &all)?;
        }
        Ok(())
    }

    fn go(&mut self) -> Result<Value, String> {
        let contract = self.app.contract.clone();
        // the people `expect: notified` asks about, so a notification to a role has someone to reach
        for n in list(self.case.pointer("/expect/notified")) {
            if contract.pointer(&format!("/roles/{}", n)).is_some() {
                self.account(&format!("{}-user", n), std::slice::from_ref(&n))?;
            } else {
                self.account(&n, &[])?;
            }
        }
        self.load_given(&contract)?;
        let mut refused: Option<Value> = None;
        for a in actions(self.case) {
            if let Err(e) = self.act(&contract, &a) {
                refused = Some(json!({"code": e.1, "message": e.2, "field": e.3}));
                break;
            }
            self.drain();
        }
        let runs = self.runs();
        let failures = self.expect(&contract, refused.as_ref(), &runs);
        Ok(json!({"passed": failures.is_empty(), "failures": failures, "refused": refused, "runs": runs}))
    }

    /// `given`, loaded as an import loads records: as written, no rules run; then the kept computed values.
    fn load_given(&mut self, contract: &Value) -> Result<(), String> {
        let t = crate::now();
        for (ent, rows) in self.case.get("given").and_then(|g| g.as_object()).into_iter().flatten() {
            for (i, r) in rows.as_array().into_iter().flatten().enumerate() {
                let mut data = r.as_object().cloned().unwrap_or_default();
                let id = data.remove("id").map(|v| text(&v)).unwrap_or_else(|| format!("{}-{}", ent.to_lowercase(), i + 1));
                self.app
                    .db
                    .execute(&format!("INSERT INTO \"{}\" (id, data, version, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)", ent), params![id, Value::Object(data).to_string(), t])
                    .map_err(|e| format!("given.{}: {} could not be loaded: {}", ent, id, e.message))?;
                self.names.push((id.clone(), id));
            }
        }
        crate::refresh_stored(&self.app.db, contract);
        // kept totals over the records `given` loaded around the rules
        let ents: Vec<&str> = contract.get("entities").and_then(|e| e.as_object()).map(|e| e.keys().map(String::as_str).collect()).unwrap_or_default();
        crate::stored_rollups::rebuild_over(&self.app.db, contract, &ents).map_err(|e| format!("kept totals: {}", e.message))?;
        crate::documents::check_restored_templates(&self.app.db, contract).map_err(|e| format!("given: {}", e.2))?;
        Ok(())
    }

    fn act(&mut self, contract: &Value, a: &Value) -> Result<(), ApiErr> {
        let bad = |m: String| (422, "bad_case", m, None);
        let (kind, body) = kind_of(a).ok_or_else(|| bad("an action is one of create, update, delete, move, run, view or merge".into()))?;
        if kind == "view" {
            self.last_view = None;
            let name = body["name"].as_str().unwrap_or("");
            let ent = contract["views"][name]["on"].as_str().unwrap_or("");
            let who = self.actor(body.get("as").or(self.case.get("as")), ent).map_err(bad)?;
            let args = self.real(&crate::views::action_args(body)?);
            self.last_view = Some(crate::views::run(&self.app.db, contract, &who, name, &args)?);
            return Ok(());
        }
        if kind == "run" {
            let name = body.get("automation").and_then(|n| n.as_str()).unwrap_or("");
            let def = crate::automations::get(contract, name).ok_or_else(|| bad(format!("`{}` is not an automation", name)))?;
            let ent = crate::automations::entity_of(def).to_string();
            let id = text(&self.real(body.get("id").unwrap_or(&Value::Null)));
            get_one(&self.app.db, &ent, &id)?;
            let key = format!("case/{}/{}/{}", name, id, crate::new_id());
            let row = crate::automations::NewRun { name, def, entity: &ent, id: &id, root: key.clone(), key, due_at: crate::unix_millis() as i64, status: "queued", error: None, fired_by: Some("test".into()), depth: 1, trigger: Some("run by the case".into()) };
            crate::automations::insert_run(&self.app.db, &row)?;
            self.acted.insert(ent, json!(id));
            return Ok(());
        }
        let ent = body.get("entity").and_then(|e| e.as_str()).unwrap_or("").to_string();
        let who = self.actor(body.get("as").or(self.case.get("as")), &ent).map_err(bad)?;
        crate::set_ctx(&who.name, "test");
        let data = self.real(body.get("data").unwrap_or(&json!({})));
        let id = body.get("id").map(|i| text(&self.real(i)));
        let db = &self.app.db;
        let path = |id: &str| format!("/api/v1/records/{}/{}", ent, id);
        let made = match kind {
            "create" => handle(db, contract, &who, "POST", &format!("/api/v1/records/{}", ent), &data.to_string())?.1["id"].clone(),
            "update" => {
                let id = id.unwrap_or_default();
                handle(db, contract, &who, "PATCH", &path(&id), &data.to_string())?;
                json!(id)
            }
            "delete" => {
                let id = id.unwrap_or_default();
                handle(db, contract, &who, "DELETE", &path(&id), "")?;
                json!(id)
            }
            "merge" => {
                // the preview, then its confirmation, as the person would
                let id = id.unwrap_or_default();
                let drop = text(&self.real(body.get("drop").unwrap_or(&Value::Null)));
                let p = crate::merge::run(db, contract, &who, &ent, &id, &json!({"drop": drop}).to_string())?.1;
                crate::merge::run(db, contract, &who, &ent, &id, &json!({"drop": drop, "confirm_token": p["confirm_token"]}).to_string())?;
                json!(id)
            }
            _ => {
                // a lifecycle move, by name
                let id = id.unwrap_or_default();
                let edef = entity(contract, &ent).ok_or_else(|| bad(format!("`{}` is not an entity", ent)))?;
                let field = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()).ok_or_else(|| bad(format!("{} has no lifecycle", ent)))?;
                let cur = get_one(db, &ent, &id)?;
                let to = crate::automations::run::named_move(edef, &ent, field, &cur, body.get("name").and_then(|n| n.as_str()).unwrap_or("")).map_err(|m| (422, "transition_not_allowed", m, Some(field.to_string())))?;
                let mut b = data.as_object().cloned().unwrap_or_default();
                b.insert(field.to_string(), to);
                handle(db, contract, &who, "PATCH", &path(&id), &Value::Object(b).to_string())?;
                json!(id)
            }
        };
        if let (Some(n), true) = (body.get("name").and_then(|n| n.as_str()).filter(|_| kind == "create"), made.is_string()) {
            self.names.push((n.to_string(), text(&made)));
        }
        self.acted.insert(ent, made);
        Ok(())
    }

    /// Every automation the case set off, and those they set off, run to the end.
    fn drain(&self) {
        for _ in 0..200 {
            let s = crate::automations::run_due(&self.app, 100, 60_000);
            if s.ran == 0 || !s.more {
                break;
            }
        }
    }

    fn runs(&self) -> Vec<Value> {
        let mut st = match self.app.db.prepare("SELECT automation, entity, record_id, status, error FROM _automation_runs ORDER BY created_at, id") {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map(params![], |r| Ok(json!({"automation": r.get::<_, String>(0)?, "entity": r.get::<_, String>(1)?, "record_id": r.get::<_, String>(2)?, "status": r.get::<_, String>(3)?, "error": r.get::<_, Option<String>>(4)?})))
            .map(|rows| rows.flatten().map(|mut r| { r["record_id"] = json!(self.shown(&r["record_id"])); r }).collect())
            .unwrap_or_default()
    }

    fn expect(&self, contract: &Value, refused: Option<&Value>, runs: &[Value]) -> Vec<String> {
        let mut out = vec![];
        let exp = self.case.get("expect").and_then(|e| e.as_object()).cloned().unwrap_or_default();
        match (exp.get("refused").and_then(|r| r.as_str()), refused) {
            (Some(want), Some(got)) if got["code"] == json!(want) => {}
            (Some(want), Some(got)) => out.push(format!("it should have been refused with `{}`, but was refused with `{}`: {}", want, got["code"].as_str().unwrap_or("?"), got["message"].as_str().unwrap_or(""))),
            (Some(want), None) => out.push(format!("it should have been refused with `{}`, but every action was accepted", want)),
            (None, Some(got)) => out.push(format!("an action was refused with `{}`: {}", got["code"].as_str().unwrap_or("?"), got["message"].as_str().unwrap_or(""))),
            (None, None) => {}
        }
        if let Some(want) = exp.get("view") {
            match &self.last_view {
                None => out.push("expect.view: no successful view action to compare".into()),
                Some(got) => compare_view(got, &self.real(want), "view", &mut out),
            }
        }
        let may_fail = list(exp.get("failed_runs"));
        for r in runs.iter().filter(|r| r["status"] == "failed") {
            let a = r["automation"].as_str().unwrap_or("");
            if !may_fail.iter().any(|m| m == a) {
                out.push(format!("the automation {} failed on {} {}: {}", a, r["entity"].as_str().unwrap_or(""), r["record_id"].as_str().unwrap_or(""), r["error"].as_str().unwrap_or("")));
            }
        }
        for want in may_fail.iter().filter(|m| !runs.iter().any(|r| r["status"] == "failed" && r["automation"] == json!(m))) {
            out.push(format!("the automation {} should have failed, but did not", want));
        }
        for n in list(exp.get("notified")) {
            let people: Vec<String> = if contract.pointer(&format!("/roles/{}", n)).is_some() {
                crate::users::list(&self.app.db).into_iter().filter(|u| crate::access::effective(contract, &u.3).contains(&n)).map(|u| u.0).collect()
            } else {
                vec![n.clone()]
            };
            let told = people.iter().any(|p| self.app.db.query_row("SELECT COUNT(*) FROM _notifications WHERE \"user\" = ?1", params![p], |r| r.get::<_, i64>(0)).unwrap_or(0) > 0);
            if !told {
                out.push(format!("{} should have been notified, but was not", n));
            }
        }
        for (ent, want) in exp.get("count").and_then(|c| c.as_object()).into_iter().flatten() {
            let (filter, n) = match want {
                Value::Object(o) => (o.get("where").cloned().unwrap_or(json!({})), o.get("is").and_then(|x| x.as_u64()).unwrap_or(0)),
                v => (json!({}), v.as_u64().unwrap_or(0)),
            };
            let filter = self.real(&filter);
            let all = self.all(ent);
            let got = all.iter().filter(|r| filter.as_object().into_iter().flatten().all(|(f, v)| same(r.get(f).unwrap_or(&Value::Null), v))).count() as u64;
            if got != n {
                let what = if filter.as_object().is_some_and(|f| !f.is_empty()) { format!("{} records with {}", ent, self.describe(&filter)) } else { format!("{} records", ent) };
                out.push(format!("there should be {} {}, but there are {}", n, what, got));
            }
        }
        for (k, fields) in exp.iter().filter(|(k, _)| !KEYWORDS.contains(&k.as_str())) {
            let (ent, id, label) = if entity(contract, k).is_some() {
                match self.acted.get(k.as_str()) {
                    Some(id) => (k.clone(), text(id), format!("the {} acted on", k)),
                    None => {
                        out.push(format!("no {} was acted on, so `expect.{}` has nothing to look at; name the record instead", k, k));
                        continue;
                    }
                }
            } else {
                let Some((_, id)) = self.names.iter().find(|(n, _)| n == k) else { continue };
                (self.entity_of_id(contract, id).unwrap_or_default(), id.clone(), k.clone())
            };
            self.compare(contract, &ent, &id, &label, fields, &mut out);
        }
        out
    }

    fn describe(&self, filter: &Value) -> String {
        filter.as_object().into_iter().flatten().map(|(f, v)| format!("{} {}", f, self.shown(v))).collect::<Vec<_>>().join(", ")
    }

    fn all(&self, ent: &str) -> Vec<Value> {
        let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{}\"", ent);
        let Ok(mut st) = self.app.db.prepare(&sql) else { return vec![] };
        st.query_map(params![], |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?)))
            .map(|rows| rows.flatten().map(|r| crate::fresh(&self.app.db, &self.app.contract, ent, entity(&self.app.contract, ent).unwrap_or(&Value::Null), r)).collect())
            .unwrap_or_default()
    }

    fn entity_of_id(&self, contract: &Value, id: &str) -> Option<String> {
        contract.get("entities")?.as_object()?.keys().find(|e| get_one(&self.app.db, e, id).is_ok()).cloned()
    }

    /// Field values of one record; a map under a link compares the record it points at.
    fn compare(&self, contract: &Value, ent: &str, id: &str, label: &str, fields: &Value, out: &mut Vec<String>) {
        let Some(edef) = entity(contract, ent) else { return };
        let rec = match get_one(&self.app.db, ent, id) {
            Ok(r) => crate::fresh(&self.app.db, contract, ent, edef, r),
            Err(_) => {
                out.push(format!("{} ({}) no longer exists", label, ent));
                return;
            }
        };
        for (f, want) in fields.as_object().into_iter().flatten() {
            let got = rec.get(f).cloned().unwrap_or(Value::Null);
            if let Value::Object(_) = want {
                match (crate::lookups::ref_target(edef, f), got.as_str()) {
                    (Some(target), Some(to)) => self.compare(contract, target, to, &format!("{}'s {}", label, f), want, out),
                    (Some(_), None) => out.push(format!("{}: `{}` should point at a record, but is empty", label, f)),
                    (None, _) => out.push(format!("{}: `{}` is not a link, so it cannot hold field values", label, f)),
                }
                continue;
            }
            if !same(&got, &self.real(want)) {
                out.push(format!("{}: `{}` should be {}, but is {}", label, f, self.shown(&self.real(want)), self.shown(&got)));
            }
        }
    }
}

/// Compare only written keys, with ordered rows and the usual form equality.
fn compare_view(got: &Value, want: &Value, path: &str, out: &mut Vec<String>) {
    match want {
        Value::Object(o) => for (k, v) in o { compare_view(&got[k], v, &format!("{path}.{k}"), out); },
        Value::Array(a) => {
            if got.as_array().is_none_or(|g| g.len() != a.len()) { out.push(format!("{path}: expected {} rows, got {}", a.len(), got.as_array().map_or(0, Vec::len))); }
            for (i, v) in a.iter().enumerate() { compare_view(&got[i], v, &format!("{path}[{i}]"), out); }
        }
        _ if !same(got, want) => out.push(format!("{path}: should be {want}, but is {got}")),
        _ => {}
    }
}

/// A value read back against one a case expects: as a form would (`100` is
/// `100.0`; no value, null and '' alike), text as text whatever YAML made of it.
fn same(got: &Value, want: &Value) -> bool {
    if crate::same_value(got, want) {
        return true;
    }
    match (got, want) {
        (Value::String(g), w) if !w.is_string() && !w.is_null() => g == &text(w),
        (g, Value::String(w)) if !g.is_string() && !g.is_null() => &text(g) == w,
        _ => false,
    }
}

fn list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().map(text).collect(),
        _ => vec![],
    }
}

/// One case's result in words, for a person reading the command line.
pub fn words(result: &Value) -> String {
    let name = result["name"].as_str().unwrap_or("");
    if result["passed"] == json!(true) {
        return format!("PASS  {}", name);
    }
    let mut s = format!("FAIL  {}", name);
    for f in result["failures"].as_array().into_iter().flatten() {
        s.push_str(&format!("\n      - {}", f.as_str().unwrap_or("")));
    }
    s
}

// ---- a trial saved as a case

/// `POST /api/v1/automations/{name}/try/case` with `{"record": id}`: a draft
/// case from a dry run on a real record, to be shown before anyone keeps it.
/// `given` holds the record and those the run read (what its lookups matched,
/// and the records they link to), with only the fields the case needs; names,
/// mail addresses, domains, phone numbers and ids are replaced by made-up
/// ones, the same real value by the same made-up one everywhere (inside free
/// text too), so lookups still match. `expect` is what the draft itself does
/// in a scratch database; where that differs from the dry run on the real
/// record, `differences` says so. Nothing is saved.
pub fn draft(app: &mut App, name: &str, id: &str) -> Result<Value, ApiErr> {
    let trial = crate::automations::run::try_run(app, name, id, None)?;
    let contract = app.contract.clone();
    let def = crate::automations::get(&contract, name).cloned().unwrap_or(Value::Null);
    let ent = crate::automations::entity_of(&def).to_string();
    // the records: the one it ran on, what its lookups matched, and what those link to
    let mut wanted: Vec<(String, String)> = vec![(ent.clone(), id.to_string())];
    let mut looked: Vec<(String, Vec<String>)> = vec![];
    for s in trial["steps"].as_array().into_iter().flatten().filter(|s| s["kind"] == "lookup") {
        let e = s["entity"].as_str().unwrap_or("").to_string();
        let edef = entity(&contract, &e);
        let mut fields = vec![];
        for field in [s["field"].as_str(), s["pick"].as_str()].into_iter().flatten() {
            fields.push(field.to_string());
            // a computed field needs the stored fields its expression reads
            let Some(src) = edef.and_then(|d| d["computed"][field]["expr"].as_str()) else { continue };
            let Ok(ast) = keelson_expr::parse(src) else { continue };
            fields.extend(keelson_expr::paths(&ast).into_iter().filter_map(|p| p.into_iter().next()));
        }
        looked.push((e.clone(), fields));
        for m in s["matched"].as_array().into_iter().flatten().filter_map(|m| m.as_str()) {
            if !wanted.contains(&(e.clone(), m.to_string())) {
                wanted.push((e.clone(), m.to_string()));
            }
        }
    }
    let read = crate::automations::reads(&def);
    let mut records: Vec<(String, String, Map<String, Value>)> = vec![];
    let mut i = 0;
    while i < wanted.len() && records.len() < 50 {
        let (e, rid) = wanted[i].clone();
        i += 1;
        let (Some(edef), Ok(rec)) = (entity(&contract, &e), get_one(&app.db, &e, &rid)) else { continue };
        let keep = |f: &str, fdef: &Value| -> bool {
            let required = fdef.get("required") == Some(&json!(true));
            let link = fdef.get("type").and_then(|t| t.as_str()) == Some("ref");
            let label = edef.get("label").and_then(|l| l.as_str()) == Some(f);
            let found_by = looked.iter().any(|(le, fs)| *le == e && fs.iter().any(|x| x == f));
            let reads_it = e == ent && read.iter().any(|r| r == f);
            required || link || label || found_by || reads_it
        };
        let mut data = Map::new();
        for (f, fdef) in edef.get("fields").and_then(|x| x.as_object()).into_iter().flatten() {
            let t = fdef.get("type").and_then(|t| t.as_str()).unwrap_or("");
            let v = rec.get(f).cloned().unwrap_or(Value::Null);
            if v.is_null() || matches!(t, "user" | "file") || !keep(f, fdef) {
                continue;
            }
            if t == "ref" {
                if let (Some(target), Some(to)) = (fdef.get("entity").and_then(|x| x.as_str()), v.as_str()) {
                    if !wanted.contains(&(target.to_string(), to.to_string())) && records.len() + wanted.len() < 50 {
                        wanted.push((target.to_string(), to.to_string()));
                    }
                }
            }
            data.insert(f.clone(), v);
        }
        records.push((e, rid, data));
    }
    // made-up ids, then made-up names, addresses and numbers
    let mut fake = Faker::default();
    let mut counts: std::collections::HashMap<String, usize> = Default::default();
    for (e, rid, _) in &records {
        let n = counts.entry(e.clone()).or_insert(0);
        *n += 1;
        fake.ids.push((rid.clone(), format!("{}-{}", e.to_lowercase(), n)));
    }
    // what the automation itself says (labels, states, words it compares with) is kept as written
    let literals = literals(&def);
    let mut given = Map::new();
    for (e, rid, data) in &records {
        let mut row = Map::new();
        row.insert("id".into(), json!(fake.id(rid)));
        for (f, v) in data {
            let t = entity(&contract, e).and_then(|d| d.pointer(&format!("/fields/{}/type", f))).and_then(|t| t.as_str()).unwrap_or("");
            let v = match v.as_str() {
                Some(s) if t == "ref" => json!(fake.id(s)),
                Some(_) if t == "enum" => v.clone(),
                Some(s) => json!(fake.text(s, &literals)),
                None => v.clone(),
            };
            row.insert(f.clone(), v);
        }
        given.entry(e.clone()).or_insert_with(|| json!([])).as_array_mut().unwrap().push(Value::Object(row));
    }
    let local = fake.id(id);
    let mut case = json!({
        "name": format!("{} on {} {} (from a trial)", name, ent, local),
        "notes": "Made from a dry run on a real record; names, addresses, phone numbers and ids were replaced by made-up ones.",
        "given": given,
        "when": {"run": {"automation": name, "id": local}},
        "expect": {},
    });
    // what the draft does, in a scratch database: its expect
    let (expect, outcome) = outcome(&contract, &case, &ent, &local)?;
    case["expect"] = expect;
    let mut differences: Vec<String> = vec![];
    if trial["status"] != outcome["status"] {
        differences.push(format!("on the real record the run ended {}, in the draft {}", trial["status"].as_str().unwrap_or("?"), outcome["status"].as_str().unwrap_or("?")));
    }
    let real_creates = trial["steps"].as_array().into_iter().flatten().filter(|s| s["kind"] == "write" && s["action"] == "create").count();
    if real_creates as u64 != outcome["created"].as_u64().unwrap_or(0) {
        differences.push(format!("on the real record it would create {} records, in the draft {}", real_creates, outcome["created"]));
    }
    Ok(json!({"case": case, "differences": differences, "replaced": {"ids": fake.ids.len(), "words": fake.words.len(), "addresses": fake.emails.len(), "domains": fake.domains.len()}, "saved": false}))
}

/// Runs a draft case with no `expect` and reads what changed: the record it
/// ran on (fields that changed; a link to a record made in the run as that
/// record's values), counts of entities that grew, runs that failed.
fn outcome(contract: &Value, case: &Value, ent: &str, local: &str) -> Result<(Value, Value), ApiErr> {
    let _restore = Restore::new();
    let db = scratch().map_err(|e| (503, "no_scratch", e, None))?;
    let mut c = Case::new(db, contract, case).map_err(|e| (500, "db_error", e, None))?;
    c.load_given(contract).map_err(|e| (422, "bad_case", e, None))?;
    let before: Map<String, Value> = contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten().map(|(e, _)| (e.clone(), json!(c.all(e).len()))).collect();
    let given_rec = get_one(&c.app.db, ent, local).ok();
    for a in actions(case) {
        c.act(contract, &a)?;
        c.drain();
    }
    let runs = c.runs();
    let status = runs.iter().find(|r| r["record_id"] == json!(local)).map(|r| r["status"].clone()).unwrap_or(Value::Null);
    let mut expect = Map::new();
    let edef = entity(contract, ent).cloned().unwrap_or(Value::Null);
    if let (Some(old), Ok(now)) = (given_rec, get_one(&c.app.db, ent, local)) {
        let mut fields = Map::new();
        for (f, fdef) in edef.get("fields").and_then(|x| x.as_object()).into_iter().flatten() {
            let (a, b) = (old.get(f).cloned().unwrap_or(Value::Null), now.get(f).cloned().unwrap_or(Value::Null));
            let empty_list = |v: &Value| v.as_array().is_some_and(|l| l.is_empty());
            if crate::same_value(&a, &b) || fdef.get("type").and_then(|t| t.as_str()) == Some("file") || (a.is_null() && empty_list(&b)) {
                continue;
            }
            let made = |v: &Value| v.as_str().filter(|s| !c.names.iter().any(|(_, id)| id == s)).map(String::from);
            match (fdef.get("type").and_then(|t| t.as_str()), fdef.get("entity").and_then(|t| t.as_str()), made(&b)) {
                (Some("ref"), Some(target), Some(new_id)) => {
                    // a record the run made: its values
                    let tdef = entity(contract, target).cloned().unwrap_or(Value::Null);
                    let r = get_one(&c.app.db, target, &new_id).unwrap_or(Value::Null);
                    let vals: Map<String, Value> = tdef.get("fields").and_then(|x| x.as_object()).into_iter().flatten()
                        .filter(|(k, d)| !matches!(d.get("type").and_then(|t| t.as_str()), Some("user" | "file" | "ref")) && r.get(*k).is_some_and(|v| !v.is_null() && v.as_str() != Some("")) && d.get("numbering").is_none())
                        .map(|(k, _)| (k.clone(), r[k].clone()))
                        .collect();
                    fields.insert(f.clone(), Value::Object(vals));
                }
                _ => {
                    fields.insert(f.clone(), json!(c.shown(&b)));
                }
            }
        }
        if !fields.is_empty() {
            expect.insert(local.to_string(), Value::Object(fields));
        }
    }
    let mut count = Map::new();
    let mut created = 0u64;
    for (e, n) in &before {
        let after = c.all(e).len() as u64;
        if after != n.as_u64().unwrap_or(0) {
            created += after.saturating_sub(n.as_u64().unwrap_or(0));
            count.insert(e.clone(), json!(after));
        }
    }
    if !count.is_empty() {
        expect.insert("count".into(), Value::Object(count));
    }
    let failed: Vec<Value> = runs.iter().filter(|r| r["status"] == "failed").map(|r| r["automation"].clone()).collect();
    if !failed.is_empty() {
        expect.insert("failed_runs".into(), Value::Array(failed));
    }
    Ok((Value::Object(expect), json!({"status": status, "created": created})))
}

/// Every text an automation's expressions hold (labels, states, phrases it compares with).
fn literals(def: &Value) -> Vec<String> {
    fn strings(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(src) => {
                if let Ok(e) = keelson_expr::parse(src) {
                    walk(&e, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
            Value::Object(o) => o.values().for_each(|x| strings(x, out)),
            _ => {}
        }
    }
    fn walk(e: &keelson_expr::Expr, out: &mut Vec<String>) {
        use keelson_expr::Kind;
        match &e.kind {
            Kind::Lit(Value::String(t)) if t.chars().count() >= 2 && !out.contains(t) => out.push(t.clone()),
            Kind::Lit(_) | Kind::Path(_) => {}
            Kind::List(items) | Kind::Call(_, items) => items.iter().for_each(|i| walk(i, out)),
            Kind::Not(x) | Kind::Neg(x) => walk(x, out),
            Kind::Bin(_, l, r) | Kind::In(l, r) => {
                walk(l, out);
                walk(r, out);
            }
        }
    }
    let mut out = vec![];
    for k in ["let", "if", "do"] {
        if let Some(v) = def.get(k) {
            strings(v, &mut out);
        }
    }
    out.sort_by_key(|t| std::cmp::Reverse(t.len()));
    out
}

/// Made-up values for real ones, the same real value always the same made-up one.
#[derive(Default)]
struct Faker {
    ids: Vec<(String, String)>,
    emails: Vec<(String, String)>,
    domains: Vec<(String, String)>,
    /// Words (lower-cased) and their made-up ones.
    words: Vec<(String, String)>,
}

impl Faker {
    fn id(&self, real: &str) -> String {
        self.ids.iter().find(|(r, _)| r == real).map(|(_, f)| f.clone()).unwrap_or_else(|| real.to_string())
    }

    fn domain(&mut self, real: &str) -> String {
        let real = real.to_ascii_lowercase();
        if let Some((_, f)) = self.domains.iter().find(|(r, _)| *r == real) {
            return f.clone();
        }
        let f = format!("example-{}.test", self.domains.len() + 1);
        self.domains.push((real, f.clone()));
        f
    }

    fn email(&mut self, real: &str) -> String {
        if let Some((_, f)) = self.emails.iter().find(|(r, _)| r == real) {
            return f.clone();
        }
        let (_, d) = real.split_once('@').unwrap_or(("", ""));
        let fd = self.domain(d);
        let f = format!("person-{}@{}", self.emails.len() + 1, fd);
        self.emails.push((real.to_string(), f.clone()));
        f
    }

    /// A made-up word for a real one: as long, with capitals where it has them.
    fn word(&mut self, real: &str) -> String {
        let key = real.to_lowercase();
        let base = match self.words.iter().find(|(r, _)| *r == key) {
            Some((_, f)) => f.clone(),
            None => {
                let mut n = self.words.len();
                let mut f = String::new();
                loop {
                    let mut m = n + 1;
                    while m > 0 {
                        f.push((b'q' + ((m - 1) % 10) as u8) as char);
                        m = (m - 1) / 10;
                    }
                    while f.chars().count() < real.chars().count() {
                        f.push('x');
                    }
                    if f != key && !self.words.iter().any(|(_, x)| *x == f) {
                        break;
                    }
                    f.clear();
                    n += 1000;
                }
                self.words.push((key, f.clone()));
                f
            }
        };
        let upper: Vec<bool> = real.chars().map(char::is_uppercase).collect();
        base.chars().enumerate().map(|(i, c)| if upper.get(i).copied().unwrap_or(false) { c.to_ascii_uppercase() } else { c }).collect()
    }

    /// A text with what the automation says kept (`literals`) and everything
    /// else made up: ids, addresses, domains, each word of three or more
    /// characters, and numbers of four or more digits (phone numbers whole).
    fn text(&mut self, s: &str, literals: &[String]) -> String {
        if let Some((_, f)) = self.ids.iter().find(|(r, _)| r == s) {
            return f.clone();
        }
        // the parts that are the automation's own words
        let mut kept: Vec<(usize, usize)> = vec![];
        for l in literals {
            let mut from = 0;
            while let Some(p) = s[from..].find(l.as_str()) {
                let (a, b) = (from + p, from + p + l.len());
                if !kept.iter().any(|(x, y)| a < *y && *x < b) {
                    kept.push((a, b));
                }
                from = b;
            }
        }
        kept.sort();
        let mut out = String::new();
        let mut at = 0;
        for (a, b) in kept.iter().copied().chain([(s.len(), s.len())]) {
            out.push_str(&self.scrub(&s[at..a]));
            out.push_str(&s[a..b]);
            at = b;
        }
        out
    }

    fn scrub(&mut self, s: &str) -> String {
        let s = scrub_numbers(s);
        let mut out = String::new();
        // tokens between spaces and punctuation that separates addresses
        let mut token = String::new();
        let flush = |token: &mut String, out: &mut String, me: &mut Faker| {
            if token.is_empty() {
                return;
            }
            let t = std::mem::take(token);
            let domainish = t.contains('.') && !t.contains('@') && t.split('.').count() >= 2 && t.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) && t.chars().any(|c| c.is_ascii_alphabetic());
            if let Some(a) = keelson_expr::address(&t) {
                out.push_str(&me.email(&a));
            } else if domainish {
                out.push_str(&me.domain(&t));
            } else {
                out.push_str(&me.words_in(&t));
            }
        };
        for c in s.chars() {
            if c.is_whitespace() || ",;<>()\"'|".contains(c) {
                flush(&mut token, &mut out, self);
                out.push(c);
            } else {
                token.push(c);
            }
        }
        flush(&mut token, &mut out, self);
        out
    }

    fn words_in(&mut self, t: &str) -> String {
        let mut out = String::new();
        let mut w = String::new();
        let done = |w: &mut String, out: &mut String, me: &mut Faker| {
            if w.is_empty() {
                return;
            }
            let x = std::mem::take(w);
            if x.chars().all(|c| c.is_ascii_digit()) {
                out.push_str(&if x.len() >= 4 { "0".repeat(x.len()) } else { x });
            } else if x.chars().count() >= 3 || !x.is_ascii() {
                out.push_str(&me.word(&x));
            } else {
                out.push_str(&x);
            }
        };
        for c in t.chars() {
            if c.is_alphanumeric() {
                w.push(c);
            } else {
                done(&mut w, &mut out, self);
                out.push(c);
            }
        }
        done(&mut w, &mut out, self);
        out
    }
}

/// A run of 8 or more digits (spaces, dashes, dots, brackets and a leading + allowed between) is a phone number: zeroed.
fn scrub_numbers(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_ascii_digit() || (c[i] == '+' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let mut j = i;
            let mut digits = 0;
            while j < c.len() && (c[j].is_ascii_digit() || " -.()+".contains(c[j])) {
                if c[j].is_ascii_digit() {
                    digits += 1;
                }
                j += 1;
            }
            // leave a trailing space or dash out of the number
            while j > i && !c[j - 1].is_ascii_digit() {
                j -= 1;
            }
            let run: String = c[i..j].iter().collect();
            if digits >= 8 {
                out.extend(run.chars().map(|ch| if ch.is_ascii_digit() { '0' } else { ch }));
            } else {
                out.push_str(&run);
            }
            i = j.max(i + 1);
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// A dry run's trace in words, for a person reading the command line.
pub fn trace_words(t: &Value) -> String {
    let mut out = vec![format!("Dry run of {} on {} {} (nothing was saved or sent)", t["automation"].as_str().unwrap_or(""), t["entity"].as_str().unwrap_or(""), t["record_id"].as_str().unwrap_or(""))];
    let v = |x: &Value| if x.is_null() { "nothing".to_string() } else { x.to_string() };
    for s in t["steps"].as_array().into_iter().flatten() {
        out.push(match s["kind"].as_str().unwrap_or("") {
            "let" => format!("  let {} = {}", s["name"].as_str().unwrap_or(""), v(&s["value"])),
            "if" => format!("  if {}  ->  {}", s["expression"].as_str().unwrap_or(""), v(&s["value"])),
            "lookup" => format!("  {}({}, {}, {}){}  ->  {}", s["function"].as_str().unwrap_or(""), s["entity"].as_str().unwrap_or(""), s["field"].as_str().unwrap_or(""), v(&s["value"]), s["pick"].as_str().map(|p| format!(".{}", p)).unwrap_or_default(), v(&s["found"])),
            "step" if s["ran"] == json!(true) => format!("  step {} ({}): runs, {}", s["step"], s["action"].as_str().unwrap_or(""), s["why"].as_str().unwrap_or("")),
            "step" => format!("  step {} ({}): skipped, {}", s["step"], s["action"].as_str().unwrap_or(""), s["why"].as_str().unwrap_or("")),
            "write" => format!("    would {} {}{}: {}", s["action"].as_str().unwrap_or(""), s["entity"].as_str().unwrap_or(""), s["id"].as_str().map(|i| format!(" {}", i)).unwrap_or_default(), s["fields"]),
            "notify" => format!("    would notify {}: {}", v(&s["to"]), v(&s["title"])),
            "end" => format!("  ends {}{}", s["status"].as_str().unwrap_or(""), s["note"].as_str().map(|n| format!(": {}", n)).unwrap_or_default()),
            _ => format!("  {}", s),
        });
    }
    for w in t["would_then_run"].as_array().into_iter().flatten() {
        out.push(format!("  would then run {} on {} {}", w["automation"].as_str().unwrap_or(""), w["entity"].as_str().unwrap_or(""), w["record_id"].as_str().unwrap_or("")));
    }
    out.join("\n")
}
