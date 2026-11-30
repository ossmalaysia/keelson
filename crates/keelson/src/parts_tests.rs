//! Header and lines kept together, end to end on a real SQLite database:
//! a parent's rules re-checked when one of its parts changes, parts of a
//! locked record refused, and batches that save several records at once.
use crate::backends;
use keelson_core::auth::{Actor, Scope};
use keelson_core::db::Db;
use keelson_core::{changes, handle, params, parts};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { name: sales, timezone: "+08:00" }
roles:
  sales:   { title: Sales }
  viewer:  { title: Viewer }
entities:
  Quotation:
    fields:
      number: { type: text, numbering: { pattern: "Q-{yyyy}-{seq:4}" } }
      title: { type: text, required: true }
      approved_amount: { type: money, default: 1000 }
      cap: { type: money, default: 100000, read: [sales] }
      status: { type: enum, values: [Draft, Sent, Accepted], default: Draft }
    access:
      - { roles: [sales], allow: [all] }
      - { roles: [viewer], allow: [read] }
    computed:
      total: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: line_total } }
      line_count: { type: number, rollup: { entity: QuotationLine, via: quotation, op: count } }
    invariants:
      - { id: has_lines, expr: "line_count > 0", message: "A quotation needs at least one line" }
      - { id: within_approval, expr: "total <= approved_amount", message: "The total is more than the approved amount" }
      - { id: within_cap, expr: "total <= cap", message: "Over the secret cap" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Sent, Accepted]
      terminal: [Accepted]
      lock_terminal: true
      transitions:
        - { name: send, from: [Draft], to: Sent }
        - { name: accept, from: [Sent], to: Accepted }
  QuotationLine:
    fields:
      quotation: { type: ref, entity: Quotation, required: true, part_of: true }
      description: { type: text }
      quantity: { type: number, required: true }
      unit_price: { type: money, required: true }
    access:
      - { roles: [sales], allow: [all] }
      - { roles: [viewer], allow: [read, update] }
    computed:
      line_total: { type: money, expr: "quantity * unit_price" }
    invariants:
      - { id: positive, expr: "quantity > 0", message: "Quantity must be more than zero" }
  Note:
    fields:
      quotation: { type: ref, entity: Quotation }
      text: { type: text }
"#;

fn setup() -> (Db, Value) {
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(CONTRACT).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 }));
    (db, c)
}

fn root() -> Actor {
    Actor { name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

fn who(name: &str, roles: &[&str]) -> Actor {
    Actor { name: name.into(), scope: Scope::Use, roles: roles.iter().map(ToString::to_string).collect(), all_data: false, key: false }
}

type Res = Result<Value, (u16, String, String)>;
fn call_as(db: &Db, c: &Value, a: &Actor, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, a, method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn call(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Res {
    call_as(db, c, &root(), method, path, body)
}
fn batch_as(db: &Db, c: &Value, a: &Actor, ops: Value) -> (u16, Value) {
    parts::batch(db, c, a, &json!({"operations": ops}).to_string()).unwrap_or_else(|e| (e.0, json!({"error": {"code": e.1, "message": e.2}})))
}
fn batch(db: &Db, c: &Value, ops: Value) -> (u16, Value) {
    batch_as(db, c, &root(), ops)
}
fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}
fn count(db: &Db, table: &str) -> i64 {
    db.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", table), params![], |r| r.get(0)).unwrap()
}

/// A quotation with one line of 2 x 100, made in one batch (it cannot exist without a line).
fn quotation(db: &Db, c: &Value) -> (String, String) {
    let (s, r) = batch(db, c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "Laptops"}, "ref": "q"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 2, "unit_price": 100}, "ref": "l"},
    ]));
    assert_eq!(s, 200, "{r}");
    (id(&r["results"][0]["body"]), id(&r["results"][1]["body"]))
}

