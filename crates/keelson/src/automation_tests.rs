//! Automations end to end on a real SQLite database: each trigger and action,
//! `if`, who the automation acts as, the queue's keys, steps, retries, loop
//! limits, contract changes, batches and the pause switch; then the contract
//! checks.
use crate::test_support::{open, root, who};
use keelson_core::automations::{self, run_due, Slice};
use keelson_core::{changes, handle, params, route, App};
use serde_json::{json, Value};

const BASE: &str = include_str!("automation_contract.yaml");

/// The test app with these automations (YAML, indented under `automations:`).
fn app(autos: &str) -> App {
    let (db, contract) = open(&contract_with(autos));
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

fn contract_with(autos: &str) -> String {
    format!("{}\nautomations:\n{}", BASE, autos)
}

fn post(app: &App, ent: &str, body: Value) -> Value {
    handle(&app.db, &app.contract, &root(), "POST", &format!("/api/v1/records/{}", ent), &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e)).1
}

fn patch(app: &App, ent: &str, id: &str, body: Value) -> Value {
    handle(&app.db, &app.contract, &root(), "PATCH", &format!("/api/v1/records/{}/{}", ent, id), &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e)).1
}

fn get(app: &App, ent: &str, id: &str) -> Value {
    handle(&app.db, &app.contract, &root(), "GET", &format!("/api/v1/records/{}/{}", ent, id), "").unwrap().1
}

