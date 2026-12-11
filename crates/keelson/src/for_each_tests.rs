//! Automations over the records linked to the one that fired (`for_each`):
//! a lost deal withdraws its draft quotations, each through the rules as the
//! automation's role; refusals recorded per record and retried on "Run
//! again"; limits; what the role may read; notifications; and the contract
//! checks.
use crate::test_support::{open, root};
use keelson_core::automations::{self, run_due};
use keelson_core::auth::Scope;
use keelson_core::{changes, handle, params, users, App};
use serde_json::{json, Value};

const BASE: &str = r#"
app: { title: For each, timezone: "+08:00" }
roles:
  sales: { title: Sales }
  manager: { title: Manager, inherits: [sales] }
  ops_bot: { title: Automations }
entities:
  Deal:
    fields:
      name: { type: text, required: true }
      margin: { type: number, read: [manager] }
      stage: { type: enum, values: [OPEN, WON, LOST], default: OPEN }
    lifecycle:
      field: stage
      initial: OPEN
      states: [OPEN, WON, LOST]
      transitions:
        - { name: win, from: [OPEN], to: WON }
        - { name: lose, from: [OPEN], to: LOST }
    access:
      - { roles: [sales, ops_bot], allow: [all] }
  Quotation:
    fields:
      title: { type: text }
      deal: { type: ref, entity: Deal }
      owner: { type: user }
      note: { type: text }
      secret: { type: text, read: [manager] }
      hidden_from_bot: { type: bool }
      status: { type: enum, values: [DRAFT, ISSUED, WITHDRAWN], default: DRAFT }
    invariants:
      - { id: not_blocked, expr: "note != 'Deal Blocked was lost'", message: "This note is blocked" }
    lifecycle:
      field: status
      initial: DRAFT
      states: [DRAFT, ISSUED, WITHDRAWN]
      transitions:
        - { name: issue, from: [DRAFT], to: ISSUED }
        - { name: withdraw, from: [DRAFT], to: WITHDRAWN, guard: "title != 'locked'", message: "This quotation is locked" }
    access:
      - { roles: [sales], allow: [all] }
      - { roles: [ops_bot], allow: [all], where: "hidden_from_bot != true" }
  Task:
    fields:
      title: { type: text, required: true }
      quotation: { type: ref, entity: Quotation }
    access:
      - { roles: [sales, ops_bot], allow: [all] }
"#;

const LOST: &str = r#"
  lost_deal:
    title: A lost deal withdraws its draft quotations
    run_as: ops_bot
    when: { entity: Deal, moves: { to: LOST } }
    do:
      - for_each:
          entity: Quotation
          via: deal
          where: "status == 'DRAFT'"
          do:
            - move: withdraw
            - update: { set: { note: "'Deal ' + deal.name + ' was lost'" } }
"#;

fn contract_with(autos: &str) -> String {
    format!("{}\nautomations:\n{}", BASE, autos)
}

fn app(autos: &str) -> App {
    let (db, contract) = open(&contract_with(autos));
    users::ensure(&db).unwrap();
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

fn post(app: &App, ent: &str, body: Value) -> String {
    let r = handle(&app.db, &app.contract, &root(), "POST", &format!("/api/v1/records/{}", ent), &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e)).1;
    r["id"].as_str().unwrap().to_string()
}

fn patch(app: &App, ent: &str, id: &str, body: Value) {
    handle(&app.db, &app.contract, &root(), "PATCH", &format!("/api/v1/records/{}/{}", ent, id), &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e));
}

fn get(app: &App, ent: &str, id: &str) -> Value {
    handle(&app.db, &app.contract, &root(), "GET", &format!("/api/v1/records/{}/{}", ent, id), "").unwrap().1
}

fn run(app: &App) {
    loop {
        let s = run_due(app, 100, 60_000);
        if s.ran == 0 || !s.more {
            return;
        }
    }
}

fn runs(app: &App) -> Vec<Value> {
    automations::runs(&app.db, &root(), "").unwrap()["items"].as_array().unwrap().clone()
}

fn run_of(app: &App, name: &str) -> Value {
    runs(app).into_iter().find(|r| r["automation"] == name).unwrap_or_else(|| panic!("no run of {}", name))
}

