//! Approvals end to end through the record path, on a real SQLite database:
//! roles on a move, `user` in guards, and `set` on a move.
use crate::backends;
use keelson_core::auth::{Actor, Scope};
use keelson_core::db::Db;
use keelson_core::{changes, handle, params, users};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
roles:
  staff:    { title: Staff }
  manager:  { title: Sales manager, inherits: [staff] }
  director: { title: Director, inherits: [manager] }
entities:
  PurchaseRequest:
    fields:
      title: { type: text, required: true }
      amount: { type: money, required: true }
      requested_by: { type: user, default: current_user }
      approved_by: { type: user, write: [director] }
      approved_on: { type: date }
      status: { type: enum, values: [Draft, Submitted, Approved, Rejected], default: Draft }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Submitted, Approved, Rejected]
      terminal: [Approved, Rejected]
      transitions:
        - { name: submit, from: [Draft], to: Submitted }
        - name: approve
          from: [Submitted]
          to: Approved
          roles: [manager]
          guard: "requested_by != user.name"
          message: "You cannot approve your own request"
          set: { approved_by: current_user, approved_on: today }
        - name: reject
          from: [Submitted]
          to: Rejected
          roles: [manager]
          guard: "amount <= 10000 || 'director' in user.roles"
          message: "Above RM10,000 only a director may reject"
"#;

fn setup() -> (Db, Value) {
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(CONTRACT).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    users::ensure(&db).unwrap();
    for name in ["sam", "siti", "mei", "dan", "root"] {
        // no password hashing here: these accounts only need to exist
        db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, 'use', '', '', 1, '')", params![name]).unwrap();
    }
    (db, c)
}

fn who(name: &str, roles: &[&str]) -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some(name.into()), name: name.into(), scope: Scope::Use, roles: roles.iter().map(ToString::to_string).collect(), all_data: false, key: false }
}

fn admin() -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some("root".into()), name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

const PR: &str = "/api/v1/records/PurchaseRequest";