fn all(app: &App, ent: &str) -> Vec<Value> {
    handle(&app.db, &app.contract, &root(), "GET", &format!("/api/v1/records/{}", ent), "").unwrap().1["items"].as_array().unwrap().clone()
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

/// Runs everything that is due until nothing is.
fn run(app: &App) -> usize {
    let mut n = 0;
    loop {
        let s = run_due(app, 100, 60_000);
        n += s.ran;
        if s.ran == 0 || !s.more {
            return n;
        }
    }
}

/// Every run, newest first.
fn runs(app: &App) -> Vec<Value> {
    automations::runs(&app.db, &root(), "").unwrap()["items"].as_array().unwrap().clone()
}

fn statuses(app: &App) -> Vec<String> {
    let mut s: Vec<String> = runs(app).iter().map(|r| format!("{}:{}", r["automation"].as_str().unwrap(), r["status"].as_str().unwrap())).collect();
    s.sort();
    s
}

const KICKOFF: &str = r#"
  kickoff:
    title: Kick off a new deal
    run_as: ops_bot
    when: { entity: Deal, created: true }
    do:
      - create:
          entity: Task
          data: { deal: "id", title: "'Kick-off for ' + name", due: "add_days(today(), 7)" }
"#;

#[test]
fn created_fires_a_run_that_creates_a_record_as_the_automation() {
    let app = app(KICKOFF);
    let deal = post(&app, "Deal", json!({"name": "ERP"}));
    assert!(automations::take_queued(), "the host is told to wake its runner");
    assert_eq!(statuses(&app), ["kickoff:queued"]);
    assert_eq!(all(&app, "Task").len(), 0, "nothing runs inside the request");
    assert_eq!(run(&app), 1);
    let tasks = all(&app, "Task");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["title"], "Kick-off for ERP");
    assert_eq!(tasks[0]["deal"], deal["id"]);
    assert!(tasks[0]["due"].as_str().unwrap().len() == 10);
    let r = &runs(&app)[0];
    assert_eq!((r["status"].as_str(), r["step"].as_i64(), r["fired_by"].as_str(), r["trigger"].as_str()), (Some("done"), Some(1), Some("local"), Some("created")));
    // the audit log names the automation and the run
    let (actor, surface): (String, String) = app.db.query_row("SELECT actor, surface FROM _audit WHERE entity = 'Task'", params![], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(actor, "automation:kickoff");
    assert_eq!(surface, format!("automation run {}", r["id"].as_str().unwrap()));
}

#[test]
fn changed_fires_only_for_the_fields_it_names() {
    let app = app(r#"
  bump:
    run_as: ops_bot
    when: { entity: Deal, changed: [amount] }
    do:
      - update: { set: { touched: "coalesce(touched, 0) + 1" } }
  any:
    run_as: ops_bot
    when: { entity: Counter, changed: true }
    do:
      - create: { entity: Task, data: { title: "'counter changed'" } }
"#);
    let d = id(&post(&app, "Deal", json!({"name": "ERP", "amount": 10})));
    patch(&app, "Deal", &d, json!({"note": "call back"}));
    assert_eq!(runs(&app).len(), 0, "created, or a field it does not watch: nothing");
    patch(&app, "Deal", &d, json!({"amount": 20}));
    run(&app);
    assert_eq!(get(&app, "Deal", &d)["touched"], 1);
    let c = id(&post(&app, "Counter", json!({"n": 1})));
    assert_eq!(runs(&app).len(), 1, "`changed: true` is about updates, not creates");
    patch(&app, "Counter", &c, json!({"n": 1}));
    assert_eq!(runs(&app).len(), 1, "a write that changes nothing fires nothing");
    patch(&app, "Counter", &c, json!({"n": 2}));
    run(&app);
    assert_eq!(all(&app, "Task").len(), 1);
}

const ON_MOVES: &str = r#"
  by_name:
    run_as: ops_bot
    when: { entity: Deal, moves: win }
    do:
      - create: { entity: Task, data: { title: "'won ' + name", deal: "id" } }
  by_state:
    run_as: ops_bot
    when: { entity: Deal, moves: { to: Lost } }
    do:
      - create: { entity: Task, data: { title: "'lost ' + name" } }
"#;

#[test]
fn moves_fire_by_name_or_by_the_state_reached_and_a_deal_won_twice_fires_twice() {
    let app = app(ON_MOVES);
    let d = id(&post(&app, "Deal", json!({"name": "ERP"})));
    patch(&app, "Deal", &d, json!({"stage": "Won"}));
    patch(&app, "Deal", &d, json!({"stage": "Lead"}));
    patch(&app, "Deal", &d, json!({"stage": "Won"}));
    let l = id(&post(&app, "Deal", json!({"name": "CRM"})));
    patch(&app, "Deal", &l, json!({"stage": "Lost"}));
    assert_eq!(run(&app), 3);
    let mut titles: Vec<String> = all(&app, "Task").iter().map(|t| t["title"].as_str().unwrap().to_string()).collect();
    titles.sort();
    assert_eq!(titles, ["lost CRM", "won ERP", "won ERP"]);
}

#[test]
fn if_is_checked_when_the_run_starts() {
    let app = app(r#"
  big_win:
    run_as: ops_bot
    when: { entity: Deal, created: true }
    if: "amount > 50000"
    do:
      - move: win
"#);
    let small = id(&post(&app, "Deal", json!({"name": "small", "amount": 100})));
    let big = id(&post(&app, "Deal", json!({"name": "big", "amount": 60000})));
    let shrunk = id(&post(&app, "Deal", json!({"name": "shrunk", "amount": 60000})));
    patch(&app, "Deal", &shrunk, json!({"amount": 5}));
    run(&app);
    assert_eq!(get(&app, "Deal", &small)["stage"], "Lead");
    assert_eq!(get(&app, "Deal", &big)["stage"], "Won", "a move on the record itself");
    assert_eq!(get(&app, "Deal", &shrunk)["stage"], "Lead", "the record as it is when the run starts");
    assert_eq!(statuses(&app), ["big_win:done", "big_win:skipped", "big_win:skipped"]);
}

#[test]
fn an_action_can_update_and_move_the_record_it_is_part_of() {
    let app = app(r#"
  line_added:
    run_as: ops_bot
    when: { entity: QuotationLine, created: true }
    do:
      - update: { record: quotation, set: { line_changes: "coalesce(quotation.line_changes, 0) + qty" } }
      - move: send
        record: quotation
"#);
    let q = id(&post(&app, "Quotation", json!({"title": "Q1"})));
    post(&app, "QuotationLine", json!({"quotation": q, "qty": 3}));
    run(&app);
    let q = get(&app, "Quotation", &q);
    assert_eq!((q["line_changes"].as_i64(), q["status"].as_str()), (Some(3), Some("Sent")));
}

#[test]
fn the_automation_has_only_its_run_as_role() {
    let app = app(r#"
  no_rights:
    run_as: limited_bot
    when: { entity: Deal, created: true }
    do:
      - create: { entity: Task, data: { title: "name" } }
"#);
    post(&app, "Deal", json!({"name": "ERP"}));
    run(&app);
    assert_eq!(all(&app, "Task").len(), 0);
    let r = &runs(&app)[0];
    assert_eq!((r["status"].as_str(), r["error_count"].as_i64(), r["attempts"].as_i64()), (Some("failed"), Some(1), Some(1)));
    assert!(r["error"].as_str().unwrap().contains("not_allowed"), "{}", r["error"]);
}

#[test]
fn a_refused_step_fails_once_and_run_again_continues_without_repeating_a_create() {
    let app = app(r#"
  close:
    run_as: ops_bot
    when: { entity: Deal, changed: [amount] }
    do:
      - create: { entity: Task, data: { title: "'close ' + name" } }
      - move: win
"#);
    let d = id(&post(&app, "Deal", json!({"name": "ERP", "note": "hold"})));
    patch(&app, "Deal", &d, json!({"amount": 5}));
    run(&app);
    let r = runs(&app)[0].clone();
    assert_eq!((r["status"].as_str(), r["step"].as_i64(), r["error_count"].as_i64()), (Some("failed"), Some(1), Some(1)));
    assert!(r["error"].as_str().unwrap().contains("on hold"));
    let rid = r["id"].as_str().unwrap();
    // run again without a fix: the same error counts up on the same row
    automations::retry(&app.db, &app.contract, &root(), rid).unwrap();
    run(&app);
    let again = runs(&app);
    assert_eq!(again.len(), 1);
    assert_eq!((again[0]["status"].as_str(), again[0]["error_count"].as_i64()), (Some("failed"), Some(2)));
    // fixed (a field it does not watch), run again: it carries on at the move
    patch(&app, "Deal", &d, json!({"note": ""}));
    automations::retry(&app.db, &app.contract, &root(), rid).unwrap();
    run(&app);
    assert_eq!(runs(&app)[0]["status"], "done");
    assert_eq!(get(&app, "Deal", &d)["stage"], "Won");
    assert_eq!(all(&app, "Task").len(), 1, "the create was not made again");
    let e = automations::retry(&app.db, &app.contract, &root(), rid).unwrap_err();
    assert_eq!(e.1, "not_failed");
}

#[test]
fn a_move_action_makes_exactly_the_named_move_or_fails() {
    let moves = BASE.replace(
        "{ name: reopen, from: [Won, Lost], to: Lead }",
        "{ name: reopen, from: [Won, Lost], to: Lead }\n        - { name: force_win, from: [Lost], to: Won }\n        - { name: late_win, from: [Lost], to: Won }",
    );
    let one = |mv: &str| {
        let (db, contract) = open(&format!("{}\nautomations:\n  a:\n    run_as: ops_bot\n    when: {{ entity: Deal, changed: [note] }}\n    do:\n      - move: {}\n", moves, mv));
        App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
    };
    let try_move = |app: &App, stage: &str| -> (Value, Value) {
        let d = id(&post(app, "Deal", json!({"name": "x"})));
        if stage != "Lead" {
            patch(app, "Deal", &d, json!({"stage": stage}));
        }
        patch(app, "Deal", &d, json!({"note": "go"}));
        run(app);
        // this deal's run, not `runs(app)[0]`: two runs made in the same
        // millisecond (created_at and the id's time part) list in random order
        let mine = runs(app).into_iter().find(|r| r["record_id"] == d.as_str()).expect("a run for this deal");
        (get(app, "Deal", &d)["stage"].clone(), mine)
    };
    let app = one("force_win");
    let (stage, r) = try_move(&app, "Lead");
    assert_eq!((stage.as_str(), r["status"].as_str()), (Some("Lead"), Some("failed")), "not `win` from Lead in its place");
    assert!(r["error"].as_str().unwrap().contains("force_win starts from"), "{}", r["error"]);
    let (stage, r) = try_move(&app, "Lost");
    assert_eq!((stage.as_str(), r["status"].as_str()), (Some("Won"), Some("done")));
    let (stage, r) = try_move(&one("late_win"), "Lost");
    assert_eq!((stage.as_str(), r["status"].as_str()), (Some("Lost"), Some("failed")), "a write to Won from Lost would make force_win");
    let (_, r) = try_move(&one("win"), "Won");
    assert_eq!(r["status"], "failed", "already where the move leads: not quietly done");
}

#[test]
fn a_run_part_way_through_continues_only_the_definition_it_started_with() {
    let first = "  a:\n    run_as: ops_bot\n    when: { entity: Deal, created: true }\n    do:\n      - update: { set: { touched: \"1\" } }\n      - move: win\n";
    let mut app = app(first);
    let d = id(&post(&app, "Deal", json!({"name": "x", "note": "hold"})));
    run(&app);
    let r = runs(&app)[0].clone();
    assert_eq!((r["status"].as_str(), r["step"].as_i64()), (Some("failed"), Some(1)));
    let rid = r["id"].as_str().unwrap().to_string();
    // a title is not what it does: run again still allowed
    app.contract = changes::parse_and_check(&contract_with(&first.replace("    run_as", "    title: Win it\n    run_as"))).unwrap();
    automations::retry(&app.db, &app.contract, &root(), &rid).unwrap();
    run(&app);
    assert_eq!(runs(&app)[0]["status"], "failed");
    // the actions change: its step would count the new list, so no
    let second = "  a:\n    run_as: ops_bot\n    when: { entity: Deal, created: true }\n    do:\n      - create: { entity: Task, data: { title: \"'new'\" } }\n      - update: { set: { touched: \"99\" } }\n";
    app.contract = changes::parse_and_check(&contract_with(second)).unwrap();
    assert_eq!(automations::retry(&app.db, &app.contract, &root(), &rid).unwrap_err().1, "automation_changed");
    // nor does the runner continue one that was queued again some other way
    app.db.execute("UPDATE _automation_runs SET status = 'queued' WHERE id = ?1", params![rid]).unwrap();
    run(&app);
    assert_eq!(runs(&app)[0]["status"], "cancelled");
    assert_eq!((get(&app, "Deal", &d)["touched"].as_i64(), all(&app, "Task").len()), (Some(1), 0));
}

#[test]
fn only_server_and_database_errors_are_retried_and_then_later_each_time() {
    use automations::run::{retry_delay, transient};
    assert!(transient(&(503, "db_error", String::new(), None)) && transient(&(400, "db_error", String::new(), None)) && transient(&(500, "x", String::new(), None)));
    assert!(!transient(&(422, "guard_failed", String::new(), None)) && !transient(&(403, "not_allowed", String::new(), None)));
    assert_eq!((retry_delay(1), retry_delay(2), retry_delay(3), retry_delay(4)), (Some(60_000), Some(600_000), Some(3_600_000), None));
}

#[test]
fn a_chain_of_automations_stops_at_depth_five() {
    let app = app(r#"
  next:
    run_as: ops_bot
    when: { entity: Counter, created: true }
    do:
      - create: { entity: Counter, data: { n: "n + 1" } }
"#);
    post(&app, "Counter", json!({"n": 0}));
    run(&app);
    let mut ns: Vec<i64> = all(&app, "Counter").iter().map(|c| c["n"].as_i64().unwrap()).collect();
    ns.sort();
    assert_eq!(ns, [0, 1, 2, 3, 4, 5]);
    let failed: Vec<Value> = runs(&app).into_iter().filter(|r| r["status"] == "failed").collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["depth"], 6);
    assert!(runs(&app).iter().all(|r| r["fired_by"] == "local"), "every run of the chain names the person who started it");
    assert!(failed[0]["error"].as_str().unwrap().contains("at most 5 deep"));
}

#[test]
fn an_automation_never_fires_itself_again_on_the_same_record() {
    let app = app(r#"
  shout:
    run_as: ops_bot
    when: { entity: Deal, changed: [note] }
    do:
      - update: { set: { note: "note + '!'" } }
"#);
    let d = id(&post(&app, "Deal", json!({"name": "ERP"})));
    patch(&app, "Deal", &d, json!({"note": "hi"}));
    assert_eq!(run(&app), 1);
    assert_eq!(get(&app, "Deal", &d)["note"], "hi!");
    assert_eq!(runs(&app).len(), 1);
}

#[test]
fn one_change_may_start_at_most_a_hundred_writes() {
    let steps = "      - update: { set: { touched: \"coalesce(touched, 0) + 1\" } }\n".repeat(101);
    let app = app(&format!("  busy:\n    run_as: ops_bot\n    when: {{ entity: Deal, created: true }}\n    do:\n{}", steps));
    let d = id(&post(&app, "Deal", json!({"name": "ERP"})));
    run(&app);
    let r = &runs(&app)[0];
    assert_eq!((r["status"].as_str(), r["step"].as_i64()), (Some("failed"), Some(100)));
    assert!(r["error"].as_str().unwrap().contains("at most 100 writes"));
    assert_eq!(get(&app, "Deal", &d)["touched"], 100);
}

#[test]
fn a_run_is_cancelled_when_its_automation_leaves_the_contract_and_skipped_when_its_record_is_gone() {
    let mut app = app(KICKOFF);
    post(&app, "Deal", json!({"name": "ERP"}));
    let renamed = KICKOFF.replace("kickoff:", "kickoff_v2:");
    app.contract = changes::parse_and_check(&contract_with(&renamed)).unwrap();
    run(&app);
    assert_eq!(statuses(&app), ["kickoff:cancelled"]);
    let gone = id(&post(&app, "Deal", json!({"name": "gone"})));
    handle(&app.db, &app.contract, &root(), "DELETE", &format!("/api/v1/records/Deal/{}", gone), "").unwrap();
    run(&app);
    assert_eq!(statuses(&app), ["kickoff:cancelled", "kickoff_v2:skipped"]);
    assert_eq!(all(&app, "Task").len(), 0);
}

#[test]
fn a_batch_fires_once_per_automation_and_record_from_its_final_state() {
    let app = app(&format!("{}{}", KICKOFF, ON_MOVES));
    let ops = json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/Deal", "body": {"name": "ERP"}, "ref": "d"},
        {"method": "PATCH", "path": "/api/v1/records/Deal/$d.id", "body": {"note": "x"}},
        {"method": "PATCH", "path": "/api/v1/records/Deal/$d.id", "body": {"stage": "Won"}},
        {"method": "PATCH", "path": "/api/v1/records/Deal/$d.id", "body": {"stage": "Lead"}},
        {"method": "PATCH", "path": "/api/v1/records/Deal/$d.id", "body": {"stage": "Won"}}
    ]});
    let (status, _) = keelson_core::parts::batch(&app.db, &app.contract, &root(), &ops.to_string()).unwrap();
    assert_eq!(status, 200);
    assert_eq!(statuses(&app), ["by_name:queued", "kickoff:queued"]);
    run(&app);
    assert_eq!(all(&app, "Task").len(), 2);
    // a batch that fails queues nothing
    let bad = json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/Deal", "body": {"name": "CRM"}},
        {"method": "POST", "path": "/api/v1/records/Deal", "body": {}}
    ]});
    let (status, _) = keelson_core::parts::batch(&app.db, &app.contract, &root(), &bad.to_string()).unwrap();
    assert_eq!(status, 422);
    assert_eq!(runs(&app).len(), 2);
}

#[test]
fn the_same_write_is_queued_once() {
    let app = app(KICKOFF);
    let data = json!({"name": "ERP"});
    for _ in 0..2 {
        automations::on_write(&app.db, &app.contract, "Deal", "d1", None, data.as_object().unwrap(), None, 1).unwrap();
    }
    assert_eq!(runs(&app).len(), 1, "same automation, record and version: one run");
    automations::on_write(&app.db, &app.contract, "Deal", "d1", None, data.as_object().unwrap(), None, 2).unwrap();
    assert_eq!(runs(&app).len(), 2);
}

#[test]
fn a_paused_automation_queues_nothing_and_its_queued_runs_wait() {
    let mut app = app(KICKOFF);
    post(&app, "Deal", json!({"name": "queued before"}));
    let pause = |app: &mut App, on: bool| route(app, &root(), "PUT", "/api/v1/automations/kickoff/paused", &json!({"paused": on}).to_string()).unwrap();
    pause(&mut app, true);
    post(&app, "Deal", json!({"name": "while paused"}));
    assert_eq!(run_due(&app, 100, 60_000), Slice { ran: 0, more: false, fetch: false });
    assert_eq!(statuses(&app), ["kickoff:queued"]);
    assert_eq!(automations::list(&app.db, &app.contract)["items"][0]["paused"], true);
    pause(&mut app, false);
    run(&app);
    assert_eq!(statuses(&app), ["kickoff:done"]);
    assert_eq!(all(&app, "Task").len(), 1);
    let e = route(&mut app, &root(), "PUT", "/api/v1/automations/nope/paused", r#"{"paused": true}"#).unwrap_err();
    assert_eq!(e.0, 404);
}

#[test]
fn runs_are_read_by_builders_with_errors_for_admins_only_and_run_again_by_admins() {
    let mut app = app(r#"
  no_rights:
    run_as: limited_bot
    when: { entity: Deal, created: true }
    do:
      - create: { entity: Task, data: { title: "name" } }
"#);
    post(&app, "Deal", json!({"name": "ERP"}));
    run(&app);
    let builder = keelson_core::auth::Actor { scope: keelson_core::auth::Scope::Build, ..who("bea", &[]) };
    let (_, out) = route(&mut app, &builder, "GET", "/api/v1/automations/runs?status=failed", "").unwrap();
    assert_eq!(out["total"], 1);
    assert_eq!(out["items"][0]["error"], "(the message is shown to admins only)");
    let (_, out) = route(&mut app, &root(), "GET", "/api/v1/automations/runs?status=failed", "").unwrap();
    assert!(out["items"][0]["error"].as_str().unwrap().contains("not_allowed"));
    let rid = out["items"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(route(&mut app, &builder, "POST", &format!("/api/v1/automations/runs/{}/retry", rid), "").unwrap_err().0, 403);
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "GET", "/api/v1/automations/runs", "").unwrap_err().0, 403);
    assert_eq!(route(&mut app, &root(), "GET", "/api/v1/automations/runs?status=odd", "").unwrap_err().0, 400);
    let (_, r) = route(&mut app, &root(), "POST", &format!("/api/v1/automations/runs/{}/retry", rid), "").unwrap();
    assert_eq!(r["status"], "queued");
    let (_, list) = route(&mut app, &builder, "GET", "/api/v1/automations", "").unwrap();
    assert_eq!(list["items"][0]["runs"], json!({"queued": 1}));
    // the same over MCP
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "list_automation_runs", "arguments": {"status": "queued"}}});
    let resp = keelson_core::mcp::handle(&mut app, &root(), &msg).unwrap();
    assert!(resp["result"]["content"][0]["text"].as_str().unwrap().contains(&rid), "{}", resp);
}