/// A deal with quotations in these states (titles as given).
fn deal_with(app: &App, name: &str, quotes: &[(&str, &str)]) -> (String, Vec<String>) {
    let d = post(app, "Deal", json!({"name": name}));
    let q = quotes
        .iter()
        .map(|(t, s)| {
            let id = post(app, "Quotation", json!({"title": t, "deal": d}));
            if *s != "DRAFT" {
                patch(app, "Quotation", &id, json!({"status": s}));
            }
            id
        })
        .collect();
    (d, q)
}

fn audits(app: &App, id: &str) -> i64 {
    app.db.query_row("SELECT COUNT(*) FROM _audit WHERE record_id = ?1", params![id], |r| r.get(0)).unwrap()
}

#[test]
fn losing_a_deal_withdraws_its_draft_quotations() {
    let app = app(LOST);
    let (d, q) = deal_with(&app, "ERP", &[("A", "DRAFT"), ("B", "ISSUED"), ("C", "DRAFT")]);
    let (_, other) = deal_with(&app, "CRM", &[("D", "DRAFT")]);
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    let st = |id: &str| get(&app, "Quotation", id)["status"].as_str().unwrap().to_string();
    assert_eq!([st(&q[0]), st(&q[1]), st(&q[2]), st(&other[0])], ["WITHDRAWN", "ISSUED", "WITHDRAWN", "DRAFT"]);
    assert_eq!(get(&app, "Quotation", &q[0])["note"], "Deal ERP was lost", "values are worked out on the linked record, through its link back");
    assert!(get(&app, "Quotation", &q[1])["note"].is_null());
    let r = run_of(&app, "lost_deal");
    assert_eq!((r["status"].as_str(), r["step"].as_i64()), (Some("done"), Some(1)));
    assert_eq!((r["children"]["done"].as_u64(), r["children"]["failed"].as_u64()), (Some(2), Some(0)), "{}", r);
    // every change is audited as the automation
    let actor: String = app.db.query_row("SELECT actor FROM _audit WHERE record_id = ?1 ORDER BY rowid DESC LIMIT 1", params![q[0]], |r| r.get(0)).unwrap();
    assert_eq!(actor, "automation:lost_deal");
}

#[test]
fn a_refused_record_is_reported_the_others_go_on_and_run_again_retries_only_it() {
    let mut app = app(LOST);
    let (d, q) = deal_with(&app, "ERP", &[("A", "DRAFT"), ("locked", "DRAFT"), ("C", "DRAFT")]);
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    let st = |app: &App, id: &str| get(app, "Quotation", id)["status"].as_str().unwrap().to_string();
    assert_eq!([st(&app, &q[0]), st(&app, &q[1]), st(&app, &q[2])], ["WITHDRAWN", "DRAFT", "WITHDRAWN"], "a refusal is never forced, and does not stop the others");
    assert!(get(&app, "Quotation", &q[1])["note"].is_null(), "the refused record's actions are undone together");
    let r = run_of(&app, "lost_deal");
    assert_eq!((r["status"].as_str(), r["step"].as_i64()), (Some("failed"), Some(0)));
    let err = r["error"].as_str().unwrap();
    assert!(err.contains("for_each: 1 of 3 Quotation records were refused") && err.contains("This quotation is locked") && err.contains(&q[1]), "{}", err);
    assert_eq!((r["children"]["done"].as_u64(), r["children"]["failed"].as_u64()), (Some(2), Some(1)));
    let failed = r["children"]["items"].as_array().unwrap().iter().find(|c| c["status"] == "failed").unwrap().clone();
    assert_eq!(failed["record_id"], json!(q[1]));
    // someone who is not an admin sees which records, not the message
    let sales = crate::test_support::who("sam", &["sales"]);
    let mine = automations::runs(&app.db, &sales, "").unwrap();
    let theirs = mine["items"].as_array().unwrap().iter().flat_map(|r| r["children"]["items"].as_array().cloned().unwrap_or_default()).find(|c| c["status"] == "failed").unwrap();
    assert_eq!(theirs["error"], "(the message is shown to admins only)");

    // the lock is lifted; "Run again" retries only the refused record
    let done_before = (audits(&app, &q[0]), audits(&app, &q[2]));
    patch(&app, "Quotation", &q[1], json!({"title": "B"}));
    let id = r["id"].as_str().unwrap();
    automations::retry(&app.db, &app.contract, &root(), id).unwrap();
    run(&app);
    assert_eq!(st(&app, &q[1]), "WITHDRAWN");
    assert_eq!((audits(&app, &q[0]), audits(&app, &q[2])), done_before, "a record done is never done again");
    let r = run_of(&app, "lost_deal");
    assert_eq!((r["status"].as_str(), r["step"].as_i64(), r["children"]["done"].as_u64(), r["children"]["failed"].as_u64()), (Some("done"), Some(1), Some(3), Some(0)));

    // a run that has begun on its records continues only the definition it started with
    let (d2, q2) = deal_with(&app, "HR", &[("locked", "DRAFT"), ("E", "DRAFT")]);
    patch(&app, "Deal", &d2, json!({"stage": "LOST"}));
    run(&app);
    assert_eq!(st(&app, &q2[1]), "WITHDRAWN");
    let failed = runs(&app).into_iter().find(|r| r["record_id"] == json!(d2)).unwrap();
    assert_eq!((failed["status"].as_str(), failed["step"].as_i64()), (Some("failed"), Some(0)));
    app.contract = changes::parse_and_check(&contract_with(&LOST.replace("was lost", "is lost"))).unwrap();
    let e = automations::retry(&app.db, &app.contract, &root(), failed["id"].as_str().unwrap()).unwrap_err();
    assert_eq!(e.1, "automation_changed", "{:?}", e);
    let _ = q2;
}