/// A submitted request made by `by`.
fn submitted(db: &Db, c: &Value, by: &Actor, amount: i64) -> String {
    let (_, r) = handle(db, c, by, "POST", PR, &json!({"title": "Laptops", "amount": amount}).to_string()).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    handle(db, c, by, "PATCH", &format!("{}/{}", PR, id), r#"{"status": "Submitted"}"#).unwrap();
    id
}

fn patch(db: &Db, c: &Value, actor: &Actor, id: &str, body: Value) -> Result<Value, (u16, String, String)> {
    handle(db, c, actor, "PATCH", &format!("{}/{}", PR, id), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}

#[test]
fn only_the_listed_roles_may_make_a_move() {
    let (db, c) = setup();
    let sam = who("sam", &["staff"]);
    let id = submitted(&db, &c, &sam, 500);
    let e = patch(&db, &c, &who("siti", &["staff"]), &id, json!({"status": "Approved"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str(), e.2.as_str()), (403, "not_allowed", "Only Sales manager may approve"));
    let e = patch(&db, &c, &who("fin", &[]), &id, json!({"status": "Approved"})).unwrap_err();
    assert_eq!(e.0, 403);
    // a move without roles stays open
    let id2 = submitted(&db, &c, &who("siti", &["staff"]), 1);
    assert_eq!(patch(&db, &c, &who("dan", &["director"]), &id2, json!({"status": "Approved"})).unwrap()["status"], "Approved", "director inherits manager");
    assert_eq!(patch(&db, &c, &who("mei", &["manager"]), &id, json!({"status": "Approved"})).unwrap()["status"], "Approved");
}

#[test]
fn admins_bypass_roles_but_not_guards() {
    let (db, c) = setup();
    let id = submitted(&db, &c, &who("sam", &["staff"]), 50_000);
    let e = patch(&db, &c, &admin(), &id, json!({"status": "Rejected"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "guard_failed"), "the amount limit is a business rule: it applies to admins");
    let r = patch(&db, &c, &admin(), &id, json!({"status": "Approved"})).unwrap();
    assert_eq!((r["status"].as_str(), r["approved_by"].as_str()), (Some("Approved"), Some("root")));
    let own = submitted(&db, &c, &admin(), 5);
    assert_eq!(patch(&db, &c, &admin(), &own, json!({"status": "Approved"})).unwrap_err().1, "guard_failed", "not even an admin approves their own");
}

#[test]
fn guards_see_the_user_name_and_roles() {
    let (db, c) = setup();
    let mei = who("mei", &["manager"]);
    let own = submitted(&db, &c, &mei, 100);
    let e = patch(&db, &c, &mei, &own, json!({"status": "Approved"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str(), e.2.as_str()), (422, "guard_failed", "You cannot approve your own request"));
    let big = submitted(&db, &c, &who("sam", &["staff"]), 20_000);
    assert_eq!(patch(&db, &c, &mei, &big, json!({"status": "Rejected"})).unwrap_err().2, "Above RM10,000 only a director may reject");
    assert_eq!(patch(&db, &c, &who("dan", &["director"]), &big, json!({"status": "Rejected"})).unwrap()["status"], "Rejected", "'director' in user.roles");
}

#[test]
fn a_move_fills_its_set_fields_over_the_client_and_without_write_permission() {
    let (db, c) = setup();
    let mei = who("mei", &["manager"]);
    let id = submitted(&db, &c, &who("sam", &["staff"]), 100);
    // mei may not write approved_by (directors only), and the client's values are replaced
    let r = patch(&db, &c, &mei, &id, json!({"status": "Approved", "approved_by": "sam", "approved_on": "1999-01-01"})).unwrap();
    assert_eq!(r["approved_by"], "mei");
    assert_eq!(r["approved_on"].as_str(), Some(&keelson_core::now()[..10]));
    // but outside the move, the field-level rule still holds
    let id2 = submitted(&db, &c, &who("sam", &["staff"]), 100);
    let e = patch(&db, &c, &mei, &id2, json!({"approved_by": "mei"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (403, "field_not_allowed"));
    let e = patch(&db, &c, &mei, &id2, json!({"status": "Rejected", "approved_by": "mei"})).unwrap_err();
    assert_eq!(e.1, "field_not_allowed", "a move that does not set the field does not open it");
}

#[test]
fn an_api_key_carries_roles_but_cannot_fill_current_user() {
    let (db, c) = setup();
    let id = submitted(&db, &c, &who("sam", &["staff"]), 100);
    let key = Actor { via: keelson_core::auth::Via::Api, client: Some("erp-sync".into()), owner: None, name: "erp-sync".into(), scope: Scope::Use, roles: vec!["manager".into()], all_data: false, key: true };
    let e = patch(&db, &c, &key, &id, json!({"status": "Approved"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invalid_user"), "{}", e.2);
    assert!(e.2.contains("not an API key"), "{}", e.2);
    // its roles do count: reject has no `set`
    assert_eq!(patch(&db, &c, &key, &id, json!({"status": "Rejected"})).unwrap()["status"], "Rejected");
    let staff_key = Actor { roles: vec!["staff".into()], ..key };
    let id2 = submitted(&db, &c, &who("sam", &["staff"]), 100);
    assert_eq!(patch(&db, &c, &staff_key, &id2, json!({"status": "Rejected"})).unwrap_err().0, 403);
}

#[test]
fn the_contract_is_checked() {
    let bad = |from: &str, to: &str| {
        let errs = changes::parse_and_check(&CONTRACT.replacen(from, to, 1)).err().unwrap_or_default().join("\n");
        assert!(!errs.is_empty(), "accepted: {} -> {}", from, to);
        errs
    };
    assert!(bad("roles: [manager]", "roles: [boss]").contains("`boss` is not a role"));
    assert!(bad("approved_by: current_user", "approver: current_user").contains("`approver` is not a field"));
    assert!(bad("approved_on: today", "approved_on: current_user").contains("needs a `user` field"));
    assert!(bad("approved_on: today", "approved_on: tomorrow").contains("`tomorrow` is not a value"));
    assert!(bad("requested_by != user.name", "requested_by != user.email").contains("`user.email` is not known"));
    assert!(bad("requested_by != user.name", "requestd_by != user.name").contains("`requestd_by` is not a field"));
    // `user` belongs to guards, not to invariants or computed fields
    let inv = CONTRACT.replacen("    lifecycle:\n", "    invariants:\n      - { id: x, expr: \"requested_by != user.name\" }\n    lifecycle:\n", 1);
    assert!(changes::parse_and_check(&inv).err().unwrap_or_default().join("\n").contains("`user` is not a field"));
}

#[test]
fn what_a_move_filled_cannot_be_rewritten_afterwards() {
    let (db, c) = setup();
    let sam = who("sam", &["staff"]);
    let id = submitted(&db, &c, &sam, 100);
    let r = patch(&db, &c, &who("mei", &["manager"]), &id, json!({"status": "Approved"})).unwrap();
    // the requester may still edit the record, but not the approval date it was given
    let e = patch(&db, &c, &sam, &id, json!({"approved_on": "2001-01-01"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (403, "not_allowed"), "{}", e.2);
    assert!(e.2.contains("filled in by approve"), "{}", e.2);
    // nor may a director who holds `write` on approved_by
    let e = patch(&db, &c, &who("dan", &["director"]), &id, json!({"approved_by": "dan"})).unwrap_err();
    assert_eq!(e.1, "not_allowed", "{}", e.2);
    // sending the value it already has is fine (a form sends every field)
    let same = patch(&db, &c, &sam, &id, json!({"approved_on": r["approved_on"], "title": "Laptop stand"})).unwrap();
    assert_eq!(same["title"], "Laptop stand");
    // and it cannot be filled in early, before the move
    let id2 = submitted(&db, &c, &sam, 100);
    assert_eq!(patch(&db, &c, &sam, &id2, json!({"approved_on": "2001-01-01"})).unwrap_err().1, "not_allowed");
}

#[test]
fn a_key_named_like_a_person_is_still_a_key() {
    let (db, c) = setup();
    let id = submitted(&db, &c, &who("sam", &["staff"]), 100);
    let key = Actor { via: keelson_core::auth::Via::Api, client: Some("mei".into()), owner: None, name: "mei".into(), scope: Scope::Use, roles: vec!["manager".into()], all_data: false, key: true };
    let e = patch(&db, &c, &key, &id, json!({"status": "Approved"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invalid_user"), "{}", e.2);
}

// ---- `set` from the record's own values

const OWN: &str = r#"
roles:
  clerk:   { title: Clerk }
  manager: { title: Manager, inherits: [clerk] }
entities:
  Quote:
    fields:
      customer: { type: text, required: true }
      tax_rate: { type: number, default: 8 }
      issued_subtotal: { type: money }
      issued_total: { type: money }
      issued_rate: { type: number }
      left_from: { type: text }
      status: { type: enum, values: [Draft, Issued, Done], default: Draft }
    computed:
      subtotal: { type: money, rollup: { entity: Line, via: quote, op: sum, field: amount } }
      total: { type: money, expr: "round(subtotal * (1 + tax_rate / 100), 2)" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued, Done]
      transitions:
        - name: issue
          from: [Draft]
          to: Issued
          set: { issued_subtotal: subtotal, issued_total: total, issued_rate: tax_rate, left_from: status }
        - { name: finish, from: [Issued], to: Done }
  Line:
    fields:
      quote: { type: ref, entity: Quote, required: true, part_of: true }
      amount: { type: money, required: true }
"#;

fn own_setup(yaml: &str) -> (Db, Value) {
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(yaml).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    (db, c)
}

fn rec(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Value {
    handle(db, c, &admin(), method, &format!("/api/v1/records/{}", path), &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e)).1
}

#[test]
fn a_move_copies_the_records_own_values_as_they_are_before_it() {
    let (db, c) = own_setup(OWN);
    let q = rec(&db, &c, "POST", "Quote", json!({"customer": "Acme"}));
    let qid = q["id"].as_str().unwrap().to_string();
    let line = rec(&db, &c, "POST", "Line", json!({"quote": qid, "amount": 100}));
    rec(&db, &c, "POST", "Line", json!({"quote": qid, "amount": 50}));
    // the rate changed in the same save counts; the stage is the one it leaves
    let got = rec(&db, &c, "PATCH", &format!("Quote/{}", qid), json!({"status": "Issued", "tax_rate": 10}));
    assert_eq!(got["issued_subtotal"].as_f64(), Some(150.0), "a rollup");
    assert_eq!(got["issued_total"].as_f64(), Some(165.0), "a computed value over the rollup and this save's rate");
    assert_eq!(got["issued_rate"].as_f64(), Some(10.0), "a stored field");
    assert_eq!(got["left_from"], "Draft", "the stage before the move");
    // a copy: later changes to the lines do not alter it
    rec(&db, &c, "PATCH", &format!("Line/{}", line["id"].as_str().unwrap()), json!({"amount": 1000}));
    let now = rec(&db, &c, "GET", &format!("Quote/{}", qid), json!({}));
    assert_eq!((now["total"].as_f64(), now["issued_total"].as_f64()), (Some(1155.0), Some(165.0)));
    // and nobody can rewrite it
    let e = handle(&db, &c, &admin(), "PATCH", &format!("/api/v1/records/Quote/{}", qid), &json!({"issued_total": 1}).to_string()).unwrap_err();
    assert_eq!(e.1, "not_allowed", "{}", e.2);
}

#[test]
fn lines_added_in_the_same_batch_are_in_the_copied_total() {
    let (db, c) = own_setup(OWN);
    let ops = json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/Quote", "body": {"customer": "Acme", "tax_rate": 0}, "ref": "q"},
        {"method": "POST", "path": "/api/v1/records/Line", "body": {"quote": "$q.id", "amount": 40}},
        {"method": "POST", "path": "/api/v1/records/Line", "body": {"quote": "$q.id", "amount": 2}},
        {"method": "PATCH", "path": "/api/v1/records/Quote/$q.id", "body": {"status": "Issued"}},
    ]});
    let (s, r) = keelson_core::parts::batch(&db, &c, &admin(), &ops.to_string()).unwrap();
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["results"][3]["body"]["issued_total"].as_f64(), Some(42.0), "{r}");
}

#[test]
fn copying_an_own_value_is_checked_in_the_contract() {
    let bad = |from: &str, to: &str| {
        assert!(OWN.contains(from), "{from}");
        changes::parse_and_check(&OWN.replace(from, to)).unwrap_err().join("\n")
    };
    // a value the field cannot hold
    let e = bad("left_from: { type: text }", "left_from: { type: date }");
    assert!(e.contains("Quote.lifecycle.issue.set.left_from: `status` is a `enum`, which `left_from` (a `date` field) cannot hold"), "{e}");
    // a computed value with no type
    let e = bad("total: { type: money, expr:", "total: { expr:");
    assert!(e.contains("`total` is a computed field with no `type`"), "{e}");
    // itself
    assert!(bad("issued_rate: tax_rate", "issued_rate: issued_rate").contains("a field cannot be set from itself"));
    // a name that is no field, no keyword and no link
    assert!(bad("issued_rate: tax_rate", "issued_rate: rate").contains("`rate` is not a value a move can set"));
    // a hidden source: by its `read` list, through a computed value worked out
    // from it, or a total over lines some role cannot all read
    let leak = "is not visible to everyone who can read";
    let e = bad("tax_rate: { type: number, default: 8 }", "tax_rate: { type: number, default: 8, read: [manager] }");
    assert!(e.contains(&format!("set.issued_rate: `tax_rate` {} `issued_rate`", leak)), "{e}");
    assert!(e.contains(&format!("set.issued_total: `total` {}", leak)), "{e}");
    let e = bad(
        "      amount: { type: money, required: true }\n",
        "      amount: { type: money, required: true }\n    access:\n      - { roles: [manager], allow: [all] }\n      - { roles: [clerk], allow: [read], where: \"amount < 100\" }\n",
    );
    assert!(e.contains(&format!("set.issued_subtotal: `subtotal` {}", leak)), "{e}");
    // giving the copies the same `read` list is fine
    let ok = OWN
        .replace("tax_rate: { type: number, default: 8 }", "tax_rate: { type: number, default: 8, read: [manager] }")
        .replace("issued_total: { type: money }", "issued_total: { type: money, read: [manager] }")
        .replace("issued_rate: { type: number }", "issued_rate: { type: number, read: [manager] }");
    changes::parse_and_check(&ok).unwrap_or_else(|e| panic!("{:?}", e));
}