// ---- contract checks

fn errors(autos: &str) -> String {
    changes::parse_and_check(&contract_with(autos)).err().map(|e| e.join("\n")).unwrap_or_default()
}

#[test]
fn the_contract_refuses_automations_that_cannot_run() {
    let one = |when: &str, do_: &str| format!("  a:\n    run_as: ops_bot\n    when: {}\n    do:\n      - {}\n", when, do_);
    let deal = "{ entity: Deal, created: true }";
    let task = "create: { entity: Task, data: { title: \"name\" } }";
    assert_eq!(errors(&one(deal, task)), "");
    let cases = [
        (one("{ entity: Nope, created: true }", task), "`Nope` is not an entity"),
        (one("{ entity: Deal, changed: [nope] }", task), "`nope` is not a field of Deal"),
        (one("{ entity: Deal, moves: fly }", task), "`fly` is not a move of Deal"),
        (one("{ entity: Deal, moves: { to: Gone } }", task), "\"Gone\" is not a state of Deal"),
        (one("{ entity: Deal, created: true, moves: win }", task), "exactly one of created, changed, moves or date"),
        (one("{ entity: Deal, date: amount, after: 1d }", task), "`amount` is a `money` field"),
        (one(deal, "create: { entity: Task, data: { title: \"name +\" } }"), "does not parse"),
        (one(deal, "create: { entity: Task, data: { title: \"nme\" } }"), "`nme` is not a field of Deal"),
        (one(deal, "create: { entity: Task, data: { titel: \"name\" } }"), "`titel` is not a field of Task"),
        (one(deal, "create: { entity: Nope, data: {} }"), "`Nope` is not an entity"),
        (one(deal, "update: { set: { stage: \"'Won'\" } }"), "use a `move:` action"),
        (one(deal, "move: fly"), "`fly` is not a move of Deal"),
        (one(deal, "update: { record: name, set: { note: \"'x'\" } }"), "must be a `part_of` field of Deal"),
        (one(deal, "delete: true"), "exactly one of update, move, create, notify or for_each"),
    ];
    for (yaml, want) in cases {
        let got = errors(&yaml);
        assert!(got.contains(want), "{}\nwanted: {}\ngot: {}", yaml, want, got);
    }
    let no_role = "  a:\n    when: { entity: Deal, created: true }\n    do:\n      - move: win\n";
    assert!(errors(no_role).contains("run_as: name the role"));
    assert!(errors(&one(deal, task).replace("ops_bot", "boss")).contains("`boss` is not a role declared under `roles`"));
    let computed = BASE.replace("      touched: { type: number }\n", "      touched: { type: number }\n    computed:\n      big: { type: bool, expr: \"amount > 10\" }\n");
    let e = changes::parse_and_check(&format!("{}\nautomations:\n{}", computed, one("{ entity: Deal, changed: [big] }", task))).unwrap_err().join("\n");
    assert!(e.contains("`big` is computed and cannot be watched"), "{}", e);
}

