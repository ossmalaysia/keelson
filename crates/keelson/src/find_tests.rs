//! Finding records by a value in automations (`find`, `count`), a step's own
//! `if`, indexed computed fields, running an automation once on existing
//! records, and the four rules that file a mail on its customer, end to end
//! on a real SQLite database with made-up data.
use crate::test_support::{insert_raw, open, root, who};
use keelson_core::auth::Actor;
use keelson_core::automations::{self, run_due};
use keelson_core::lookups::{Finding, MAX_FINDS, MAX_MATCHES};
use keelson_core::{changes, handle, params, route, App};
use serde_json::{json, Value};
use std::cell::Cell;

const BASE: &str = include_str!("find_contract.yaml");

fn app(autos: &str) -> App {
    let (db, contract) = open(&with(autos));
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

fn with(autos: &str) -> String {
    if autos.is_empty() {
        BASE.to_string()
    } else {
        format!("{}\nautomations:\n{}", BASE, autos)
    }
}

fn post(app: &App, ent: &str, body: Value) -> String {
    let v = handle(&app.db, &app.contract, &root(), "POST", &format!("/api/v1/records/{}", ent), &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e)).1;
    v["id"].as_str().unwrap().to_string()
}

fn get(app: &App, ent: &str, id: &str) -> Value {
    handle(&app.db, &app.contract, &root(), "GET", &format!("/api/v1/records/{}/{}", ent, id), "").unwrap().1
}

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

fn runs(app: &App) -> Vec<Value> {
    automations::runs(&app.db, &root(), "limit=500").unwrap()["items"].as_array().unwrap().clone()
}

/// The made-up customers and contacts most tests use.
struct World {
    acme: String,
    beta: String,
    gamma: String,
    ana: String,
}

fn world(app: &App) -> World {
    let acme = post(app, "Customer", json!({"name": "Acme Trading"}));
    let beta = post(app, "Customer", json!({"name": "Beta Works"}));
    let gamma = post(app, "Customer", json!({"name": "Gamma Home"}));
    let ana = post(app, "Contact", json!({"customer": acme, "name": "Ana", "email": "ana@acme.example", "code": "K1"}));
    post(app, "Contact", json!({"customer": acme, "name": "Bob", "email": "Bob@ACME.example"}));
    post(app, "Contact", json!({"customer": beta, "name": "Cy", "email": "cy@beta.example"}));
    post(app, "Contact", json!({"customer": acme, "name": "Dee", "email": "dee@shared.example"}));
    post(app, "Contact", json!({"customer": beta, "name": "Eve", "email": "eve@shared.example"}));
    post(app, "Contact", json!({"customer": gamma, "name": "Fay", "email": "fay@gmail.com"}));
    post(app, "Contact", json!({"customer": beta, "name": "Hidden", "email": "hidden@beta.example"}));
    post(app, "MailDomain", json!({"domain": "ours.example", "kind": "OURS"}));
    post(app, "MailDomain", json!({"domain": "gmail.com", "kind": "FREE_MAIL"}));
    World { acme, beta, gamma, ana }
}

fn bot(role: &str) -> Actor {
    Actor { via: keelson_core::auth::Via::System, client: Some(role.to_string()), owner: None, name: format!("automation:{}", role), scope: keelson_core::auth::Scope::Use, roles: vec![role.to_string()], all_data: false, key: true }
}

/// Works `src` out as `role` would in a run, on a record holding `rec`.
fn find_as(app: &App, role: &str, src: &str, rec: Value) -> Result<Value, String> {
    let (actor, used) = (bot(role), Cell::new(0));
    let f = Finding { db: &app.db, contract: &app.contract, actor: &actor, used: &used };
    keelson_expr::eval_with(&keelson_expr::parse(src).unwrap(), &rec, &f).map_err(|e| e.0)
}

fn find(app: &App, src: &str) -> Value {
    find_as(app, "filer", src, json!({})).unwrap()
}

// ---- find and count

#[test]
fn find_gives_the_one_record_and_nothing_for_none_or_several() {
    let app = app("");
    let w = world(&app);
    assert_eq!(find(&app, "find(Contact, email, 'ana@acme.example')"), json!(w.ana));
    assert_eq!(find(&app, "find(Contact, email, 'nobody@acme.example')"), Value::Null);
    assert_eq!(find(&app, "find(Contact, email, '')"), Value::Null, "an empty value finds nothing");
    assert_eq!(find(&app, "find(Contact, email, null)"), Value::Null);
    post(&app, "Contact", json!({"customer": w.acme, "name": "Ana again", "email": "ana@acme.example"}));
    assert_eq!(find(&app, "find(Contact, email, 'ana@acme.example')"), Value::Null, "two contacts with one address: which one is a guess");
    assert_eq!(find(&app, "find(Contact, email, 'ana@acme.example').customer"), json!(w.acme), "but both are Acme's: the one customer");
    assert_eq!(find(&app, "count(Contact, email, 'ana@acme.example')"), json!(2));
    assert_eq!(find(&app, "count(Contact, email, 'nobody@acme.example')"), json!(0));
    // a field of nothing is nothing, not an error
    assert_eq!(find(&app, "find(Contact, email, 'nobody@acme.example').customer"), Value::Null);
    // by the record's own value
    assert_eq!(find_as(&app, "filer", "find(Contact, email, sender).customer", json!({"sender": "cy@beta.example"})).unwrap(), json!(w.beta));
}

#[test]
fn find_and_count_match_a_number_field_by_number() {
    let app = app("");
    let id = post(&app, "FollowUpRule", json!({"step": 1, "days": 7}));
    assert_eq!(find(&app, "find(FollowUpRule, step, 1)"), json!(id));
    assert_eq!(find(&app, "find(FollowUpRule, step, 1).days"), json!(7));
    assert_eq!(find(&app, "count(FollowUpRule, step, 1)"), json!(1));
    assert_eq!(find_as(&app, "filer", "find(FollowUpRule, id, rule).days", json!({"rule": id})).unwrap(), json!(7));
}

#[test]
fn a_lookup_can_work_out_the_number_to_match_from_the_record() {
    let app = app("");
    post(&app, "FollowUpRule", json!({"step": 2, "days": 7}));
    post(&app, "FollowUpRule", json!({"step": 3, "days": 14}));
    let src = "find(FollowUpRule, step, coalesce(attempts, 0) + 2).days";
    for (attempts, days) in [(json!(0), 7), (Value::Null, 7), (json!(1), 14)] {
        assert_eq!(find_as(&app, "filer", src, json!({"attempts": attempts})).unwrap(), json!(days));
    }
}