#[test]
fn records_the_role_may_not_read_are_left_alone_and_too_many_change_nothing() {
    let app = app(LOST);
    let d = post(&app, "Deal", json!({"name": "ERP"}));
    let seen = post(&app, "Quotation", json!({"title": "A", "deal": d}));
    let unseen = post(&app, "Quotation", json!({"title": "B", "deal": d, "hidden_from_bot": true}));
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    assert_eq!(get(&app, "Quotation", &seen)["status"], "WITHDRAWN");
    assert_eq!(get(&app, "Quotation", &unseen)["status"], "DRAFT", "a record the automation's role cannot read is not reached");
    assert_eq!(run_of(&app, "lost_deal")["status"], "done");

    // more linked records than one for_each may go through: refused before any changes
    let d = post(&app, "Deal", json!({"name": "Big"}));
    let qs: Vec<String> = (0..automations::MAX_CHILDREN + 1).map(|i| post(&app, "Quotation", json!({"title": format!("Q{}", i), "deal": d}))).collect();
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    let r = runs(&app).into_iter().find(|r| r["record_id"] == json!(d)).unwrap();
    assert_eq!(r["status"], "failed");
    assert!(r["error"].as_str().unwrap().contains(&format!("51 Quotation records match, and one for_each goes through at most {}; nothing was changed", automations::MAX_CHILDREN)), "{}", r);
    assert!(qs.iter().all(|q| get(&app, "Quotation", q)["status"] == "DRAFT"));
}

#[test]
fn writes_on_linked_records_fire_their_own_automations_and_count_toward_the_limits() {
    let autos = format!(
        "{}{}",
        LOST,
        r#"
  withdrawn_task:
    run_as: ops_bot
    when: { entity: Quotation, moves: withdraw }
    do:
      - create: { entity: Task, data: { title: "'Follow up'", quotation: "id" } }
"#
    );
    let app = app(&autos);
    let (d, q) = deal_with(&app, "ERP", &[("A", "DRAFT"), ("B", "DRAFT")]);
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    let tasks = handle(&app.db, &app.contract, &root(), "GET", "/api/v1/records/Task", "").unwrap().1;
    let mut linked: Vec<String> = tasks["items"].as_array().unwrap().iter().map(|t| t["quotation"].as_str().unwrap().to_string()).collect();
    linked.sort();
    let mut want = q.clone();
    want.sort();
    assert_eq!(linked, want);
    let chained: Vec<Value> = runs(&app).into_iter().filter(|r| r["automation"] == "withdrawn_task").collect();
    assert_eq!(chained.len(), 2);
    assert!(chained.iter().all(|r| r["depth"] == 2 && r["root"] == run_of(&app, "lost_deal")["root"]), "the chain is shared: {:?}", chained);
    // each linked record's actions count as writes of the chain
    let writes: i64 = app.db.query_row("SELECT SUM(writes) FROM _automation_children", params![], |r| r.get(0)).unwrap();
    assert_eq!(writes, 4);
    let _ = q;
}