#[test]
fn an_automation_is_not_a_person() {
    let with_user = BASE.replace("      due: { type: date }\n", "      due: { type: date }\n      owner: { type: user, default: current_user }\n");
    let yaml = |autos: &str| format!("{}\nautomations:\n{}", with_user, autos);
    let e = changes::parse_and_check(&yaml("  a:\n    run_as: ops_bot\n    when: { entity: Deal, created: true }\n    do:\n      - create: { entity: Task, data: { title: \"name\" } }\n")).unwrap_err().join("\n");
    assert!(e.contains("Task.owner is filled with the person creating the record"), "{}", e);
    let e = changes::parse_and_check(&yaml("  a:\n    run_as: ops_bot\n    when: { entity: Task, created: true }\n    do:\n      - update: { set: { owner: \"'sam'\" } }\n")).unwrap_err().join("\n");
    assert!(e.contains("names a person (a `user` field)"), "{}", e);
    let approving = BASE.replace("{ name: lose, from: [Lead], to: Lost }", "{ name: lose, from: [Lead], to: Lost, set: { owner: current_user } }").replace("      touched: { type: number }\n", "      touched: { type: number }\n      owner: { type: user }\n");
    let e = changes::parse_and_check(&format!("{}\nautomations:\n  a:\n    run_as: ops_bot\n    when: {{ entity: Deal, created: true }}\n    do:\n      - move: lose\n", approving)).unwrap_err().join("\n");
    assert!(e.contains("`lose` fills owner with the person making the move"), "{}", e);
}