#[test]
fn a_line_change_that_breaks_a_rule_of_its_quotation_is_refused() {
    let (db, c) = setup();
    let (q, line) = quotation(&db, &c);
    // create: 200 + 900 > 1000
    let e = call(&db, &c, "POST", "records/QuotationLine", json!({"quotation": q, "quantity": 1, "unit_price": 900})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invariant_failed"));
    assert!(e.2.contains("rule of its Quotation: The total is more than the approved amount"), "{}", e.2);
    assert_eq!(count(&db, "QuotationLine"), 1, "nothing stored");
    // within the approval it is fine
    let l2 = call(&db, &c, "POST", "records/QuotationLine", json!({"quotation": q, "quantity": 1, "unit_price": 500})).unwrap();
    // update: 2 x 300 + 500 > 1000
    let e = call(&db, &c, "PATCH", &format!("records/QuotationLine/{}", line), json!({"unit_price": 300})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invariant_failed"), "{}", e.2);
    let l = call(&db, &c, "GET", &format!("records/QuotationLine/{}", line), json!({})).unwrap();
    assert_eq!(l["unit_price"].as_f64(), Some(100.0), "the line kept its price");
    // delete: the last-but-one line may go, the last may not
    call(&db, &c, "DELETE", &format!("records/QuotationLine/{}", id(&l2)), json!({})).unwrap();
    let e = call(&db, &c, "DELETE", &format!("records/QuotationLine/{}", line), json!({})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invariant_failed"));
    assert!(e.2.contains("A quotation needs at least one line"), "{}", e.2);
    assert_eq!(count(&db, "QuotationLine"), 1);
    // a ref without part_of is only a link: its parent's rules are not re-checked
    call(&db, &c, "POST", "records/Note", json!({"quotation": q, "text": "call back"})).unwrap();
}

#[test]
fn moving_a_line_checks_both_quotations() {
    let (db, c) = setup();
    let (a, la) = quotation(&db, &c);
    let (b, lb) = quotation(&db, &c);
    // moving a's only line away would leave a with none
    let e = call(&db, &c, "PATCH", &format!("records/QuotationLine/{}", la), json!({"quotation": b})).unwrap_err();
    assert!(e.2.contains("at least one line"), "the quotation it leaves: {}", e.2);
    // give a a second line; moving a big line into b breaks b's (lower) approval
    call(&db, &c, "PATCH", &format!("records/Quotation/{}", b), json!({"approved_amount": 900})).unwrap();
    let big = call(&db, &c, "POST", "records/QuotationLine", json!({"quotation": a, "quantity": 1, "unit_price": 750})).unwrap();
    let e = call(&db, &c, "PATCH", &format!("records/QuotationLine/{}", id(&big)), json!({"quotation": b})).unwrap_err();
    assert!(e.2.contains("approved amount"), "the quotation it joins: {}", e.2);
    // a small one moves
    call(&db, &c, "PATCH", &format!("records/QuotationLine/{}", la), json!({"quotation": b, "unit_price": 50})).unwrap();
    let qb = call(&db, &c, "GET", &format!("records/Quotation/{}", b), json!({})).unwrap();
    assert_eq!(qb["line_count"], 2);
    let _ = lb;
}

#[test]
fn the_lines_of_a_locked_quotation_cannot_change() {
    let (db, c) = setup();
    let (q, line) = quotation(&db, &c);
    call(&db, &c, "PATCH", &format!("records/Quotation/{}", q), json!({"status": "Sent"})).unwrap();
    call(&db, &c, "PATCH", &format!("records/Quotation/{}", q), json!({"status": "Accepted"})).unwrap();
    let locked = |e: (u16, String, String)| {
        assert_eq!((e.0, e.1.as_str()), (409, "record_locked"), "{}", e.2);
        assert_eq!(e.2, "this Quotation is Accepted and its QuotationLine records can no longer be changed");
    };
    locked(call(&db, &c, "POST", "records/QuotationLine", json!({"quotation": q, "quantity": 1, "unit_price": 1})).unwrap_err());
    locked(call(&db, &c, "PATCH", &format!("records/QuotationLine/{}", line), json!({"quantity": 3})).unwrap_err());
    locked(call(&db, &c, "DELETE", &format!("records/QuotationLine/{}", line), json!({})).unwrap_err());
    // nor moved out to another quotation
    let (other, _) = quotation(&db, &c);
    locked(call(&db, &c, "PATCH", &format!("records/QuotationLine/{}", line), json!({"quotation": other})).unwrap_err());
    // the quotation itself still refuses to be deleted while lines refer to it
    let e = call(&db, &c, "DELETE", &format!("records/Quotation/{}", other), json!({})).unwrap_err();
    assert_eq!(e.1, "in_use");
}

#[test]
fn a_rule_reading_a_hidden_value_is_not_named() {
    let (db, c) = setup();
    let (q, line) = quotation(&db, &c);
    call(&db, &c, "PATCH", &format!("records/Quotation/{}", q), json!({"cap": 300, "approved_amount": 100000})).unwrap();
    // a viewer may update lines but cannot see `cap`
    let e = call_as(&db, &c, &who("vic", &["viewer"]), "PATCH", &format!("records/QuotationLine/{}", line), json!({"quantity": 5})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invariant_failed"));
    assert_eq!(e.2, "this change to the QuotationLine would break a rule of the Quotation it belongs to");
    // sales can see it, so they get the rule's message
    let e = call_as(&db, &c, &who("sam", &["sales"]), "PATCH", &format!("records/QuotationLine/{}", line), json!({"quantity": 5})).unwrap_err();
    assert!(e.2.ends_with("Over the secret cap"), "{}", e.2);
}

#[test]
fn a_batch_creates_a_quotation_with_its_lines() {
    let (db, c) = setup();
    // the header alone breaks `line_count > 0`
    let e = call(&db, &c, "POST", "records/Quotation", json!({"title": "Bare"})).unwrap_err();
    assert!(e.2.contains("at least one line"));
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "Desks"}, "ref": "q"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "description": "$q.number", "quantity": 1, "unit_price": 300}},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 2, "unit_price": 100}, "ref": "l2"},
        {"method": "PATCH", "path": "/api/v1/records/QuotationLine/$l2.id", "body": {"quantity": 3}},
    ]));
    assert_eq!(s, 200, "{r}");
    let q = &r["results"][0]["body"];
    assert_eq!(r["results"][0]["status"], 201);
    assert_eq!(r["results"][1]["body"]["quotation"], q["id"], "$q.id was replaced");
    assert_eq!(r["results"][1]["body"]["description"], "Q-2026-0001", "any field of the result");
    assert_eq!(r["results"][3]["body"]["quantity"], 3, "a path segment can refer too");
    let got = call(&db, &c, "GET", &format!("records/Quotation/{}", id(q)), json!({})).unwrap();
    assert_eq!((got["line_count"].as_i64(), got["total"].as_f64()), (Some(2), Some(600.0)));
}

