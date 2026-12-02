//! Header and lines kept together, end to end on a real SQLite database:
//! a parent's rules re-checked when one of its parts changes, parts of a
//! locked record refused, and batches that save several records at once.
use crate::test_support::{self, root, who};
use keelson_core::auth::Actor;
use keelson_core::db::Db;
use keelson_core::{changes, handle, params, parts};
use serde_json::{json, Value};

const CONTRACT: &str = include_str!("parts_contract.yaml");

fn setup() -> (Db, Value) {
    test_support::open(CONTRACT)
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

#[test]
fn a_batch_cannot_probe_a_hidden_rule_by_the_order_of_failures() {
    let (db, c) = setup();
    let (q, line) = quotation(&db, &c);
    call(&db, &c, "PATCH", &format!("records/Quotation/{}", q), json!({"approved_amount": 1_000_000_000})).unwrap();
    let l2 = id(&call(&db, &c, "POST", "records/QuotationLine", json!({"quotation": q, "quantity": 1, "unit_price": 10})).unwrap());
    let vic = who("vic", &["viewer"]);
    // op 0 may or may not break the hidden cap; op 1 always breaks a visible rule
    for price in [10, 60_000] {
        let (s, r) = batch_as(&db, &c, &vic, json!([
            {"method": "PATCH", "path": format!("/api/v1/records/QuotationLine/{}", line), "body": {"unit_price": price}},
            {"method": "PATCH", "path": format!("/api/v1/records/QuotationLine/{}", l2), "body": {"quantity": -1}},
        ]));
        assert_eq!(s, 422, "{r}");
        assert_eq!(r["error"]["operation"], 1, "price {}: the same answer whatever the cap: {r}", price);
        assert_eq!(r["error"]["message"], "Quantity must be more than zero");
    }
}

// ---- how much a write reads (rows, not time: a quadratic regression fails here)

/// The sample quotation, its lines parts of it: a line's `tax` reads the
/// quotation's stored `tax_rate`, and the quotation totals its lines.
fn sample() -> (Db, Value) {
    let yaml = include_str!("quotation_sample.yaml").replace(
        "quotation: { type: ref, entity: Quotation, required: true }",
        "quotation: { type: ref, entity: Quotation, required: true, part_of: true }",
    );
    test_support::open(&yaml)
}

fn sample_quotation(db: &Db, c: &Value) -> String {
    let co = id(&call(db, c, "POST", "records/Company", json!({"name": "Anchor"})).unwrap());
    let cu = id(&call(db, c, "POST", "records/Customer", json!({"name": "Acme"})).unwrap());
    id(&call(db, c, "POST", "records/Quotation", json!({"company": co, "customer": cu, "tax_rate": 10})).unwrap())
}

fn sample_line(q: &str) -> Value {
    json!({"quotation": q, "title": "Item", "quantity": 2, "unit_price": 10})
}

/// Rows read to add one line to a quotation that already has `n`.
fn rows_to_add_a_line(n: usize) -> u64 {
    let (db, c) = sample();
    let q = sample_quotation(&db, &c);
    for _ in 0..n {
        call(&db, &c, "POST", "records/QuotationLine", sample_line(&q)).unwrap();
    }
    let before = db.reads().rows;
    call(&db, &c, "POST", "records/QuotationLine", sample_line(&q)).unwrap();
    let rows = db.reads().rows - before;
    // the values read through the link are still the quotation's own, and its totals current
    let got = call(&db, &c, "GET", &format!("records/Quotation/{}", q), json!({})).unwrap();
    assert_eq!((got["subtotal"].as_f64(), got["tax"].as_f64()), (Some(20.0 * (n + 1) as f64), Some(2.0 * (n + 1) as f64)));
    rows
}

#[test]
fn adding_a_line_reads_the_same_however_many_lines_there_are() {
    let (small, big) = (rows_to_add_a_line(10), rows_to_add_a_line(400));
    assert!(big <= small + 5, "a line added to 400 read {} rows, to 10 read {}", big, small);
}

#[test]
fn a_parent_rule_over_its_lines_reads_them_once_per_write() {
    // parts_contract's quotation checks its totals: each write reads its lines once
    let rows = |n: usize| {
        let (db, c) = setup();
        let (q, _) = quotation(&db, &c);
        call(&db, &c, "PATCH", &format!("records/Quotation/{}", q), json!({"approved_amount": 1_000_000})).unwrap();
        for _ in 1..n {
            call(&db, &c, "POST", "records/QuotationLine", json!({"quotation": q, "quantity": 1, "unit_price": 1})).unwrap();
        }
        let before = db.reads().rows;
        call(&db, &c, "POST", "records/QuotationLine", json!({"quotation": q, "quantity": 1, "unit_price": 1})).unwrap();
        db.reads().rows - before
    };
    let (small, big) = (rows(10), rows(400));
    assert!(big <= small + 390 + 5, "a line added to 400 read {} rows, to 10 read {}", big, small);
}

#[test]
fn a_batch_reads_in_proportion_to_its_operations() {
    let (db, c) = sample();
    let q = sample_quotation(&db, &c);
    let co = call(&db, &c, "GET", &format!("records/Quotation/{}", q), json!({})).unwrap();
    let n = 150;
    let mut ops = vec![json!({"method": "POST", "path": "/api/v1/records/Quotation", "ref": "q", "body": {"company": co["company"], "customer": co["customer"], "tax_rate": 10}})];
    ops.extend((0..n).map(|_| json!({"method": "POST", "path": "/api/v1/records/QuotationLine", "body": sample_line("$q.id")})));
    let before = db.reads().rows;
    let (s, r) = batch(&db, &c, json!(ops));
    assert_eq!(s, 200, "{r}");
    let rows = db.reads().rows - before;
    assert!(rows < 20 * n as u64, "a quotation and {} lines read {} rows", n, rows);
    let got = call(&db, &c, "GET", &format!("records/Quotation/{}", id(&r["results"][0]["body"])), json!({})).unwrap();
    assert_eq!((got["subtotal"].as_f64(), got["tax"].as_f64()), (Some(20.0 * n as f64), Some(2.0 * n as f64)));
}

#[test]
fn values_read_through_the_link_stay_current() {
    // a stored field of the quotation, and (in a second contract) one of its totals
    let (db, c) = sample();
    let q = sample_quotation(&db, &c);
    let l = id(&call(&db, &c, "POST", "records/QuotationLine", sample_line(&q)).unwrap());
    call(&db, &c, "PATCH", &format!("records/Quotation/{}", q), json!({"tax_rate": 6})).unwrap();
    let got = call(&db, &c, "GET", &format!("records/QuotationLine/{}", l), json!({})).unwrap();
    assert_eq!(got["tax"].as_f64(), Some(1.2), "the rate as it is now");
    let yaml = include_str!("quotation_sample.yaml").replace("      net: { type: money, expr: \"amount + tax\" }", "      net: { type: money, expr: \"amount + tax\" }\n      share: { type: number, expr: \"amount / quotation.subtotal\" }");
    let (db, c) = test_support::open(&yaml);
    let q = sample_quotation(&db, &c);
    let l = id(&call(&db, &c, "POST", "records/QuotationLine", sample_line(&q)).unwrap());
    call(&db, &c, "POST", "records/QuotationLine", sample_line(&q)).unwrap();
    let got = call(&db, &c, "GET", &format!("records/QuotationLine/{}", l), json!({})).unwrap();
    assert_eq!(got["share"].as_f64(), Some(0.5), "the total over both lines, not the one stored with the first");
}

// ---- a record's own rules in a batch: at its operation, and again at the end only if they failed there

/// parts_contract with a line rule that reads its quotation: lines change only on a draft.
fn draft_lines() -> (Db, Value) {
    let rule = "      - { id: positive, expr: \"quantity > 0\", message: \"Quantity must be more than zero\" }\n";
    assert!(CONTRACT.contains(rule));
    let yaml = CONTRACT.replace(rule, &format!("{}      - {{ id: draft_only, expr: \"quotation.status == 'Draft'\", message: \"Lines change only on a draft\" }}\n", rule));
    test_support::open(&yaml)
}

#[test]
fn a_batch_adds_lines_then_moves_their_header() {
    let (db, c) = draft_lines();
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "Desks"}, "ref": "q"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 1, "unit_price": 300}},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 2, "unit_price": 100}},
        {"method": "PATCH", "path": "/api/v1/records/Quotation/$q.id", "body": {"status": "Sent"}},
    ]));
    assert_eq!(s, 200, "the lines held their rule when they were written: {r}");
    assert_eq!(r["results"][3]["body"]["status"], "Sent");
    // the header's own rules still hold at the end (its lines changed after it was created)
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "Chairs"}, "ref": "q"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 1, "unit_price": 3000}},
        {"method": "PATCH", "path": "/api/v1/records/Quotation/$q.id", "body": {"status": "Sent"}},
    ]));
    assert_eq!((s, r["error"]["message"].as_str()), (422, Some("The total is more than the approved amount")), "{r}");
}