#[test]
fn a_number_lookup_matches_stored_integers_and_decimals() {
    let app = app("");
    let at = Some("2026-01-01T00:00:00Z");
    insert_raw(&app.db, "FollowUpRule", "one", at, at, r#"{"step": 1.0, "days": 7}"#);
    insert_raw(&app.db, "FollowUpRule", "fraction", at, at, r#"{"step": 1.25, "days": 14}"#);
    insert_raw(&app.db, "FollowUpRule", "text", at, at, r#"{"step": "1", "days": 21}"#);
    assert_eq!(find(&app, "find(FollowUpRule, step, 1)"), json!("one"));
    assert_eq!(find(&app, "count(FollowUpRule, step, 1)"), json!(1));
    assert_eq!(find(&app, "find(FollowUpRule, step, 1.25).days"), json!(14));
    assert_eq!(find(&app, "find(FollowUpRule, step, '1')"), Value::Null);
    assert_eq!(find(&app, "count(FollowUpRule, step, '1')"), json!(0));
}

#[test]
fn a_number_lookup_uses_only_numbers_in_a_list() {
    let app = app("");
    let id = post(&app, "FollowUpRule", json!({"step": 1, "days": 7}));
    post(&app, "FollowUpRule", json!({"step": 2, "days": 14}));
    assert_eq!(find(&app, "find(FollowUpRule, step, [1, 1.0, null, '2', ''])"), json!(id));
    assert_eq!(find(&app, "count(FollowUpRule, step, [1, 2, 1, null, '3'])"), json!(2));
    assert_eq!(find(&app, "find(FollowUpRule, step, 99)"), Value::Null);
    assert_eq!(find(&app, "count(FollowUpRule, step, 99)"), json!(0));
    assert_eq!(find(&app, "find(FollowUpRule, step, '1')"), Value::Null);
    assert_eq!(find(&app, "count(FollowUpRule, step, '1')"), json!(0));
    assert_eq!(find(&app, "find(FollowUpRule, step, [null, ''])"), Value::Null);
    assert_eq!(find(&app, "count(FollowUpRule, step, [null, ''])"), json!(0));
}

#[test]
fn a_lookup_rejects_numbers_on_text_fields_and_invalid_value_types() {
    let app = app("");
    let e = find_as(&app, "filer", "find(Contact, code, 1)", json!({})).unwrap_err();
    assert!(e.contains("Contact.code holds text") && e.contains("must be text, not a number"), "{e}");
    let e = find_as(&app, "filer", "find(FollowUpRule, step, true)", json!({})).unwrap_err();
    assert!(e.contains("must be a number") && e.contains("true or false"), "{e}");
    let e = find_as(&app, "filer", "count(FollowUpRule, step, [1, [2]])", json!({})).unwrap_err();
    assert!(e.contains("not a list"), "{e}");
    let e = find_as(&app, "filer", "count(FollowUpRule, step, candidate)", json!({"candidate": {"step": 1}})).unwrap_err();
    assert!(e.contains("not an object"), "{e}");
}

#[test]
fn a_number_lookup_reads_as_its_role() {
    let app = app("");
    post(&app, "FollowUpRule", json!({"step": 1, "days": 7}));
    assert_eq!(find_as(&app, "outsider", "find(FollowUpRule, step, 1)", json!({})).unwrap(), Value::Null);
    assert_eq!(find_as(&app, "outsider", "count(FollowUpRule, step, 1)", json!({})).unwrap(), json!(0));
}

#[test]
fn a_number_lookup_limits_the_distinct_numbers() {
    let app = app("");
    post(&app, "FollowUpRule", json!({"step": 1, "days": 7}));
    let src = "count(FollowUpRule, step, steps)";
    let mut steps: Vec<Value> = (1..=50).map(Value::from).collect();
    steps.push(json!(1.0));
    assert_eq!(find_as(&app, "filer", src, json!({"steps": steps})).unwrap(), json!(1));
    steps.push(json!(51));
    assert_eq!(find_as(&app, "filer", src, json!({"steps": steps})).unwrap(), Value::Null);
}

#[test]
fn an_automation_stores_a_value_found_by_number() {
    let app = app(&on_mail("update: { set: { hits: \"find(FollowUpRule, step, coalesce(hits, 0) + 1).days\" } }"));
    post(&app, "FollowUpRule", json!({"step": 1, "days": 7}));
    let m = post(&app, "Mail", json!({"subject": "hello"}));
    assert_eq!(run(&app), 1);
    let r = &runs(&app)[0];
    assert_eq!(r["status"], "done", "{r}");
    assert_eq!(get(&app, "Mail", &m)["hits"], json!(7));
}

#[test]
fn an_email_field_is_found_ignoring_case_and_spaces_and_other_text_exactly() {
    let app = app("");
    let w = world(&app);
    assert_eq!(find(&app, "find(Contact, email, '  ANA@Acme.Example ')"), json!(w.ana));
    // stored as typed (`Bob@ACME.example`), found lower-cased
    assert_eq!(find(&app, "find(Contact, email, 'bob@acme.example').customer"), json!(w.acme));
    // MailDomain.domain is plain text: exact
    assert_eq!(find(&app, "find(MailDomain, domain, 'gmail.com').kind"), json!("FREE_MAIL"));
    assert_eq!(find(&app, "find(MailDomain, domain, 'GMAIL.com').kind"), Value::Null);
    // the lookups read through their indexes, not every row
    let plan = |field: &str| {
        let edef = &app.contract["entities"]["Contact"];
        let sql = format!("EXPLAIN QUERY PLAN SELECT id FROM \"Contact\" WHERE {} IN ('a', 'b') ORDER BY id", keelson_core::lookups::match_sql(&app.db, edef, field));
        let mut st = app.db.prepare(&sql).unwrap();
        st.query_map(params![], |r| r.get::<_, String>(3)).unwrap().flatten().collect::<Vec<_>>().join(" | ")
    };
    assert!(plan("email").contains("kx_Contact_email_ci"), "{}", plan("email"));
    assert!(plan("email_domain").contains("kx_Contact_email_domain"), "{}", plan("email_domain"));
}

#[test]
fn a_record_or_field_the_role_may_not_read_is_not_found() {
    let app = app("");
    let w = world(&app);
    // a row its `where` hides
    assert_eq!(find_as(&app, "filer", "find(Contact, email, 'hidden@beta.example').customer", json!({})).unwrap(), json!(w.beta));
    assert_eq!(find_as(&app, "narrow_bot", "find(Contact, email, 'hidden@beta.example')", json!({})).unwrap(), Value::Null);
    assert_eq!(find_as(&app, "narrow_bot", "count(Contact, email_domain, 'beta.example')", json!({})).unwrap(), json!(1), "Cy, not Hidden");
    assert_eq!(find_as(&app, "filer", "count(Contact, email_domain, 'beta.example')", json!({})).unwrap(), json!(2));
    // a field it may not read: neither matched on nor given back
    assert_eq!(find_as(&app, "filer", "find(Contact, code, 'K1')", json!({})).unwrap(), json!(w.ana));
    assert_eq!(find_as(&app, "narrow_bot", "find(Contact, code, 'K1')", json!({})).unwrap(), Value::Null);
    assert_eq!(find_as(&app, "narrow_bot", "count(Contact, code, 'K1')", json!({})).unwrap(), json!(0));
    assert_eq!(find_as(&app, "narrow_bot", "find(Contact, email, 'ana@acme.example').code", json!({})).unwrap(), Value::Null);
    // an entity it may not read at all
    assert_eq!(find_as(&app, "outsider", "find(Contact, email, 'ana@acme.example')", json!({})).unwrap(), Value::Null);
    assert_eq!(find_as(&app, "outsider", "count(Contact, email, 'ana@acme.example')", json!({})).unwrap(), json!(0));
}

#[test]
fn lookups_are_bounded_per_run_and_per_lookup() {
    let app = app("");
    let w = world(&app);
    // a run may make MAX_FINDS lookups
    let (actor, used) = (bot("filer"), Cell::new(0));
    let f = Finding { db: &app.db, contract: &app.contract, actor: &actor, used: &used };
    let one = keelson_expr::parse("count(Contact, email, 'ana@acme.example')").unwrap();
    for _ in 0..MAX_FINDS {
        assert_eq!(keelson_expr::eval_with(&one, &json!({}), &f).unwrap(), json!(1));
    }
    let e = keelson_expr::eval_with(&one, &json!({}), &f).unwrap_err().0;
    assert!(e.contains(&format!("at most {} lookups", MAX_FINDS)), "{e}");
    // a lookup reads at most MAX_MATCHES records: past that, no answer rather than part of one
    for i in 0..=MAX_MATCHES {
        let data = json!({"customer": w.gamma, "name": format!("N{i}"), "email": format!("n{i}@many.example"), "email_domain": "many.example"});
        insert_raw(&app.db, "Contact", &format!("ct_many_{i:04}"), Some("2026-01-01T00:00:00Z"), Some("2026-01-01T00:00:00Z"), &data.to_string());
    }
    assert_eq!(find(&app, "count(Contact, email_domain, 'many.example')"), Value::Null);
    assert_eq!(find(&app, "find(Contact, email_domain, 'many.example').customer"), Value::Null);
    // and matches a list of at most MAX_VALUES values
    let many: Vec<String> = (0..60).map(|i| format!("'x{i}@x.example'")).collect();
    assert_eq!(find(&app, &format!("count(Contact, email, [{}])", many.join(", "))), Value::Null);
    // outside an automation there is no one to answer it
    let e = keelson_expr::eval(&keelson_expr::parse("find(Contact, email, 'a@b.example')").unwrap(), &json!({})).unwrap_err().0;
    assert!(e.contains("only in an automation"), "{e}");
}

#[test]
fn a_run_that_makes_too_many_lookups_fails_saying_so() {
    let many: Vec<String> = (0..=MAX_FINDS).map(|i| format!("count(Contact, email, 'p{i}@x.example')")).collect();
    let app = app(&format!(
        "  greedy:\n    run_as: filer\n    when: {{ entity: Mail, created: true }}\n    if: \"{} >= 0\"\n    do:\n      - update: {{ set: {{ note: \"'ran'\" }} }}\n",
        many.join(" + ")
    ));
    let m = post(&app, "Mail", json!({"subject": "hi"}));
    run(&app);
    let r = &runs(&app)[0];
    assert_eq!(r["status"], "failed");
    assert!(r["error"].as_str().unwrap().contains("at most 20 lookups"), "{}", r);
    assert_eq!(get(&app, "Mail", &m)["note"], Value::Null, "nothing was changed");
}

#[test]
fn a_domain_used_by_contacts_of_exactly_one_customer() {
    let app = app("");
    let w = world(&app);
    // two Acme contacts on acme.example: one customer
    assert_eq!(find(&app, "find(Contact, email_domain, domain('New Person <new@ACME.example>')).customer"), json!(w.acme));
    assert_eq!(find(&app, "count(Contact, email_domain, 'acme.example')"), json!(2));
    // shared.example is used by an Acme and a Beta contact: nothing
    assert_eq!(find(&app, "find(Contact, email_domain, 'shared.example').customer"), Value::Null);
    assert_eq!(find(&app, "find(Contact, email_domain, domain('not an address')).customer"), Value::Null);
    // the computed value is kept with each record, and indexed
    let kept: String = app.db.query_row("SELECT json_extract(data, '$.email_domain') FROM Contact WHERE id = ?1", params![w.ana], |r| r.get(0)).unwrap();
    assert_eq!(kept, "acme.example");
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'kx_Contact_email_domain'", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

#[test]
fn records_written_before_an_indexed_computed_field_are_brought_up_to_date() {
    // a contact written before Contact had `email_domain`
    let before = BASE.replace("    computed:\n      email_domain: { type: text, expr: \"domain(email)\", index: true }\n", "");
    assert_ne!(before, BASE);
    let (db, _) = open(&before);
    insert_raw(&db, "Contact", "ct_old", Some("2025-01-01T00:00:00Z"), Some("2025-01-01T00:00:00Z"), r#"{"name": "Old", "email": "Old@Legacy.example"}"#);
    let app = App { db, contract: changes::parse_and_check(BASE).unwrap(), contract_path: String::new(), throttle: Default::default(), files: None };
    assert_eq!(find(&app, "count(Contact, email_domain, 'legacy.example')"), json!(0), "not kept yet");
    // what loading the contract that adds it does, once per definition
    keelson_core::ensure_tables(&app.db, &app.contract).unwrap();
    assert_eq!(find(&app, "count(Contact, email_domain, 'legacy.example')"), json!(1));
    // one loaded around the rules later (an import) is filled in at the next load
    insert_raw(&app.db, "Contact", "ct_imported", Some("2025-01-01T00:00:00Z"), Some("2025-01-01T00:00:00Z"), r#"{"name": "Imp", "email": "imp@Legacy.example"}"#);
    keelson_core::ensure_tables(&app.db, &app.contract).unwrap();
    assert_eq!(find(&app, "count(Contact, email_domain, 'legacy.example')"), json!(2));
    let version: i64 = app.db.query_row("SELECT version FROM Contact WHERE id = 'ct_old'", params![], |r| r.get(0)).unwrap();
    assert_eq!(version, 1, "a derived value: the record's version is not touched");
    // a changed expression is worked out again on every record
    let changed = BASE.replace("expr: \"domain(email)\"", "expr: \"upper(domain(email))\"");
    let c2 = changes::parse_and_check(&changed).unwrap();
    keelson_core::refresh_stored(&app.db, &c2);
    let kept: String = app.db.query_row("SELECT json_extract(data, '$.email_domain') FROM Contact WHERE id = 'ct_old'", params![], |r| r.get(0)).unwrap();
    assert_eq!(kept, "LEGACY.EXAMPLE");
}

#[test]
fn a_known_contact_among_the_recipients() {
    let app = app("");
    let w = world(&app);
    let to = |list: &str| find_as(&app, "filer", "find(Contact, email, addresses(to)).customer", json!({"to": list})).unwrap();
    assert_eq!(to("someone@other.example, Cy <CY@beta.example>; staff@ours.example"), json!(w.beta));
    assert_eq!(to("ana@acme.example, bob@acme.example"), json!(w.acme), "two contacts of one customer");
    assert_eq!(to("someone@other.example, nobody@else.example"), Value::Null, "none known");
    assert_eq!(to("ana@acme.example; cy@beta.example"), Value::Null, "known contacts of two customers: nothing");
    assert_eq!(to(""), Value::Null);
    assert_eq!(find_as(&app, "filer", "count(Contact, email, addresses(to))", json!({"to": "ana@acme.example, cy@beta.example, x@y.example"})).unwrap(), json!(2));
}

// ---- a step's own `if`

#[test]
fn a_step_runs_only_when_its_if_holds_and_sees_what_earlier_steps_did() {
    let app = app(r#"
  steps:
    run_as: filer
    when: { entity: Mail, created: true }
    do:
      - update: { set: { note: "'first'" } }
      - if: "note == 'first'"
        update: { set: { hits: "1" } }
      - if: "note == 'never'"
        update: { set: { hits: "99" } }
      - if: "hits == 1"
        update: { set: { filed_by: "'saw hits'" } }
"#);
    let m = post(&app, "Mail", json!({"subject": "hello"}));
    run(&app);
    let mail = get(&app, "Mail", &m);
    assert_eq!((mail["note"].as_str(), mail["hits"].as_i64(), mail["filed_by"].as_str()), (Some("first"), Some(1), Some("saw hits")));
    let r = &runs(&app)[0];
    assert_eq!((r["status"].as_str(), r["step"].as_i64()), (Some("done"), Some(4)), "a step passed over still counts as made");
    // three writes, each audited as the automation
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM _audit WHERE entity = 'Mail' AND actor = 'automation:steps'", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 3);
}

#[test]
fn a_step_if_that_gives_something_else_fails_the_run() {
    let app = app("  odd:\n    run_as: filer\n    when: { entity: Mail, created: true }\n    do:\n      - if: \"subject\"\n        update: { set: { note: \"'x'\" } }\n");
    post(&app, "Mail", json!({"subject": "hello"}));
    run(&app);
    let r = &runs(&app)[0];
    assert_eq!(r["status"], "failed");
    assert!(r["error"].as_str().unwrap().contains("the step's `if` must give true or false"), "{}", r);
}

// ---- contract checks

fn errors(autos: &str) -> String {
    changes::parse_and_check(&with(autos)).err().map(|e| e.join("\n")).unwrap_or_default()
}

fn on_mail(step: &str) -> String {
    format!("  a:\n    run_as: filer\n    when: {{ entity: Mail, created: true }}\n    do:\n      - {}\n", step)
}

#[test]
fn the_contract_checks_finds_and_step_ifs() {
    assert_eq!(errors(&on_mail("update: { set: { customer: \"find(Contact, email, sender).customer\" } }")), "");
    assert_eq!(errors(&on_mail("if: \"customer == null\"\n        update: { set: { note: \"'x'\" } }")), "");
    let cases = [
        (on_mail("update: { set: { note: \"find(Contact, phone, sender)\" } }"), "Contact.phone has no index, so finding by it would read every Contact; mark it `index: true`"),
        (on_mail("update: { set: { note: \"find(Nope, email, sender)\" } }"), "`Nope` is not an entity"),
        (on_mail("update: { set: { note: \"find(Contact, nope, sender)\" } }"), "`nope` is not a field of Contact"),
        (on_mail("update: { set: { note: \"find(Contact, email, sender).nope\" } }"), "find(...).nope: `nope` is not a stored field of Contact"),
        (on_mail("update: { set: { note: \"find(Contact, email, sendr)\" } }"), "`sendr` is not a field of Mail"),
        (on_mail("update: { set: { note: \"find(Contact, email)\" } }"), "find() takes 3 arguments"),
        (on_mail("update: { set: { note: \"find(Contact, email, sender).customer.name\" } }"), "reads one field of what it finds"),
        (on_mail("update: { set: { note: \"count(Contact, email, sender).customer\" } }"), "count() gives a number"),
        (on_mail("if: \"nope == 1\"\n        update: { set: { note: \"'x'\" } }"), "automations.a.do[0].if: `nope` is not a field of Mail"),
        (on_mail("if: 3\n        update: { set: { note: \"'x'\" } }"), "automations.a.do[0].if: must be an expression in quotes"),
    ];
    for (yaml, want) in cases {
        let got = errors(&yaml);
        assert!(got.contains(want), "{}\nwanted: {}\ngot: {}", yaml, want, got);
    }
    // not where it would run outside a run's bounds, or decide who is told
    let schedule = "  s:\n    run_as: filer\n    every: hourly\n    for: { entity: Mail, where: \"find(Contact, email, sender) != null\" }\n    do:\n      - update: { set: { note: \"'x'\" } }\n";
    assert!(errors(schedule).contains("find() reads other records, so it can be used only in an automation's `if`"), "{}", errors(schedule));
    let notify = "  n:\n    run_as: filer\n    when: { entity: Mail, created: true }\n    if: \"find(Contact, email, sender) != null\"\n    do:\n      - notify: { to: [sales], title: \"Mail from a contact\" }\n";
    assert!(errors(notify).contains("cannot decide an automation that sends notifications"), "{}", errors(notify));
    // nor outside automations
    let computed = BASE.replace("      email_domain: { type: text, expr: \"domain(email)\", index: true }\n", "      email_domain: { type: text, expr: \"domain(email)\", index: true }\n      twin: { type: number, expr: \"count(Contact, email, email)\" }\n");
    let e = changes::parse_and_check(&computed).unwrap_err().join("\n");
    assert!(e.contains("unknown function `count`"), "{}", e);
}

#[test]
fn an_indexed_computed_field_must_be_worked_out_from_the_record_alone() {
    let swap = |expr: &str| BASE.replace("expr: \"domain(email)\", index: true", expr);
    let e = changes::parse_and_check(&swap("expr: \"customer.name\", index: true")).unwrap_err().join("\n");
    assert!(e.contains("Contact.computed.email_domain.index: `customer.name` is not a stored field of Contact"), "{}", e);
    let e = changes::parse_and_check(&swap("expr: \"email + date(today(), 'x')\", index: true")).unwrap_err().join("\n");
    assert!(e.contains("it uses today()"), "{}", e);
    let e = changes::parse_and_check(&swap("expr: \"domain(email)\", index: yes")).unwrap_err().join("\n");
    assert!(e.contains("index: must be true or false"), "{}", e);
    assert!(changes::parse_and_check(&BASE.replace("{ type: text, expr: \"domain(email)\"", "{ type: number, expr: \"len(email)\"")).unwrap_err().join("\n").contains("must be `type: text` or `type: email`"));
}

#[test]
fn a_found_value_cannot_be_shown_to_people_who_could_never_read_it() {
    // `outsider` may read Mail but never a Contact: storing a contact's customer in Mail.customer would tell them
    let open_mail = BASE.replace("allow: [read, update] }\n      - { roles: [sales], allow: [read] }\n", "allow: [read, update] }\n      - { roles: [sales, outsider], allow: [read] }\n");
    assert_ne!(open_mail, BASE);
    let yaml = format!("{}\nautomations:\n{}", open_mail, on_mail("update: { set: { customer: \"find(Contact, email, sender).customer\" } }"));
    let e = changes::parse_and_check(&yaml).unwrap_err().join("\n");
    assert!(e.contains("`Contact.email` (through find())") && e.contains("role `outsider`"), "{}", e);
    // an `if` that finds decides what they see, the same
    let gate = format!("{}\nautomations:\n{}", open_mail, on_mail("if: \"count(Contact, email, sender) > 0\"\n        update: { set: { note: \"'from a contact'\" } }"));
    let e = changes::parse_and_check(&gate).unwrap_err().join("\n");
    assert!(e.contains("automations.a.do[0].if: the `if` reads `Contact.email` (through count())"), "{}", e);
    // a field some readers may not see on the records found
    let code = format!("{}\nautomations:\n{}", BASE, on_mail("update: { set: { note: \"find(Contact, code, subject)\" } }"));
    let e = changes::parse_and_check(&code).unwrap_err().join("\n");
    assert!(e.contains("`Contact.code` (through find())") && e.contains("narrow_bot"), "{}", e);
}

// ---- running an automation once on existing records

const FILE_BY_CONTACT: &str = r#"
  by_contact:
    run_as: filer
    when: { entity: Mail, created: true }
    if: "customer == null"
    do:
      - update: { set: { customer: "find(Contact, email, sender).customer", filed_by: "'contact'" } }
"#;

#[test]
fn an_automation_runs_once_on_existing_records_as_its_role_and_can_start_again() {
    // mail from before the automation existed
    let mut app = app("");
    let w = world(&app);
    let from_ana = post(&app, "Mail", json!({"sender": "ana@acme.example", "subject": "a"}));
    let from_cy = post(&app, "Mail", json!({"sender": "cy@beta.example", "subject": "b"}));
    let filed = post(&app, "Mail", json!({"sender": "ana@acme.example", "subject": "c", "customer": w.gamma}));
    let unknown = post(&app, "Mail", json!({"sender": "x@nowhere.example", "subject": "d"}));
    app.contract = changes::parse_and_check(&with(FILE_BY_CONTACT)).unwrap();
    assert!(runs(&app).is_empty(), "adding the automation fires nothing");
    let pass = |app: &mut App, after: &str, limit: i64| {
        route(app, &root(), "POST", "/api/v1/automations/by_contact/existing", &json!({"after": after, "limit": limit}).to_string()).unwrap().1
    };
    // the first page, then stopped
    let p1 = pass(&mut app, "", 2);
    assert_eq!((p1["seen"].as_i64(), p1["queued"].as_i64(), p1["done"].as_bool()), (Some(2), Some(2), Some(false)));
    // started again from the start: the first page is not queued twice
    let again = pass(&mut app, "", 2);
    assert_eq!(again["queued"], 0);
    let mut next = again["next"].as_str().unwrap().to_string();
    loop {
        let p = pass(&mut app, &next, 2);
        if p["done"] == json!(true) {
            break;
        }
        next = p["next"].as_str().unwrap().to_string();
    }
    let end = pass(&mut app, "", 500);
    assert_eq!((end["queued"].as_i64(), end["runs"]["queued"].as_i64()), (Some(0), Some(4)));
    run(&app);
    assert_eq!(get(&app, "Mail", &from_ana)["customer"], json!(w.acme));
    assert_eq!(get(&app, "Mail", &from_cy)["customer"], json!(w.beta));
    assert_eq!(get(&app, "Mail", &filed)["customer"], json!(w.gamma), "its `if` did not accept it: untouched");
    assert_eq!(get(&app, "Mail", &filed)["filed_by"], Value::Null);
    assert_eq!(get(&app, "Mail", &unknown)["customer"], Value::Null);
    let all = runs(&app);
    let mut st: Vec<String> = all.iter().map(|r| r["status"].as_str().unwrap().to_string()).collect();
    st.sort();
    assert_eq!(st, ["done", "done", "done", "skipped"]);
    assert!(all.iter().all(|r| r["trigger"] == "existing record" && r["fired_by"] == "root"));
    // every write audited as the automation, and the pass itself as the person who started it
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM _audit WHERE entity = 'Mail' AND action = 'update' AND actor = 'automation:by_contact'", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 3);
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM _audit WHERE entity = '_automation' AND record_id = 'by_contact' AND action LIKE 'run on existing records%'", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 2, "the two calls that queued something");
    // a second pass changes nothing
    let before: Vec<Value> = [&from_ana, &from_cy, &filed, &unknown].iter().map(|m| get(&app, "Mail", m)).collect();
    let second = pass(&mut app, "", 500);
    assert_eq!(second["queued"], 0);
    assert_eq!(run(&app), 0);
    let after: Vec<Value> = [&from_ana, &from_cy, &filed, &unknown].iter().map(|m| get(&app, "Mail", m)).collect();
    assert_eq!(before, after);
}

#[test]
fn only_an_owner_runs_an_automation_on_existing_records_and_only_a_created_one() {
    let mut app = app(&format!("{}{}", FILE_BY_CONTACT, "  on_change:\n    run_as: filer\n    when: { entity: Mail, changed: [subject] }\n    do:\n      - update: { set: { note: \"'x'\" } }\n"));
    let e = route(&mut app, &who("sam", &["sales"]), "POST", "/api/v1/automations/by_contact/existing", "{}").unwrap_err();
    assert_eq!(e.0, 403);
    let e = route(&mut app, &root(), "POST", "/api/v1/automations/on_change/existing", "{}").unwrap_err();
    assert_eq!(e.1, "not_on_created");
    let e = route(&mut app, &root(), "POST", "/api/v1/automations/nope/existing", "{}").unwrap_err();
    assert_eq!(e.0, 404);
    route(&mut app, &root(), "PUT", "/api/v1/automations/by_contact/paused", r#"{"paused": true}"#).unwrap();
    let e = route(&mut app, &root(), "POST", "/api/v1/automations/by_contact/existing", "{}").unwrap_err();
    assert_eq!(e.1, "paused");
    // the same over MCP
    route(&mut app, &root(), "PUT", "/api/v1/automations/by_contact/paused", r#"{"paused": false}"#).unwrap();
    post(&app, "Mail", json!({"subject": "old"}));
    let _ = automations::take_queued();
    run(&app);
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "run_automation_on_existing", "arguments": {"name": "by_contact"}}});
    let resp = keelson_core::mcp::handle(&mut app, &root(), &msg).unwrap();
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("\"done\":true") || text.contains("\"done\": true"), "{}", resp);
}

// ---- the four filing rules, end to end

const FILE_MAIL: &str = r#"
  file_mail:
    title: File a new mail on its customer
    run_as: filer
    when: { entity: Mail, created: true }
    do:
      # 1. the conversation is already filed: the same customer
      - if: "customer == null && find(Mail, thread, thread).customer != null"
        update: { set: { customer: "find(Mail, thread, thread).customer", filed_by: "'thread'" } }
      # 2. the sender is a known contact: that contact's customer, and the contact
      - if: "customer == null && find(Contact, email, sender).customer != null"
        update: { set: { customer: "find(Contact, email, sender).customer", contact: "find(Contact, email, sender)", filed_by: "'contact'" } }
      # 3. our own staff wrote: the customer of a known contact among the recipients
      - if: "customer == null && find(MailDomain, domain, domain(sender)).kind == 'OURS' && find(Contact, email, addresses(to + ',' + cc)).customer != null"
        update: { set: { customer: "find(Contact, email, addresses(to + ',' + cc)).customer", filed_by: "'recipients'" } }
      # 4. the sender's domain is used by contacts of exactly one customer (never a listed domain: ours, free mail, suppliers)
      - if: "customer == null && domain(sender) != '' && count(MailDomain, domain, domain(sender)) == 0 && find(Contact, email_domain, domain(sender)).customer != null"
        update: { set: { customer: "find(Contact, email_domain, domain(sender)).customer", filed_by: "'domain'" } }
"#;

#[test]
fn the_four_filing_rules_file_a_mail_by_exact_matches_in_order() {
    let app = app(FILE_MAIL);
    let w = world(&app);
    let mail = |body: Value| {
        let id = post(&app, "Mail", body);
        run(&app);
        let m = get(&app, "Mail", &id);
        (m["customer"].as_str().map(String::from), m["filed_by"].as_str().unwrap_or("").to_string(), m["contact"].as_str().map(String::from))
    };
    let some = |s: &String| Some(s.clone());
    // 2: a known contact's exact address (case and spaces aside): customer and contact
    assert_eq!(mail(json!({"sender": " ANA@acme.example", "thread": "t1"})), (some(&w.acme), "contact".into(), some(&w.ana)));
    // 1: a later mail in that conversation, from someone unknown: the same customer
    assert_eq!(mail(json!({"sender": "zed@unknown.example", "thread": "t1"})).0, some(&w.acme));
    // the order: the conversation wins over the sender
    assert_eq!(mail(json!({"sender": "cy@beta.example", "thread": "t1"})).1, "thread");
    // 3: our staff wrote to a customer's contact
    assert_eq!(mail(json!({"sender": "staff@ours.example", "to": "someone@other.example, Cy <cy@beta.example>"})), (some(&w.beta), "recipients".into(), None));
    assert_eq!(mail(json!({"sender": "staff@ours.example", "to": "a@other.example", "cc": "ana@acme.example"})).0, some(&w.acme), "cc counts");
    assert_eq!(mail(json!({"sender": "staff@ours.example", "to": "ana@acme.example, cy@beta.example"})).0, None, "contacts of two customers: not filed");
    assert_eq!(mail(json!({"sender": "staff@ours.example", "to": "a@other.example"})).0, None, "no known recipient: not filed");
    assert_eq!(mail(json!({"sender": "outsider@other.example", "to": "cy@beta.example"})).0, None, "recipients count only when our staff wrote");
    // 4: an unknown person at a company with contacts of one customer
    assert_eq!(mail(json!({"sender": "new.person@acme.example"})), (some(&w.acme), "domain".into(), None));
    assert_eq!(mail(json!({"sender": "x@shared.example"})).0, None, "a domain shared by two customers: not filed");
    // free mail never matches by domain, only by exact address
    assert_eq!(mail(json!({"sender": "stranger@gmail.com"})).0, None);
    let fay = find(&app, "find(Contact, email, 'fay@gmail.com')").as_str().map(String::from);
    assert_eq!(mail(json!({"sender": "fay@gmail.com"})), (some(&w.gamma), "contact".into(), fay));
    // our own domain never matches by domain either
    assert_eq!(mail(json!({"sender": "staff@ours.example"})).0, None);
    // a customer already set is never overwritten
    assert_eq!(mail(json!({"sender": "ana@acme.example", "customer": w.beta, "thread": "t1"})), (some(&w.beta), String::new(), None));
}

// ---- a website form's mail becomes a new lead

const FORM_LABELS: &str = "['Name', 'Email', 'Company', 'Phone', 'Planned use', 'Message']";

fn form_lead() -> String {
    let l = FORM_LABELS;
    let email = format!("labelled(body, 'Email', {l})");
    let company = format!("coalesce(labelled(body, 'Company', {l}), labelled(body, 'Name', {l}))");
    format!(
        r#"
  form_lead:
    title: A website form's mail becomes a lead
    run_as: filer
    when: {{ entity: Mail, created: true }}
    if: "customer == null && find(MailDomain, domain, domain(sender)).kind == 'FORM_SERVICE' && is_email({email})"
    shares: [body, sender, customer]
    do:
      - if: "count(Contact, email, {email}) == 0"
        create:
          entity: Customer
          as: lead
          data: {{ name: "{company}", customer_code: "unique_code({company}, Customer.customer_code, 6)", status: "'LEAD'" }}
      - if: "lead.id != null"
        create:
          entity: Contact
          as: person
          data: {{ customer: "lead.id", name: "labelled(body, 'Name', {l})", email: "{email}", phone: "labelled(body, 'Phone', {l})" }}
      - if: "find(Contact, email, {email}).customer != null"
        update: {{ set: {{ customer: "find(Contact, email, {email}).customer", contact: "coalesce(person.id, find(Contact, email, {email}))", filed_by: "'form'" }} }}
"#
    )
}

fn form(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| if v.is_empty() { format!("{k}\n") } else { format!("{k}\n{v}\n") }).collect()
}

fn count_of(app: &App, ent: &str) -> i64 {
    app.db.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", ent), params![], |r| r.get(0)).unwrap()
}

#[test]
fn a_form_mail_becomes_a_new_customer_and_contact_once() {
    let app = app(&form_lead());
    post(&app, "MailDomain", json!({"domain": "forms.example", "kind": "FORM_SERVICE"}));
    let send = |body: String| {
        let id = post(&app, "Mail", json!({"sender": "noreply@forms.example", "subject": "New enquiry", "body": body}));
        run(&app);
        get(&app, "Mail", &id)
    };
    let dana = form(&[("Name", "Dana Example"), ("Email", "Dana@Example.test"), ("Company", "Example Labs"), ("Phone", "+60 12-000 0000"), ("Planned use", "exploring"), ("Message", "Hello")]);
    let m = send(dana);
    let cust = get(&app, "Customer", m["customer"].as_str().expect("filed"));
    assert_eq!((cust["name"].as_str(), cust["customer_code"].as_str(), cust["status"].as_str()), (Some("Example Labs"), Some("EL"), Some("LEAD")));
    let contact = get(&app, "Contact", m["contact"].as_str().expect("linked to the contact"));
    assert_eq!((contact["name"].as_str(), contact["email"].as_str(), contact["phone"].as_str(), contact["customer"].as_str()), (Some("Dana Example"), Some("Dana@Example.test"), Some("+60 12-000 0000"), cust["id"].as_str()));
    assert_eq!(m["filed_by"], "form");
    let made: String = app.db.query_row("SELECT named FROM _automation_runs WHERE automation = 'form_lead'", params![], |r| r.get(0)).unwrap();
    assert!(made.contains("\"lead\"") && made.contains("\"person\""), "{made}");
    // the same person again (another company typed): nothing new, linked to what exists
    let again = send(form(&[("Name", "Dana E."), ("Email", "dana@example.test"), ("Company", "Other Co"), ("Message", "Me again")]));
    assert_eq!((count_of(&app, "Customer"), count_of(&app, "Contact")), (1, 1));
    assert_eq!((again["customer"].as_str(), again["contact"].as_str()), (cust["id"].as_str(), contact["id"].as_str()));
    // no Email line, or one that is not an address: nothing made, not filed
    for bad in [form(&[("Name", "No Mail"), ("Company", "Nomail Sdn Bhd"), ("Message", "hi")]), form(&[("Name", "Typo"), ("Email", "typo at example"), ("Company", "Typo Ltd")]), form(&[("Name", "Blank"), ("Email", ""), ("Company", "Blank Co")])] {
        let m = send(bad);
        assert_eq!(m["customer"], Value::Null);
        assert_eq!(m["filed_by"], Value::Null);
    }
    assert_eq!((count_of(&app, "Customer"), count_of(&app, "Contact")), (1, 1));
    // a code taken: the next number; no company: the person's name; no Latin letters: the fixed code
    let lines = send(form(&[("Name", "Lee"), ("Email", "lee@lines.example"), ("Company", "Example Lines")]));
    assert_eq!(get(&app, "Customer", lines["customer"].as_str().unwrap())["customer_code"], "EL2");
    let solo = send(form(&[("Name", "Sam Solo"), ("Email", "sam@solo.example"), ("Company", "")]));
    let c = get(&app, "Customer", solo["customer"].as_str().unwrap());
    assert_eq!((c["name"].as_str(), c["customer_code"].as_str()), (Some("Sam Solo"), Some("SS")));
    let chen = send(form(&[("Name", "陈先生"), ("Email", "chen@example.cn"), ("Company", "陈氏贸易")]));
    assert_eq!(get(&app, "Customer", chen["customer"].as_str().unwrap())["customer_code"], "XX");
    // not from a form service: none of this
    let id = post(&app, "Mail", json!({"sender": "someone@else.example", "body": form(&[("Name", "X"), ("Email", "x@x.example")])}));
    run(&app);
    assert_eq!(get(&app, "Mail", &id)["customer"], Value::Null);
}

#[test]
fn a_run_stopped_after_a_named_create_still_knows_the_record_when_run_again() {
    // the filer may not create contacts yet: the run fails at the second step, after making the customer
    let no_contacts = with(&form_lead()).replace("      - { roles: [filer], allow: [read, create] }\n      - { roles: [sales, viewer], allow: [read] }\n", "      - { roles: [filer], allow: [read] }\n      - { roles: [sales, viewer], allow: [read] }\n");
    let (db, contract) = open(&no_contacts);
    let mut app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    post(&app, "MailDomain", json!({"domain": "forms.example", "kind": "FORM_SERVICE"}));
    let m = post(&app, "Mail", json!({"sender": "noreply@forms.example", "body": form(&[("Name", "Ray Retry"), ("Email", "ray@retry.example"), ("Company", "Retry Works")])}));
    run(&app);
    let r = runs(&app)[0].clone();
    assert_eq!((r["status"].as_str(), r["step"].as_i64()), (Some("failed"), Some(1)));
    assert_eq!(count_of(&app, "Customer"), 1);
    // access fixed (the automation itself unchanged): "Run again" carries on with the customer it made
    app.contract = changes::parse_and_check(&with(&form_lead())).unwrap();
    route(&mut app, &root(), "POST", &format!("/api/v1/automations/runs/{}/retry", r["id"].as_str().unwrap()), "").unwrap();
    run(&app);
    assert_eq!((count_of(&app, "Customer"), count_of(&app, "Contact")), (1, 1));
    let mail = get(&app, "Mail", &m);
    let contact = get(&app, "Contact", mail["contact"].as_str().unwrap());
    assert_eq!(contact["customer"], mail["customer"]);
}

#[test]
fn the_contract_checks_named_records() {
    let step = |s: &str| on_mail(s);
    let ok = "create: { entity: Customer, as: lead, data: { name: \"'Lead'\" } }\n      - update: { set: { customer: \"lead.id\" } }";
    assert_eq!(errors(&step(ok)), "");
    let cases = [
        (step("create: { entity: Customer, as: Lead, data: { name: \"'Lead'\" } }"), "a name in lower-case letters"),
        (step("create: { entity: Customer, as: subject, data: { name: \"'Lead'\" } }"), "`subject` is already a name on Mail"),
        (step("update: { set: { customer: \"lead.id\" } }\n      - create: { entity: Customer, as: lead, data: { name: \"'Lead'\" } }"), "`lead` is not a field of Mail"),
        (step("create: { entity: Customer, as: lead, data: { name: \"'Lead'\" } }\n      - update: { set: { note: \"lead.nope\" } }"), "`lead.nope` reads the Customer an earlier step made"),
        (step("create: { entity: Customer, as: lead, data: { name: \"'Lead'\" } }\n      - create: { entity: Customer, as: lead, data: { name: \"'Lead'\" } }"), "names an earlier step's record already"),
        (step("update: { set: { note: \"unique_code(subject, Contact.email, 6)\" } }"), "mark Contact.email `unique: true`"),
    ];
    for (yaml, want) in cases {
        let got = errors(&yaml);
        assert!(got.contains(want), "{}\nwanted: {}\ngot: {}", yaml, want, got);
    }
}

// ---- sharing fields on purpose, and a field filled with the person creating a record

#[test]
fn shares_lets_an_automation_show_the_fields_it_names_and_no_others() {
    let shared = with(&form_lead());
    assert!(changes::parse_and_check(&shared).is_ok());
    // without `shares`: refused, with the usual message (`viewer` reads customers and contacts, not mail)
    let e = changes::parse_and_check(&shared.replace("    shares: [body, sender, customer]\n", "")).unwrap_err().join("\n");
    assert!(e.contains("`body` of Mail is not visible to everyone who can read Customer.name") && e.contains("`viewer`"), "{e}");
    // a field it reads but does not list is still refused
    let e = changes::parse_and_check(&shared.replace("shares: [body, sender, customer]", "shares: [body, customer]")).unwrap_err().join("\n");
    assert!(e.contains("the `if` reads `sender` of Mail, which"), "{e}");
    assert!(!e.contains("`body` of Mail"), "{e}");
    // sharing a link is not sharing what is read through it
    let link = format!("{}\nautomations:\n  a:\n    run_as: filer\n    when: {{ entity: Mail, created: true }}\n    if: \"contact != null\"\n    shares: [contact]\n    do:\n      - create: {{ entity: Customer, data: {{ name: \"contact.code\" }} }}\n", BASE);
    let e = changes::parse_and_check(&link).unwrap_err().join("\n");
    assert!(e.contains("`contact.code` of Mail is not visible to everyone who can read Customer.name"), "{e}");
    // a name that is not a field, or a field it never reads
    let e = changes::parse_and_check(&shared.replace("shares: [body, sender, customer]", "shares: [body, sender, customer, bodyy]")).unwrap_err().join("\n");
    assert!(e.contains("automations.form_lead.shares: `bodyy` is not a field of Mail"), "{e}");
    let e = changes::parse_and_check(&shared.replace("shares: [body, sender, customer]", "shares: [body, sender, customer, cc]")).unwrap_err().join("\n");
    assert!(e.contains("does not read `cc`, so there is nothing to share"), "{e}");
    // the change report says so in words
    let (db, before) = open(&with(""));
    let after = changes::parse_and_check(&shared).unwrap();
    let report = changes::report(&db, &before, &after).to_string();
    assert!(report.contains("form_lead now shares Mail.body, Mail.sender and Mail.customer with everyone who can read the Customer, Contact and Mail records it creates or changes"), "{report}");
    let narrower = changes::parse_and_check(&shared.replace("    shares: [body, sender, customer]\n", "    shares: [body, sender, customer]\n").replace("phone: \"labelled(body, 'Phone', ", "phone: \"labelled(body, 'Phone', ")).unwrap();
    assert!(!changes::report(&db, &after, &narrower).to_string().contains("now shares"), "unchanged: nothing to say");
}

#[test]
fn a_create_says_what_goes_in_a_field_filled_with_the_person_creating_it() {
    let base = BASE.replace("      status: { type: enum, values: [LEAD, ACTIVE] }\n", "      status: { type: enum, values: [LEAD, ACTIVE] }\n      created_by: { type: user, default: current_user, write: [sales] }\n");
    let auto = |data: &str| format!("{}\nautomations:\n{}", base, on_mail(&format!("create: {{ entity: Customer, data: {{ name: \"'Kappa Ltd'\"{} }} }}", data)));
    let e = changes::parse_and_check(&auto("")).unwrap_err().join("\n");
    assert!(e.contains("Customer.created_by is filled with the person creating the record, and an automation is not a person; set it in `data`"), "{e}");
    assert!(changes::parse_and_check(&auto(", created_by: \"null\"")).is_ok());
    assert!(changes::parse_and_check(&auto(", created_by: \"'sam'\"")).is_ok(), "a value is accepted too");
    // it runs: left empty, although the role may not write the field
    let (db, contract) = open(&auto(", created_by: \"null\""));
    let app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    post(&app, "Mail", json!({"subject": "Kappa Ltd"}));
    run(&app);
    assert_eq!(runs(&app)[0]["status"], "done", "{:?}", runs(&app));
    let made: Value = app.db.query_row("SELECT data FROM Customer", params![], |r| r.get::<_, String>(0)).map(|d| serde_json::from_str(&d).unwrap()).unwrap();
    assert_eq!((made["name"].as_str(), made.get("created_by").cloned().unwrap_or(Value::Null)), (Some("Kappa Ltd"), Value::Null));
    // on an update the field is still never the automation's to write
    let upd = format!("{}\nautomations:\n{}", base, "  a:\n    run_as: filer\n    when: { entity: Customer, created: true }\n    do:\n      - update: { set: { created_by: \"null\" } }\n");
    assert!(changes::parse_and_check(&upd).unwrap_err().join("\n").contains("names a person"));
}

// ---- named values (`let`)

#[test]
fn let_names_values_once_for_the_if_and_every_step() {
    // a lookup in `let` counts once, however often its name is read
    let uses: Vec<String> = (0..=MAX_FINDS).map(|_| "hits_now".to_string()).collect();
    let app = app(&format!(
        r#"
  named:
    run_as: filer
    when: {{ entity: Mail, created: true }}
    let:
      address: "lower(trim(sender))"
      known: "find(Contact, email, address).customer"
      hits_now: "count(Contact, email, address)"
    if: "known != null"
    do:
      - update: {{ set: {{ customer: "known", note: "'from ' + address" }} }}
      - if: "hits_now == 1"
        update: {{ set: {{ hits: "{}" }} }}
"#,
        uses.join(" + ")
    ));
    let w = world(&app);
    let m = post(&app, "Mail", json!({"sender": "  ANA@acme.example", "subject": "x"}));
    run(&app);
    let mail = get(&app, "Mail", &m);
    assert_eq!((mail["customer"].as_str(), mail["note"].as_str(), mail["hits"].as_i64()), (Some(w.acme.as_str()), Some("from ana@acme.example"), Some(MAX_FINDS as i64 + 1)));
    // each run is found by its record: two runs started in the same millisecond may list in either order
    let run_of = |id: &str| runs(&app).into_iter().find(|r| r["record_id"] == id).expect("a run for the mail");
    assert_eq!(run_of(&m)["status"], "done");
    // its `if` on a named value: not true, skipped
    let other = post(&app, "Mail", json!({"sender": "nobody@x.example"}));
    run(&app);
    assert_eq!(run_of(&other)["status"], "skipped");
}

#[test]
fn the_contract_checks_named_values() {
    let auto = |lets: &str, step: &str| format!("  a:\n    run_as: filer\n    when: {{ entity: Mail, created: true }}\n    let: {}\n    do:\n      - {}\n", lets, step);
    let note = "update: { set: { note: \"x\" } }";
    assert_eq!(errors(&auto("{ y: \"subject\", x: \"y + '!'\" }", note)), "", "a later name may use an earlier one");
    let cases = [
        (auto("{ x: \"y\", y: \"subject\" }", note), "automations.a.let.x: `y` is not a field of Mail"),
        (auto("{ subject: \"'a'\" }", note), "`subject` is a field of Mail; a named value may not hide it"),
        (auto("{ today: \"'a'\" }", note), "`today` is a word of the language"),
        (auto("{ X: \"'a'\" }", note), "a name in lower-case letters"),
        (auto("{ x: \"'a'\" }", "create: { entity: Customer, as: x, data: { name: \"x\" } }"), "`x` names a record a step makes"),
        (auto("[x]", note), "automations.a.let: a map of name: expression"),
        (auto("{ x: \"find(Contact, phone, sender)\" }", note), "Contact.phone has no index"),
    ];
    for (yaml, want) in cases {
        let got = errors(&yaml);
        assert!(got.contains(want), "{}\nwanted: {}\ngot: {}", yaml, want, got);
    }
    // a named value counts as the fields it was worked out from
    let leak = auto("{ who: \"labelled(body, 'Name', ['Name'])\" }", "create: { entity: Customer, data: { name: \"who\" } }");
    let e = errors(&leak);
    assert!(e.contains("`body` of Mail is not visible to everyone who can read Customer.name"), "{e}");
    assert_eq!(errors(&leak.replace("    do:\n", "    shares: [body]\n    do:\n")), "", "shared on purpose");
    // and the change report names them
    let (db, before) = open(&with(""));
    let after = changes::parse_and_check(&with(&auto("{ y: \"subject\", x: \"y + '!'\" }", note))).unwrap();
    assert!(changes::report(&db, &before, &after).to_string().contains("a works out named values first: y and x"));
}