#[test]
fn a_failing_operation_undoes_the_whole_batch() {
    let (db, c) = setup();
    let audit_before = count(&db, "_audit");
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "Chairs"}, "ref": "q"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 1, "unit_price": 10}},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 1}},
    ]));
    assert_eq!(s, 422, "{r}");
    assert_eq!(r["error"]["operation"], 2);
    assert_eq!(r["error"]["field"], "unit_price");
    assert_eq!((count(&db, "Quotation"), count(&db, "QuotationLine"), count(&db, "_audit")), (0, 0, audit_before), "nothing stored");
    // the number the failed batch drew is given again
    let (_, ok) = quotation(&db, &c);
    let _ = ok;
    let q = call(&db, &c, "GET", "records/Quotation", json!({})).unwrap();
    assert_eq!(q["items"][0]["number"], "Q-2026-0001", "no number was used up");
    // a rule that fails only at the end names the operation that last wrote the record
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "Tables"}, "ref": "q"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 1, "unit_price": 5000}},
    ]));
    assert_eq!((s, r["error"]["code"].as_str(), r["error"]["operation"].as_i64()), (422, Some("invariant_failed"), Some(1)), "{r}");
    assert_eq!(count(&db, "Quotation"), 1);
    // an unknown reference fails before anything is stored
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$nope.id", "quantity": 1, "unit_price": 1}},
    ]));
    assert_eq!((s, r["error"]["operation"].as_i64()), (400, Some(0)), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("no earlier operation"));
}

#[test]
fn a_batch_runs_as_the_caller() {
    let (db, c) = setup();
    let (q, _) = quotation(&db, &c);
    // a viewer may update lines but not create them
    let (s, r) = batch_as(&db, &c, &who("vic", &["viewer"]), json!([
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": q, "quantity": 1, "unit_price": 1}},
    ]));
    assert_eq!((s, r["error"]["code"].as_str()), (403, Some("not_allowed")), "{r}");
    assert_eq!(count(&db, "QuotationLine"), 1);
}

#[test]
fn batches_are_capped_and_only_write_records() {
    let (db, c) = setup();
    let ops: Vec<Value> = (0..201).map(|_| json!({"method": "POST", "path": "/api/v1/records/Note", "body": {}})).collect();
    let (s, r) = batch(&db, &c, json!(ops));
    assert_eq!((s, r["error"]["code"].as_str()), (413, Some("batch_too_large")), "{r}");
    for (op, why) in [
        (json!({"method": "POST", "path": "/api/v1/users", "body": {}}), "only record writes"),
        (json!({"method": "GET", "path": "/api/v1/records/Note"}), "POST, PATCH or DELETE"),
        (json!({"method": "POST", "path": "/api/v1/records/Note?x=1", "body": {}}), "only record writes"),
        (json!({"method": "POST", "path": "/api/v1/records/Note", "body": [1]}), "must be an object"),
    ] {
        let (s, r) = batch(&db, &c, json!([{"method": "POST", "path": "/api/v1/records/Note", "body": {}}, op]));
        assert_eq!((s, r["error"]["operation"].as_i64()), (400, Some(1)), "{r}");
        assert!(r["error"]["message"].as_str().unwrap().contains(why), "{r}");
    }
    assert_eq!(count(&db, "Note"), 0, "a bad shape fails before anything runs");
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Note", "body": {}, "ref": "a"},
        {"method": "POST", "path": "/api/v1/records/Note", "body": {}, "ref": "a"},
    ]));
    assert!(s == 400 && r["error"]["message"].as_str().unwrap().contains("used twice"), "{r}");
}

#[test]
fn part_of_is_checked_in_the_contract() {
    let bad = CONTRACT.replace("description: { type: text }", "description: { type: text, part_of: true }");
    let errs = changes::parse_and_check(&bad).unwrap_err();
    assert!(errs.iter().any(|e| e.contains("QuotationLine.description: `part_of` is only for `ref` fields")), "{:?}", errs);
}