#[test]
fn an_automation_cannot_copy_a_value_to_people_who_may_not_read_it() {
    let secret = BASE.replace("      amount: { type: money }\n", "      amount: { type: money, read: [limited_bot] }\n");
    let yaml = |data: &str| format!("{}\nautomations:\n  a:\n    run_as: ops_bot\n    when: {{ entity: Deal, created: true }}\n    do:\n      - create: {{ entity: Task, data: {} }}\n", secret, data);
    let e = changes::parse_and_check(&yaml("{ title: \"'Deal worth ' + amount\" }")).unwrap_err().join("\n");
    assert!(e.contains("`amount` of Deal is not visible to everyone who can read Task.title"), "{}", e);
    assert!(changes::parse_and_check(&yaml("{ title: \"'Follow up ' + name\", deal: \"id\" }")).is_ok());
    // an `if` on the hidden value decides whether readers of Task see a new one
    let gate = format!("{}\nautomations:\n  a:\n    run_as: ops_bot\n    when: {{ entity: Deal, created: true }}\n    if: \"amount > 100000\"\n    do:\n      - create: {{ entity: Task, data: {{ title: \"'Big deal'\" }} }}\n", secret);
    let e = changes::parse_and_check(&gate).unwrap_err().join("\n");
    assert!(e.contains("automations.a.if: the `if` reads `amount` of Deal") && e.contains("a new Task"), "{}", e);
    let on_self = format!("{}\nautomations:\n  a:\n    run_as: ops_bot\n    when: {{ entity: Deal, changed: [note] }}\n    if: \"amount > 100000\"\n    do:\n      - update: {{ set: {{ touched: \"1\" }} }}\n", secret);
    assert!(changes::parse_and_check(&on_self).unwrap_err().join("\n").contains("Deal.touched"));
    // copies to the same record and to the parent are checked too
    let parent = BASE.replace("      qty: { type: number }\n", "      qty: { type: number, read: [limited_bot] }\n");
    let parent = format!("{}\nautomations:\n  a:\n    run_as: ops_bot\n    when: {{ entity: QuotationLine, created: true }}\n    do:\n      - update: {{ record: quotation, set: {{ line_changes: \"qty\" }} }}\n", parent);
    assert!(changes::parse_and_check(&parent).unwrap_err().join("\n").contains("Quotation.line_changes"));
}

#[test]
fn a_change_review_says_who_an_automation_acts_as() {
    let (db, _) = open(BASE);
    let old = changes::parse_and_check(BASE).unwrap();
    let new = changes::parse_and_check(&contract_with(KICKOFF)).unwrap();
    let rep = changes::report(&db, &old, &new);
    let text = rep["changes"].to_string();
    assert!(text.contains("Add automation kickoff (when Deal created)"), "{}", text);
    assert!(text.contains("Automation kickoff acts as role ops_bot"), "{}", text);
    assert!(rep["impact"].to_string().contains("with the rights of role ops_bot"));
    let wider = changes::parse_and_check(&contract_with(&KICKOFF.replace("ops_bot", "sales"))).unwrap();
    let text = changes::report(&db, &new, &wider)["changes"].to_string();
    assert!(text.contains("Change automation kickoff") && text.contains("acts as role sales"), "{}", text);
    let gone = changes::report(&db, &new, &old)["changes"].to_string();
    assert!(gone.contains("Remove automation kickoff"), "{}", gone);
}

// ---- date triggers and schedules

use keelson_core::automations::clock::{self, parse_every, Every};
use keelson_core::set_time;

/// Milliseconds since 1970 for a written time.
fn at(t: &str) -> u64 {
    clock::moment(&json!(t), 0).unwrap() as u64
}

/// The test app at a fixed time, its contract loaded as an approval loads it.
fn app_at(t: &str, autos: &str) -> App {
    set_time(Some(at(t)));
    app(autos)
}

/// Loads a new contract the way approving a change does.
fn approve(app: &mut App, autos: &str) {
    app.contract = changes::parse_and_check(&contract_with(autos)).unwrap();
    keelson_core::ensure_tables(&app.db, &app.contract).unwrap();
}

fn queued(app: &App) -> Vec<Value> {
    runs(app).into_iter().filter(|r| r["status"] == "queued").collect()
}

const ON_DATES: &str = r#"
  expiry:
    run_as: ops_bot
    when: { entity: Quotation, date: valid_until, after: 1d }
    if: "status != 'Expired'"
    do:
      - move: expire
  renewal:
    run_as: ops_bot
    when: { entity: Quotation, date: valid_until, before: 2d }
    do:
      - create: { entity: Task, data: { title: "'Renew ' + title" } }
  sla:
    run_as: ops_bot
    when: { entity: Job, date: opened_at, after: 24h }
    do:
      - update: { set: { escalations: "coalesce(escalations, 0) + 1" } }
"#;