#[test]
fn a_linked_record_can_be_told_about_and_the_where_decides_who_is_told() {
    let autos = r#"
  lost_deal:
    run_as: ops_bot
    when: { entity: Deal, moves: { to: LOST } }
    do:
      - for_each:
          entity: Quotation
          via: deal
          where: "status == 'DRAFT'"
          do:
            - notify: { to: owner, title: "Quotation {title} is affected" }
"#;
    let app = app(autos);
    for (n, roles) in [("ann", vec!["sales"]), ("bob", vec!["sales"])] {
        users::create(&app.db, n, "a long password 1", Scope::Use).unwrap();
        users::set_roles(&app.db, n, &roles.iter().map(|r| r.to_string()).collect::<Vec<_>>()).unwrap();
    }
    let d = post(&app, "Deal", json!({"name": "ERP"}));
    post(&app, "Quotation", json!({"title": "A", "deal": d, "owner": "ann"}));
    let b = post(&app, "Quotation", json!({"title": "B", "deal": d, "owner": "bob"}));
    patch(&app, "Quotation", &b, json!({"status": "ISSUED"}));
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    let mut st = app.db.prepare("SELECT \"user\", title FROM _notifications ORDER BY \"user\"").unwrap();
    let rows: Vec<(String, String)> = st.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(rows, vec![("ann".to_string(), "Quotation A is affected".to_string())]);
    assert_eq!(run_of(&app, "lost_deal")["status"], "done");
}

/// A record whose second action is refused (the invariant on the note), on
/// a database that undoes the refused record's first action, and on one
/// that cannot undo a write (as on the Cloudflare Worker).
fn second_action_refused(app: &App, undoes: bool) {
    let (d, q) = deal_with(app, "Blocked", &[("A", "DRAFT")]);
    patch(app, "Deal", &d, json!({"stage": "LOST"}));
    run(app);
    let r = runs(app).into_iter().find(|r| r["record_id"] == json!(d)).unwrap();
    assert_eq!(r["status"], "failed");
    assert!(r["error"].as_str().unwrap().contains("This note is blocked"), "{}", r);
    let child = &r["children"]["items"][0];
    let status = get(app, "Quotation", &q[0])["status"].as_str().unwrap().to_string();
    if undoes {
        assert_eq!(status, "DRAFT", "the move is undone with the refused update");
    } else {
        assert_eq!(status, "WITHDRAWN", "a write that cannot be undone stays made ...");
    }
    assert_eq!(child["status"], "failed");
    // the cause fixed, "Run again" finishes the record: from its next action where the first one stayed made
    patch(app, "Deal", &d, json!({"name": "Fine"}));
    let moves_before = audits(app, &q[0]);
    automations::retry(&app.db, &app.contract, &root(), r["id"].as_str().unwrap()).unwrap();
    run(app);
    let after = get(app, "Quotation", &q[0]);
    assert_eq!((after["status"].as_str(), after["note"].as_str()), (Some("WITHDRAWN"), Some("Deal Fine was lost")));
    let made = audits(app, &q[0]) - moves_before;
    assert_eq!(made, if undoes { 2 } else { 1 }, "... and is never made again");
    let r = runs(app).into_iter().find(|r| r["record_id"] == json!(d)).unwrap();
    assert_eq!((r["status"].as_str(), r["children"]["done"].as_u64()), (Some("done"), Some(1)));
}

