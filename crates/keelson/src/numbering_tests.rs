//! Automatic document numbers end to end, on a real SQLite database.
use crate::backends;
use keelson_core::auth::{Actor, Scope};
use keelson_core::db::Db;
use keelson_core::{changes, handle, numbering};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { name: billing, timezone: "+08:00" }
entities:
  Quotation:
    fields:
      number: { type: text, label: Quotation number, numbering: { pattern: "Q-{yyyy}-{seq:4}" } }
      title: { type: text, required: true }
  Invoice:
    fields:
      number: { type: text, numbering: { pattern: "INV-{branch}-{yy}{mm}-{seq:3}", on: issue } }
      branch: { type: enum, values: [KL, PG], required: true }
      amount: { type: money, required: true }
      status: { type: enum, values: [Draft, Issued], default: Draft }
    invariants:
      - { id: positive, expr: "amount > 0", message: "Amount must be more than zero" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued]
      transitions:
        - { name: issue, from: [Draft], to: Issued }
"#;

fn setup() -> (Db, Value) {
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(CONTRACT).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 })); // 2026-11-30 04:00 at +08:00
    (db, c)
}

fn root() -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some("root".into()), name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

type Res = Result<Value, (u16, String, String)>;
fn call(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, &root(), method, &format!("/api/v1/records/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}

#[test]
fn numbers_are_given_in_order_on_create() {
    let (db, c) = setup();
    let a = call(&db, &c, "POST", "Quotation", json!({"title": "Laptops"})).unwrap();
    let b = call(&db, &c, "POST", "Quotation", json!({"title": "Chairs"})).unwrap();
    assert_eq!((a["number"].as_str(), b["number"].as_str()), (Some("Q-2026-0001"), Some("Q-2026-0002")));
    // a client cannot pick or change a number
    let e = call(&db, &c, "POST", "Quotation", json!({"title": "X", "number": "Q-2026-9999"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (403, "not_allowed"), "{}", e.2);
    let id = a["id"].as_str().unwrap();
    let e = call(&db, &c, "PATCH", &format!("Quotation/{}", id), json!({"number": "Q-2026-0042"})).unwrap_err();
    assert_eq!(e.1, "not_allowed");
    // sending it back unchanged (as a form does) is fine
    assert_eq!(call(&db, &c, "PATCH", &format!("Quotation/{}", id), json!({"number": "Q-2026-0001", "title": "Laptops x5"})).unwrap()["title"], "Laptops x5");
}

#[test]
fn a_number_comes_with_its_move_and_each_branch_counts_alone() {
    let (db, c) = setup();
    let kl = call(&db, &c, "POST", "Invoice", json!({"branch": "KL", "amount": 100})).unwrap();
    assert!(kl["number"].is_null(), "a draft has no number");
    let pg = call(&db, &c, "POST", "Invoice", json!({"branch": "PG", "amount": 50})).unwrap();
    let kl2 = call(&db, &c, "POST", "Invoice", json!({"branch": "KL", "amount": 70})).unwrap();
    let issue = |r: &Value| call(&db, &c, "PATCH", &format!("Invoice/{}", r["id"].as_str().unwrap()), json!({"status": "Issued"})).unwrap()["number"].clone();
    assert_eq!(issue(&kl2), "INV-KL-2611-001");
    assert_eq!(issue(&pg), "INV-PG-2611-001");
    assert_eq!(issue(&kl), "INV-KL-2611-002");
}

#[test]
fn a_refused_write_uses_no_number() {
    let (db, c) = setup();
    let a = call(&db, &c, "POST", "Invoice", json!({"branch": "KL", "amount": 100})).unwrap();
    let path = format!("Invoice/{}", a["id"].as_str().unwrap());
    let e = call(&db, &c, "PATCH", &path, json!({"status": "Issued", "amount": -5})).unwrap_err();
    assert_eq!(e.1, "invariant_failed");
    assert_eq!(call(&db, &c, "PATCH", &path, json!({"status": "Issued"})).unwrap()["number"], "INV-KL-2611-001");
}

#[test]
fn an_admin_sets_where_a_series_carries_on() {
    let (db, c) = setup();
    call(&db, &c, "POST", "Quotation", json!({"title": "A"})).unwrap();
    let body = |v: Value| v.as_object().unwrap().clone();
    let r = numbering::set_next(&db, &c, &root(), "Quotation", "number", &body(json!({"series": "Q-2026-{seq}", "next": 158}))).unwrap();
    assert_eq!(r["next"], 158);
    assert_eq!(call(&db, &c, "POST", "Quotation", json!({"title": "B"})).unwrap()["number"], "Q-2026-0158");
    let e = numbering::set_next(&db, &c, &root(), "Quotation", "number", &body(json!({"series": "Q-2026-{seq}", "next": 100}))).unwrap_err();
    assert_eq!((e.0, e.1), (409, "already_used"), "a number already given is never given again");
    assert_eq!(numbering::set_next(&db, &c, &root(), "Quotation", "title", &body(json!({"series": "x{seq}", "next": 1}))).unwrap_err().0, 404);
    let items = numbering::list(&db)["items"].clone();
    assert_eq!(items[0]["series"], "Q-2026-{seq}");
    assert_eq!(items[0]["last"], 158);
}

/// Parts from a computed field and from a map of a field's values.
const PARTS: &str = r#"
app: { name: billing, timezone: "+08:00" }
entities:
  Bill:
    fields:
      number: { type: text, numbering: { pattern: "{kind|map:INVOICE=I,CREDIT_NOTE=C,PROFORMA=P}-{yyyy}-{seq:4}", on: issue } }
      kind: { type: enum, values: [INVOICE, CREDIT_NOTE, PROFORMA], default: INVOICE }
      issued_on: { type: date }
      status: { type: enum, values: [Draft, Issued], default: Draft }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued]
      transitions:
        - { name: issue, from: [Draft], to: Issued, set: { issued_on: today } }
  Memo:
    fields:
      ref: { type: text, numbering: { pattern: "{month}{prefix}{seq:3}", on: file } }
      urgent: { type: bool, default: false }
      code: { type: text }
      filed_on: { type: date }
      status: { type: enum, values: [Open, Filed], default: Open }
    computed:
      prefix: { type: text, expr: "if(urgent, 'U', if(code == '', null, code))" }
      month: { type: text, expr: "upper(date(filed_on, 'MMM'))" }
    lifecycle:
      field: status
      initial: Open
      states: [Open, Filed]
      transitions:
        - { name: file, from: [Open], to: Filed, set: { filed_on: today } }
"#;

#[test]
fn a_part_can_be_mapped_or_computed() {
    let (db, c) = crate::test_support::open(PARTS); // today is 2026-11-30
    let post = |ent: &str, body: Value| call(&db, &c, "POST", ent, body).unwrap();
    let mv = |ent: &str, r: &Value, to: &str| call(&db, &c, "PATCH", &format!("{}/{}", ent, r["id"].as_str().unwrap()), json!({"status": to}));
    let inv = post("Bill", json!({}));
    let cn = post("Bill", json!({"kind": "CREDIT_NOTE"}));
    let inv2 = post("Bill", json!({"kind": "INVOICE"}));
    assert_eq!(mv("Bill", &cn, "Issued").unwrap()["number"], "C-2026-0001", "each letter is its own series");
    assert_eq!(mv("Bill", &inv, "Issued").unwrap()["number"], "I-2026-0001");
    assert_eq!(mv("Bill", &inv2, "Issued").unwrap()["number"], "I-2026-0002");
    // a computed part sees what the move filled in (`filed_on`), and the rules' other values
    let urgent = post("Memo", json!({"urgent": true}));
    assert_eq!(mv("Memo", &urgent, "Filed").unwrap()["ref"], "NOVU001");
    let coded = post("Memo", json!({"code": "HR"}));
    assert_eq!(mv("Memo", &coded, "Filed").unwrap()["ref"], "NOVHR001");
    // with no value the number would have a gap: refused, and no number is used
    let blank = post("Memo", json!({}));
    let e = mv("Memo", &blank, "Filed").unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "rule_error"), "{}", e.2);
    assert!(e.2.contains("`prefix` has no value"), "{}", e.2);
    let urgent2 = post("Memo", json!({"urgent": true}));
    assert_eq!(mv("Memo", &urgent2, "Filed").unwrap()["ref"], "NOVU002", "the refused write took no number");
}

#[test]
fn an_import_raises_series_with_mapped_and_computed_parts() {
    let (db, c) = crate::test_support::open(PARTS);
    let lines = [
        json!({"entity": "Bill", "id": "b1", "data": {"number": "C-2026-0040", "kind": "CREDIT_NOTE", "status": "Issued"}}),
        json!({"entity": "Bill", "id": "b2", "data": {"number": "I-2026-0007", "kind": "INVOICE", "status": "Issued"}}),
        // does not fit its own kind: no series is touched
        json!({"entity": "Bill", "id": "b3", "data": {"number": "P-2026-0900", "kind": "INVOICE", "status": "Issued"}}),
        json!({"entity": "Memo", "id": "m1", "data": {"ref": "NOVHR015", "code": "HR", "filed_on": "2026-11-02", "status": "Filed"}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    let read = |_: &str| -> Result<Vec<u8>, String> { Err("no files".into()) };
    let r = keelson_core::import::run(&db, &c, None, &read, &lines, &Default::default()).unwrap_or_else(|e| panic!("{e:?}"));
    let mut got: Vec<(String, i64)> = r.sequences.iter().map(|s| (s.2.clone(), s.3)).collect();
    got.sort();
    assert_eq!(got, vec![("C-2026-{seq}".to_string(), 40), ("I-2026-{seq}".to_string(), 7), ("NOVHR{seq}".to_string(), 15)]);
    let cn = call(&db, &c, "POST", "Bill", json!({"kind": "CREDIT_NOTE"})).unwrap();
    let issued = call(&db, &c, "PATCH", &format!("Bill/{}", cn["id"].as_str().unwrap()), json!({"status": "Issued"})).unwrap();
    assert_eq!(issued["number"], "C-2026-0041");
}

#[test]
fn a_number_already_held_is_skipped_and_huge_starts_are_refused() {
    let (db, c) = setup();
    let body = |v: Value| v.as_object().unwrap().clone();
    // pretend Q-2026-0002 is already held (e.g. carried over): the series steps past it
    call(&db, &c, "POST", "Quotation", json!({"title": "A"})).unwrap();
    db.execute("INSERT INTO \"Quotation\" (id, data, version) VALUES ('x', '{\"number\": \"Q-2026-0002\", \"title\": \"old\"}', 1)", keelson_core::params![]).unwrap();
    assert_eq!(call(&db, &c, "POST", "Quotation", json!({"title": "B"})).unwrap()["number"], "Q-2026-0003");
    let e = numbering::set_next(&db, &c, &root(), "Quotation", "number", &body(json!({"series": "Q-2026-{seq}", "next": 9_223_372_036_854_775_807i64}))).unwrap_err();
    assert_eq!(e.1, "invalid_next");
}