#[test]
fn a_date_trigger_fires_once_at_its_time_in_app_time() {
    let app = app_at("2026-11-20T10:00:00+08:00", ON_DATES);
    let q = id(&post(&app, "Quotation", json!({"title": "Q1", "valid_until": "2026-12-01"})));
    let j = id(&post(&app, "Job", json!({"title": "fix", "opened_at": "2026-11-21T09:30:00+08:00"})));
    let mut due: Vec<(String, String)> = queued(&app).iter().map(|r| (r["automation"].as_str().unwrap().to_string(), r["due_at"].as_str().unwrap().to_string())).collect();
    due.sort();
    // a date is 00:00 in app time (+08:00): 2026-12-01 starts at 2026-11-30T16:00Z
    assert_eq!(due, [("expiry".into(), "2026-12-01T16:00:00.000Z".into()), ("renewal".into(), "2026-11-28T16:00:00.000Z".into()), ("sla".into(), "2026-11-22T01:30:00.000Z".into())]);
    assert_eq!(run(&app), 0, "nothing is due yet");
    assert_eq!(automations::next_due(&app.db, &app.contract), Some(at("2026-11-22T01:30:00Z")), "a host's timer wakes for the earliest date");
    set_time(Some(at("2026-11-22T01:29:00Z")));
    assert_eq!(run(&app), 0);
    set_time(Some(at("2026-11-22T01:30:00Z")));
    assert_eq!(run(&app), 1);
    assert_eq!(get(&app, "Job", &j)["escalations"], 1);
    set_time(Some(at("2026-12-05T00:00:00Z")));
    assert_eq!(run(&app), 2, "renewal and expiry, each once");
    assert_eq!(run(&app), 0);
    assert_eq!(get(&app, "Quotation", &q)["status"], "Expired");
    assert_eq!(all(&app, "Task").len(), 1);
    assert!(runs(&app).iter().all(|r| r["status"] == "done" && r["fired_by"] == "clock"));
    set_time(None);
}

#[test]
fn a_changed_date_rearms_and_a_deleted_record_takes_its_rows_with_it() {
    let app = app_at("2026-11-20T10:00:00+08:00", ON_DATES);
    let q = id(&post(&app, "Quotation", json!({"title": "Q1", "valid_until": "2026-12-01"})));
    patch(&app, "Quotation", &q, json!({"title": "Q1 v2"}));
    assert_eq!(queued(&app).len(), 2, "a write that leaves the date alone changes nothing");
    patch(&app, "Quotation", &q, json!({"valid_until": "2026-12-10"}));
    let rows = queued(&app);
    assert_eq!(rows.len(), 2, "the rows for the old date are replaced");
    assert!(rows.iter().any(|r| r["automation"] == "expiry" && r["due_at"] == "2026-12-10T16:00:00.000Z"));
    patch(&app, "Quotation", &q, json!({"valid_until": null}));
    assert_eq!(queued(&app).len(), 0, "no date, nothing to fire");
    patch(&app, "Quotation", &q, json!({"valid_until": "2026-12-10"}));
    assert_eq!(queued(&app).len(), 2);
    handle(&app.db, &app.contract, &root(), "DELETE", &format!("/api/v1/records/Quotation/{}", q), "").unwrap();
    assert_eq!(runs(&app).len(), 0);
    set_time(None);
}

#[test]
fn adding_a_date_automation_arms_only_what_is_still_to_come() {
    let mut app = app_at("2026-11-20T10:00:00+08:00", "");
    let past = id(&post(&app, "Quotation", json!({"title": "old", "valid_until": "2026-11-01"})));
    let future = id(&post(&app, "Quotation", json!({"title": "new", "valid_until": "2026-12-01"})));
    assert_eq!(runs(&app).len(), 0);
    approve(&mut app, ON_DATES);
    run(&app); // the backfill pass
    let rows = queued(&app);
    assert_eq!(rows.len(), 2, "{:?}", rows);
    assert!(rows.iter().all(|r| r["record_id"] == future.as_str()));
    set_time(Some(at("2026-12-05T00:00:00Z")));
    run(&app);
    assert_eq!(get(&app, "Quotation", &past)["status"], "Draft", "no firing for history");
    assert_eq!(get(&app, "Quotation", &future)["status"], "Expired");
    // approving the same automations again arms nothing new
    approve(&mut app, ON_DATES);
    run(&app);
    assert_eq!(runs(&app).len(), 2);
    set_time(None);
}

#[test]
fn schedule_slots_are_worked_out_in_app_time() {
    assert_eq!(parse_every("hourly"), Some(Every { period: 3_600_000, anchor: 0 }));
    assert!(parse_every("weekly on Mon at 08:30").is_some());
    for bad in ["daily at 9:00", "daily at 24:00", "every day", "weekly on funday at 08:00", "weekly at 08:00"] {
        assert!(parse_every(bad).is_none(), "{bad}");
    }
    let now = at("2026-12-01T00:30:00Z") as i64; // Tuesday 08:30 at +08:00
    let slot = |e: &str| keelson_core::iso(parse_every(e).unwrap().latest(now, 480) as u64);
    assert_eq!(slot("hourly"), "2026-12-01T00:00:00.000Z");
    assert_eq!(slot("daily at 09:00"), "2026-11-30T01:00:00.000Z", "09:00 today has not come yet");
    assert_eq!(slot("daily at 08:00"), "2026-12-01T00:00:00.000Z");
    assert_eq!(slot("weekly on monday at 08:30"), "2026-11-30T00:30:00.000Z");
    assert_eq!(slot("weekly on tuesday at 08:30"), "2026-12-01T00:30:00.000Z");
    assert_eq!(slot("weekly on wednesday at 08:30"), "2026-11-25T00:30:00.000Z");
    assert_eq!(keelson_core::iso(parse_every("daily at 09:00").unwrap().next(now, 480) as u64), "2026-12-01T01:00:00.000Z");
}

const SLA_HOURLY: &str = r#"
  escalate:
    run_as: ops_bot
    every: hourly
    for: { entity: Job, where: "status == 'Open'" }
    do:
      - update: { set: { escalations: "coalesce(escalations, 0) + 1" } }
"#;

#[test]
fn a_schedule_runs_each_slot_once_and_catches_up_once_after_downtime_or_a_pause() {
    let mut app = app_at("2026-12-01T10:10:00+08:00", SLA_HOURLY);
    let open = id(&post(&app, "Job", json!({"title": "a", "status": "Open"})));
    let closed = id(&post(&app, "Job", json!({"title": "b", "status": "Closed"})));
    assert_eq!(run(&app), 0, "a new schedule starts at its next slot");
    assert_eq!(automations::next_due(&app.db, &app.contract), Some(at("2026-12-01T11:00:00+08:00")));
    set_time(Some(at("2026-12-01T11:00:00+08:00")));
    assert_eq!(run(&app), 1);
    assert_eq!(run(&app), 0, "the same slot once");
    // five hours down: one run for the latest slot, not five
    set_time(Some(at("2026-12-01T16:20:00+08:00")));
    assert_eq!(run(&app), 1);
    assert_eq!(get(&app, "Job", &open)["escalations"], 2);
    assert_eq!(get(&app, "Job", &closed)["escalations"], Value::Null);
    let pause = |app: &mut App, on: bool| route(app, &root(), "PUT", "/api/v1/automations/escalate/paused", &json!({"paused": on}).to_string()).unwrap();
    pause(&mut app, true);
    set_time(Some(at("2026-12-01T19:00:00+08:00")));
    assert_eq!(run(&app), 0);
    assert_eq!(automations::next_due(&app.db, &app.contract), None, "a paused schedule wakes no one");
    pause(&mut app, false);
    assert_eq!(run(&app), 1, "resumed: caught up once");
    assert_eq!(get(&app, "Job", &open)["escalations"], 3);
    let keys: Vec<String> = app.db.prepare("SELECT \"key\" FROM _automation_runs").unwrap().query_map(params![], |r| r.get::<_, String>(0)).unwrap().flatten().collect();
    assert!(keys.iter().all(|k| k.starts_with("escalate/slot:")), "{:?}", keys);
    set_time(None);
}