#[test]
fn a_record_refused_part_way_is_finished_by_run_again_without_repeating_an_action() {
    second_action_refused(&app(LOST), true);
    // a database that cannot undo a write
    let dir = std::env::temp_dir().join(format!("keelson-foreach-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::backends::open_without_transactions(dir.join("k.db").to_str().unwrap()).unwrap();
    users::ensure(&db).unwrap();
    let contract = changes::parse_and_check(&contract_with(LOST)).unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    second_action_refused(&App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }, false);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_record_no_longer_reached_is_skipped_on_run_again() {
    let app = app(LOST);
    let (d, q) = deal_with(&app, "ERP", &[("locked", "DRAFT"), ("B", "DRAFT")]);
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    let r = run_of(&app, "lost_deal");
    assert_eq!(r["status"], "failed");
    // the refused quotation is issued by hand instead: `where` no longer holds for it
    patch(&app, "Quotation", &q[0], json!({"status": "ISSUED"}));
    automations::retry(&app.db, &app.contract, &root(), r["id"].as_str().unwrap()).unwrap();
    run(&app);
    let r = run_of(&app, "lost_deal");
    assert_eq!((r["status"].as_str(), r["children"]["done"].as_u64(), r["children"]["failed"].as_u64(), r["children"]["skipped"].as_u64()), (Some("done"), Some(1), Some(0), Some(1)), "{}", r);
    assert_eq!(get(&app, "Quotation", &q[0])["status"], "ISSUED");
}

#[test]
fn a_linked_record_s_notification_is_held_back_when_the_if_reads_what_its_owner_may_not() {
    let autos = r#"
  lost_deal:
    run_as: ops_bot
    when: { entity: Deal, moves: { to: LOST } }
    if: "margin > 10"
    do:
      - for_each:
          entity: Quotation
          via: deal
          do:
            - notify: { to: owner, title: "Quotation {title} is affected" }
"#;
    let app = app(autos);
    for (n, role) in [("ann", "sales"), ("mia", "manager")] {
        users::create(&app.db, n, "a long password 1", Scope::Use).unwrap();
        users::set_roles(&app.db, n, &[role.to_string()]).unwrap();
    }
    let d = post(&app, "Deal", json!({"name": "ERP", "margin": 20}));
    post(&app, "Quotation", json!({"title": "A", "deal": d, "owner": "ann"}));
    post(&app, "Quotation", json!({"title": "B", "deal": d, "owner": "mia"}));
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    let mut st = app.db.prepare("SELECT \"user\" FROM _notifications").unwrap();
    let told: Vec<String> = st.query_map(params![], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(told, ["mia"], "the margin decided it; only someone who may read the margin is told");
}

#[test]
fn for_each_automation_refuses_notifications_decided_by_hidden_trigger_values() {
    for (selection, linked) in [("entity: Quotation, via: deal", true), ("entity: Deal, same: [name]", false)] {
        for (event, step) in [("changed: [stage]", "if: 'margin > 10'\n        "), ("changed: [margin]", "")] {
            let autos = format!(r#"
  tell_readers:
    run_as: ops_bot
    when: {{ entity: Deal, {event} }}
    do:
      - {step}for_each: {{ {selection}, do: [{{ notify: {{ to: sales, title: Review needed }} }}] }}
"#);
            let app = app(&autos);
            for (name, role) in [("example-reader", "sales"), ("example-manager", "manager")] {
                users::create(&app.db, name, "a long password 1", Scope::Use).unwrap();
                users::set_roles(&app.db, name, &[role.into()]).unwrap();
            }
            let source = post(&app, "Deal", json!({"name": "Works"}));
            if linked {
                post(&app, "Quotation", json!({"title": "Linked", "deal": source}));
            } else {
                post(&app, "Deal", json!({"name": "Works"}));
            }
            patch(&app, "Deal", &source, json!({"stage": "LOST", "margin": 20}));
            run(&app);
            let mut st = app.db.prepare("SELECT \"user\" FROM _notifications").unwrap();
            let told: Vec<String> = st.query_map(params![], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
            assert_eq!(told, ["example-manager"], "{selection}, {event}");
        }
    }
}

#[test]
fn for_each_on_postgres() {
    let Some(pg) = crate::migrate_tests::PgDb::new("foreach") else { return crate::migrate_tests::skip_note("for_each_on_postgres") };
    let db = crate::backends::open(&pg.url).unwrap();
    keelson_core::auth::ensure(&db).unwrap();
    users::ensure(&db).unwrap();
    changes::ensure(&db).unwrap();
    let contract = changes::parse_and_check(&contract_with(LOST)).unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    let app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    let (d, q) = deal_with(&app, "ERP", &[("A", "DRAFT"), ("locked", "DRAFT"), ("C", "ISSUED")]);
    patch(&app, "Deal", &d, json!({"stage": "LOST"}));
    run(&app);
    let st = |app: &App, id: &str| get(app, "Quotation", id)["status"].as_str().unwrap().to_string();
    assert_eq!([st(&app, &q[0]), st(&app, &q[1]), st(&app, &q[2])], ["WITHDRAWN", "DRAFT", "ISSUED"]);
    let r = run_of(&app, "lost_deal");
    assert_eq!((r["status"].as_str(), r["children"]["done"].as_u64(), r["children"]["failed"].as_u64()), (Some("failed"), Some(1), Some(1)));
    patch(&app, "Quotation", &q[1], json!({"title": "B"}));
    automations::retry(&app.db, &app.contract, &root(), r["id"].as_str().unwrap()).unwrap();
    run(&app);
    assert_eq!(st(&app, &q[1]), "WITHDRAWN");
    assert_eq!(run_of(&app, "lost_deal")["status"], "done");
}

fn check(autos: &str) -> Vec<String> {
    match changes::parse_and_check(&contract_with(autos)) {
        Ok(_) => vec![],
        Err(e) => e.iter().map(|x| x.to_string()).collect(),
    }
}

fn refused(autos: &str, want: &str) {
    let errs = check(autos);
    assert!(errs.iter().any(|e| e.contains(want)), "expected `{}` in {:#?}", want, errs);
}

fn one(fe: &str) -> String {
    format!("  a:\n    run_as: ops_bot\n    when: {{ entity: Deal, moves: {{ to: LOST }} }}\n    do:\n      - for_each: {}\n", fe)
}

#[test]
fn the_contract_checks_for_each() {
    assert!(check(LOST).is_empty(), "{:?}", check(LOST));
    refused(&one("{ entity: Nope, via: deal, do: [{ move: withdraw }] }"), "automations.a.do[0].for_each.entity: `Nope` is not an entity");
    refused(&one("{ entity: Quotation, via: title, do: [{ move: withdraw }] }"), "for_each.via: `title` must be a ref field of Quotation that points at Deal");
    refused(&one("{ entity: Task, via: quotation, do: [{ update: { set: { title: \"'x'\" } } }] }"), "for_each.via: `quotation` must be a ref field of Task that points at Deal");
    refused(&one("{ entity: Quotation, via: deal, where: \"status ==\", do: [{ move: withdraw }] }"), "for_each.where");
    refused(&one("{ entity: Quotation, via: deal, where: \"stage == 'x'\", do: [{ move: withdraw }] }"), "for_each.where");
    refused(&one("{ entity: Quotation, via: deal, do: [] }"), "for_each.do: list at least one action (update, move, create or notify) for each Quotation");
    refused(&one("{ entity: Quotation, via: deal, do: [{ move: finish }] }"), "for_each.do[0].move: `finish` is not a move of Quotation");
    refused(&one("{ entity: Quotation, via: deal, do: [{ update: { set: { nope: \"1\" } } }] }"), "`nope` is not a field of Quotation");
    // a line for each linked record: `link` must point back at the record that fired
    assert!(check(&one("{ entity: Quotation, via: deal, do: [{ create: { entity: Task, data: { title: \"'x'\", quotation: \"id\" } } }] }")).is_empty());
    refused(&one("{ entity: Quotation, via: deal, do: [{ create: { entity: Task, link: quotation, data: { title: \"'x'\" } } }] }"), "link: `quotation` must be a ref field of Task that points at Deal");
    refused(&one("{ entity: Quotation, via: deal, do: [{ move: withdraw, record: deal }] }"), "for_each.do[0]: each action of a for_each is exactly one of update, move, create or notify");
    refused(&one("{ entity: Quotation, via: deal, do: [{ update: { record: deal, set: { name: \"'x'\" } } }] }"), "an action in a for_each changes the Quotation itself");
    refused(&one("{ entity: Quotation, via: deal, do: [{ for_each: { entity: Task, via: quotation, do: [{ update: { set: { title: \"'x'\" } } }] } }] }"), "a for_each cannot hold another for_each");
    refused(&one("{ entity: Quotation, via: deal, do: [{ notify: { to: nobody, title: x } }] }"), "for_each.do[0].notify.to");
    refused(&one("{ entity: Quotation, via: deal, sort: title, do: [{ move: withdraw }] }"), "`sort` is not part of a for_each");
    // a value someone could not read where it came from is not copied, nor decides what others see
    refused(&one("{ entity: Quotation, via: deal, do: [{ update: { set: { note: \"secret\" } } }] }"), "`secret` of Quotation is not visible to everyone who can read Quotation.note");
    refused(&one("{ entity: Quotation, via: deal, do: [{ update: { set: { note: \"deal.margin\" } } }] }"), "`deal.margin` of Quotation is not visible to everyone who can read Quotation.note");
    refused(&one("{ entity: Quotation, via: deal, where: \"secret == 'x'\", do: [{ move: withdraw }] }"), "the `where` reads `secret` of Quotation");
    let with_if = "  a:\n    run_as: ops_bot\n    when: { entity: Deal, moves: { to: LOST } }\n    if: \"margin > 10\"\n    do:\n      - for_each: { entity: Quotation, via: deal, do: [{ move: withdraw }] }\n";
    refused(with_if, "the `if` reads `margin` of Deal");
}