#[test]
fn a_rule_that_fails_at_its_operation_is_checked_again_at_the_end() {
    let (db, c) = draft_lines();
    // a line written after its quotation moved breaks its rule there and at the end
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "Desks"}, "ref": "q"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 1, "unit_price": 300}},
        {"method": "PATCH", "path": "/api/v1/records/Quotation/$q.id", "body": {"status": "Sent"}},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "quantity": 1, "unit_price": 5}},
    ]));
    assert_eq!((s, r["error"]["code"].as_str(), r["error"]["operation"].as_i64()), (422, Some("invariant_failed"), Some(3)), "{r}");
    assert_eq!(r["error"]["message"], "Lines change only on a draft");
    assert_eq!(count(&db, "Quotation"), 0, "nothing stored");
    // broken by one write and mended by a later one: fine
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "B"}, "ref": "b"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$b.id", "quantity": 1, "unit_price": 1}, "ref": "l"},
        {"method": "PATCH", "path": "/api/v1/records/QuotationLine/$l.id", "body": {"quantity": -1}},
        {"method": "PATCH", "path": "/api/v1/records/QuotationLine/$l.id", "body": {"quantity": 2}},
    ]));
    assert_eq!(s, 200, "{r}");
    // held at one write and broken by its last: refused, naming that last write
    let (s, r) = batch(&db, &c, json!([
        {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"title": "C"}, "ref": "c"},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$c.id", "quantity": 1, "unit_price": 1}, "ref": "l"},
        {"method": "PATCH", "path": "/api/v1/records/QuotationLine/$l.id", "body": {"quantity": -1}},
    ]));
    assert_eq!((s, r["error"]["message"].as_str(), r["error"]["operation"].as_i64()), (422, Some("Quantity must be more than zero"), Some(2)), "{r}");
}