#[test]
fn a_schedule_goes_through_many_records_a_page_at_a_time() {
    let app = app_at("2026-12-01T10:10:00+08:00", SLA_HOURLY);
    for i in 0..1000 {
        post(&app, "Job", json!({"title": format!("job {}", i), "status": "Open"}));
    }
    set_time(Some(at("2026-12-01T11:00:00+08:00")));
    let count = |app: &App| -> i64 { app.db.query_row("SELECT COUNT(*) FROM _automation_runs", params![], |r| r.get(0)).unwrap() };
    let mut seen = vec![];
    for _ in 0..5 {
        run_due(&app, 0, 60_000); // the clock only: one page
        seen.push(count(&app));
    }
    assert_eq!(seen, [300, 600, 900, 1000, 1000], "a page per tick; the same slot never queues a record twice");
    // the pass is over: running the same slot again from the start adds nothing
    app.db.execute("UPDATE _automation_settings SET scan_cursor = '' WHERE name = 'escalate'", params![]).unwrap();
    for _ in 0..4 {
        run_due(&app, 0, 60_000);
    }
    assert_eq!(count(&app), 1000);
    // the runs drain at most 100 a minute for the automation
    run(&app);
    let done = |app: &App| -> i64 { app.db.query_row("SELECT COUNT(*) FROM _automation_runs WHERE status = 'done'", params![], |r| r.get(0)).unwrap() };
    assert_eq!(done(&app), 100, "100 started, the rest put off a minute");
    let mut minute = at("2026-12-01T11:00:00+08:00");
    while done(&app) < 1000 {
        minute += 60_000;
        set_time(Some(minute));
        run(&app);
    }
    assert_eq!(minute, at("2026-12-01T11:09:00+08:00"), "ten minutes for 1000 runs");
    assert!(all(&app, "Job").iter().all(|j| j["escalations"] == 1));
    set_time(None);
}

#[test]
fn the_contract_checks_dates_and_schedules() {
    let ok = "  s:\n    run_as: ops_bot\n    every: daily at 09:00\n    for: { entity: Job, where: \"status == 'Open'\" }\n    do:\n      - update: { set: { escalations: \"1\" } }\n";
    assert_eq!(errors(ok), "");
    assert_eq!(errors(ON_DATES), "");
    let cases = [
        (ok.replace("daily at 09:00", "daily at 9am"), "`daily at 9am` is not a schedule"),
        (ok.replace("status == 'Open'", "status =="), "for.where: expression"),
        (ok.replace("entity: Job", "entity: Nope"), "`Nope` is not an entity"),
        (ok.replace("    every:", "    when: { entity: Job, created: true }\n    every:"), "a schedule (`every`) has no `when`"),
        (ON_DATES.replace("after: 1d", "after: 1w"), "`\"1w\"` is not a time"),
        (ON_DATES.replace("after: 1d", "after: 1d, before: 1d"), "not both"),
        (ON_DATES.replace("date: valid_until, after: 1d", "date: title, after: 1d"), "`title` is a `text` field"),
        (ON_DATES.replace("date: valid_until, after: 1d", "date: valid_until, created: true"), "exactly one of created, changed, moves or date"),
    ];
    for (yaml, want) in cases {
        let got = errors(&yaml);
        assert!(got.contains(want), "wanted: {}\ngot: {}", want, got);
    }
    // a `where` on a value hidden from readers of what it writes
    let secret = BASE.replace("      opened_at: { type: datetime }\n", "      opened_at: { type: datetime }\n      cost: { type: money, read: [limited_bot] }\n");
    let leak = format!("{}\nautomations:\n{}", secret, ok.replace("status == 'Open'", "cost > 100"));
    let e = changes::parse_and_check(&leak).unwrap_err().join("\n");
    assert!(e.contains("automations.s.for.where: the `where` reads `cost` of Job"), "{}", e);
    // the change review lists them
    let (db, _) = open(BASE);
    let rep = changes::report(&db, &changes::parse_and_check(BASE).unwrap(), &changes::parse_and_check(&contract_with(ok)).unwrap());
    assert!(rep["changes"].to_string().contains("Add automation s (every daily at 09:00 for Job)"), "{}", rep["changes"]);
}

const EXPIRY: &str = r#"
  expiry:
    run_as: ops_bot
    when: { entity: Quotation, date: valid_until, after: 1d }
    do:
      - move: expire
"#;

#[test]
fn a_date_automation_removed_and_added_back_is_armed_again() {
    let mut app = app_at("2026-11-20T10:00:00+08:00", EXPIRY);
    let before = id(&post(&app, "Quotation", json!({"title": "made before", "valid_until": "2026-12-08"})));
    run(&app);
    approve(&mut app, ""); // a rollback to a version without it
    run(&app);
    let during = id(&post(&app, "Quotation", json!({"title": "made while removed", "valid_until": "2026-12-10"})));
    approve(&mut app, EXPIRY); // and back, identical
    run(&app);
    assert_eq!(queued(&app).len(), 2, "both armed again: {:?}", runs(&app));
    set_time(Some(at("2026-12-20T00:00:00Z")));
    run(&app);
    assert_eq!(get(&app, "Quotation", &before)["status"], "Expired");
    assert_eq!(get(&app, "Quotation", &during)["status"], "Expired");
    set_time(None);
}

#[test]
fn a_changed_time_zone_moves_the_due_times() {
    let mut app = app_at("2026-11-20T10:00:00+08:00", EXPIRY);
    post(&app, "Quotation", json!({"title": "q", "valid_until": "2026-12-01"}));
    assert_eq!(queued(&app)[0]["due_at"], "2026-12-01T16:00:00.000Z");
    app.contract = changes::parse_and_check(&contract_with(EXPIRY).replace("timezone: \"+08:00\"", "timezone: \"+00:00\"")).unwrap();
    keelson_core::ensure_tables(&app.db, &app.contract).unwrap();
    run(&app);
    assert_eq!(queued(&app)[0]["due_at"], "2026-12-02T00:00:00.000Z");
    set_time(None);
}

