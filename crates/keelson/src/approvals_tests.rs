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
    Actor { name: name.into(), scope: Scope::Use, roles: roles.iter().map(ToString::to_string).collect(), all_data: false, key: false }
}

fn admin() -> Actor {
    Actor { name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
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
    let key = Actor { name: "erp-sync".into(), scope: Scope::Use, roles: vec!["manager".into()], all_data: false, key: true };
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
    let key = Actor { name: "mei".into(), scope: Scope::Use, roles: vec!["manager".into()], all_data: false, key: true };
    let e = patch(&db, &c, &key, &id, json!({"status": "Approved"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invalid_user"), "{}", e.2);
}