#[test]
fn a_resumed_backlog_drains_a_hundred_runs_a_minute() {
    let app = app_at("2026-11-20T10:00:00+08:00", EXPIRY);
    let pause = |on: bool| automations::set_paused(&app.db, &app.contract, &root(), "expiry", json!({"paused": on}).as_object().unwrap()).unwrap();
    pause(true);
    for i in 0..150 {
        post(&app, "Quotation", json!({"title": format!("q{}", i), "valid_until": "2026-11-25"}));
    }
    set_time(Some(at("2026-12-20T00:00:00Z")));
    run(&app);
    assert_eq!(queued(&app).len(), 100, "paused: all wait (the list shows 100)");
    pause(false);
    run(&app);
    let expired = |app: &App| all(app, "Quotation").iter().filter(|q| q["status"] == "Expired").count();
    assert_eq!(expired(&app), 100, "each date row runs once on resume, at most 100 a minute");
    set_time(Some(at("2026-12-20T00:01:00Z")));
    run(&app);
    assert_eq!(expired(&app), 150);
    set_time(None);
}

#[test]
fn a_datetime_with_an_offset_is_read_in_utc() {
    let m = clock::moment(&json!("2026-11-30T07:30+08:00"), 0).unwrap();
    assert_eq!(keelson_core::iso(m as u64), "2026-11-29T23:30:00.000Z");
    assert_eq!(keelson_core::iso(clock::moment(&json!("2026-11-30"), 480).unwrap() as u64), "2026-11-29T16:00:00.000Z");
}

#[test]
fn a_hidden_date_cannot_drive_what_others_see() {
    let c = BASE.replace("      valid_until: { type: date }\n", "      valid_until: { type: date, read: [limited_bot] }\n");
    let y = format!("{}\nautomations:\n  a:\n    run_as: ops_bot\n    when: {{ entity: Quotation, date: valid_until, before: 1d }}\n    do:\n      - create: {{ entity: Task, data: {{ title: \"'Renew'\" }} }}\n", c);
    let e = changes::parse_and_check(&y).unwrap_err().join("\n");
    assert!(e.contains("automations.a.when.date: the `date` reads `valid_until` of Quotation"), "{}", e);
}

#[test]
fn arming_finds_a_record_s_rows_by_index() {
    let app = app_at("2026-11-20T10:00:00+08:00", EXPIRY);
    let plan: Vec<String> = app
        .db
        .prepare("EXPLAIN QUERY PLAN DELETE FROM _automation_runs WHERE automation = ?1 AND entity = ?2 AND record_id = ?3 AND status = 'queued' AND step = 0 AND \"key\" != ?4")
        .unwrap()
        .query_map(params!["a", "b", "c", "d"], |r| r.get::<_, String>(3))
        .unwrap()
        .flatten()
        .collect();
    assert!(plan.iter().any(|p| p.contains("kq_automation_runs_record")), "{:?}", plan);
    set_time(None);
}

#[test]
fn counting_a_minute_s_clock_runs_reads_only_that_minute() {
    let app = app_at("2026-11-20T10:00:00+08:00", EXPIRY);
    let plan: Vec<String> = app
        .db
        .prepare(&format!("EXPLAIN QUERY PLAN {}", automations::run::RECENT_CLOCK_RUNS))
        .unwrap()
        .query_map(params!["a", "2026-11-20T00:00:00.000Z"], |r| r.get::<_, String>(3))
        .unwrap()
        .flatten()
        .collect();
    assert!(plan.iter().any(|p| p.contains("kq_automation_runs_recent") && p.contains("updated_at>?")), "{:?}", plan);
    set_time(None);
}

// ---- the alert to owners when a run fails

const HOLD_CLOSE: &str = r#"
  close:
    title: Close the deal
    run_as: ops_bot
    when: { entity: Deal, changed: [amount] }
    do:
      - move: win
"#;

fn add_user(app: &App, name: &str, role: &str) {
    keelson_core::users::ensure(&app.db).unwrap();
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, ?2, '', '', 1, '')", params![name, role]).unwrap();
}

/// The automation-failure notifications: (user, title, body, url).
fn alerts(app: &App) -> Vec<(String, String, String, String)> {
    let mut st = app.db.prepare("SELECT \"user\", title, body, url FROM _notifications WHERE id LIKE 'automation-failed-%' ORDER BY \"user\", id").unwrap();
    st.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().flatten().collect()
}

#[test]
fn a_failed_run_alerts_each_owner_once_per_burst() {
    let app = app(HOLD_CLOSE);
    add_user(&app, "alice", "owner");
    add_user(&app, "bob", "owner");
    add_user(&app, "carol", "use");
    let d1 = id(&post(&app, "Deal", json!({"name": "ERP", "note": "hold"})));
    patch(&app, "Deal", &d1, json!({"amount": 5}));
    run(&app);
    let a = alerts(&app);
    assert_eq!(a.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["alice", "bob"], "each owner once, not a non-owner");
    assert_eq!(a[0].1, "Close the deal failed on one Deal");
    assert!(a[0].2.starts_with("Ask your AI client to check it, or open Build > Automations to see why."), "{}", a[0].2);
    assert!(a[0].2.contains("on hold"), "{}", a[0].2);
    assert_eq!(a[0].3, "#/Automations");

    // a second failure of the same rule while the first is still failed: no new alert
    let d2 = id(&post(&app, "Deal", json!({"name": "CRM", "note": "hold"})));
    patch(&app, "Deal", &d2, json!({"amount": 7}));
    run(&app);
    assert_eq!(statuses(&app), vec!["close:failed", "close:failed"]);
    assert_eq!(alerts(&app).len(), 2);

    // both fixed and run again: nothing failed; a new failure alerts again
    for d in [&d1, &d2] {
        patch(&app, "Deal", d, json!({"note": ""}));
    }
    for r in runs(&app) {
        automations::retry(&app.db, &app.contract, &root(), r["id"].as_str().unwrap()).unwrap();
    }
    run(&app);
    assert_eq!(statuses(&app), vec!["close:done", "close:done"]);
    let d3 = id(&post(&app, "Deal", json!({"name": "HR", "note": "hold"})));
    patch(&app, "Deal", &d3, json!({"amount": 9}));
    run(&app);
    let a = alerts(&app);
    assert_eq!(a.len(), 4);
    assert!(a.iter().all(|x| x.0 != "carol"), "a non-owner gets nothing");
}
