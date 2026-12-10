//! Rollups with `where`: totals over only some child records, on a real SQLite database.
use crate::backends;
use keelson_core::auth::{Actor, Scope};
use keelson_core::db::Db;
use keelson_core::{changes, handle};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
roles:
  staff: { title: Staff }
  hr:    { title: HR, inherits: [staff] }
entities:
  Employee:
    fields:
      name: { type: text, required: true }
      entitlement: { type: number, default: 14 }
    computed:
      days_taken: { type: number, rollup: { entity: Leave, via: employee, op: sum, field: days, where: "status == 'Approved'" } }
      pending: { type: number, rollup: { entity: Leave, via: employee, op: count, where: "status == 'Pending'" } }
      long_leaves: { type: number, rollup: { entity: Leave, via: employee, op: count, where: "days >= 3 && status != 'Rejected'" } }
      balance: { type: number, expr: "entitlement - days_taken" }
  Leave:
    fields:
      employee: { type: ref, entity: Employee, required: true }
      days: { type: number, required: true }
      reason: { type: text }
      status: { type: enum, values: [Pending, Approved, Rejected], default: Pending }
"#;

fn setup() -> (Db, Value) {
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(CONTRACT).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    (db, c)
}

fn root() -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some("root".into()), name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

fn post(db: &Db, c: &Value, ent: &str, body: Value) -> Value {
    handle(db, c, &root(), "POST", &format!("/api/v1/records/{}", ent), &body.to_string()).unwrap().1
}

#[test]
fn where_counts_only_the_matching_children() {
    let (db, c) = setup();
    let e = post(&db, &c, "Employee", json!({"name": "Aina"}));
    let id = e["id"].as_str().unwrap();
    for (days, status) in [(2, "Approved"), (3, "Approved"), (5, "Rejected"), (1, "Pending"), (4, "Pending")] {
        post(&db, &c, "Leave", json!({"employee": id, "days": days, "status": status}));
    }
    let (_, r) = handle(&db, &c, &root(), "GET", &format!("/api/v1/records/Employee/{}", id), "").unwrap();
    assert_eq!(r["days_taken"].as_f64(), Some(5.0), "only approved leave counts");
    assert_eq!(r["pending"], json!(2));
    assert_eq!(r["long_leaves"], json!(2), "3 approved and 4 pending; the rejected 5 is left out");
    assert_eq!(r["balance"].as_f64(), Some(9.0));
}

#[test]
fn a_where_is_checked_when_the_contract_loads() {
    let bad = |from: &str, to: &str| changes::parse_and_check(&CONTRACT.replacen(from, to, 1)).err().unwrap_or_default().join("\n");
    assert!(bad("status == 'Approved'", "state == 'Approved'").contains("`state` is not a field of Leave"));
    assert!(bad("status == 'Approved'", "status ==").contains("does not parse"));
    assert!(bad("status == 'Approved'", "nope(status)").contains("unknown function `nope`"));
    assert!(bad("status == 'Approved'", "user.name == 'x'").contains("`user` is not a field of Leave"));
}

#[test]
fn a_where_on_a_hidden_field_hides_the_total() {
    let hidden = CONTRACT.replacen("reason: { type: text }", "reason: { type: text, read: [hr] }", 1).replacen("status == 'Pending'", "reason == 'medical'", 1);
    let c = changes::parse_and_check(&hidden).unwrap_or_else(|e| panic!("{:?}", e));
    let staff = Actor { via: keelson_core::auth::Via::Screen, client: None, owner: None, name: "sam".into(), scope: Scope::Use, roles: vec!["staff".into()], all_data: false, key: false };
    let h = keelson_core::access::hidden(&c, &c["entities"]["Employee"], &staff);
    assert!(h.contains("pending"), "counting by a hidden field would reveal it");
    assert!(!h.contains("days_taken"));
}

#[test]
fn a_where_on_a_childs_own_total_sees_it_fresh() {
    let nested = r#"
entities:
  Project:
    fields:
      name: { type: text, required: true }
    computed:
      busy_tasks: { type: number, rollup: { entity: Task, via: project, op: count, where: "open_items > 0" } }
  Task:
    fields:
      project: { type: ref, entity: Project, required: true }
    computed:
      open_items: { type: number, rollup: { entity: Item, via: task, op: count } }
  Item:
    fields:
      task: { type: ref, entity: Task, required: true }
"#;
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(nested).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    let p = post(&db, &c, "Project", json!({"name": "Fit-out"}));
    let t = post(&db, &c, "Task", json!({"project": p["id"]}));
    post(&db, &c, "Task", json!({"project": p["id"]}));
    // the item is added after the task was saved: the task's stored total is stale
    post(&db, &c, "Item", json!({"task": t["id"]}));
    let (_, r) = handle(&db, &c, &root(), "GET", &format!("/api/v1/records/Project/{}", p["id"].as_str().unwrap()), "").unwrap();
    assert_eq!(r["busy_tasks"], json!(1));
}

/// A `where` that reads through a link: a stored field, a computed one, and a
/// link the lines' own rules never read (`Line3`).
const LINKED: &str = r#"
app: { name: sales, timezone: "+08:00" }
entities:
  Product:
    fields:
      name: { type: text, required: true }
      price: { type: money, required: true }
    computed:
      premium: { type: bool, expr: "price > 100" }
  Order:
    fields:
      amount: { type: money }
    computed:
      premium_lines: { type: number, rollup: { entity: OrderLine, via: order, op: count, where: "product.premium" } }
      dear_lines: { type: number, rollup: { entity: OrderLine, via: order, op: count, where: "product.price > 100" } }
      dear_bare: { type: number, rollup: { entity: Line3, via: order, op: count, where: "product.price > 100" } }
  OrderLine:
    fields:
      order: { type: ref, entity: Order, required: true }
      product: { type: ref, entity: Product, required: true }
      quantity: { type: number, required: true }
    computed:
      line_total: { type: money, expr: "quantity * product.price" }
  Line3:
    fields:
      order: { type: ref, entity: Order, required: true }
      product: { type: ref, entity: Product, required: true }
"#;

#[test]
fn a_where_reads_through_a_link_whatever_the_lines_own_rules_read() {
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(LINKED).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    let call = |method: &str, path: &str, body: Value| -> Value {
        handle(&db, &c, &root(), method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).unwrap_or_else(|e| panic!("{:?}", e))
    };
    let dear = call("POST", "records/Product", json!({"name": "Laptop", "price": 250}));
    let cheap = call("POST", "records/Product", json!({"name": "Mouse", "price": 20}));
    let o = call("POST", "records/Order", json!({"amount": 1}));
    for p in [&dear, &cheap] {
        call("POST", "records/OrderLine", json!({"order": o["id"], "product": p["id"], "quantity": 1}));
        call("POST", "records/Line3", json!({"order": o["id"], "product": p["id"]}));
    }
    let got = call("GET", &format!("records/Order/{}", o["id"].as_str().unwrap()), json!({}));
    assert_eq!(got["dear_lines"], 1, "a stored field through the link: {got}");
    assert_eq!(got["premium_lines"], 1, "a computed field through the link: {got}");
    assert_eq!(got["dear_bare"], 1, "a link only the where reads: {got}");
    // and they follow the product as it is now
    call("PATCH", &format!("records/Product/{}", cheap["id"].as_str().unwrap()), json!({"price": 500}));
    let got = call("GET", &format!("records/Order/{}", o["id"].as_str().unwrap()), json!({}));
    assert_eq!((got["dear_lines"].as_i64(), got["premium_lines"].as_i64(), got["dear_bare"].as_i64()), (Some(2), Some(2), Some(2)), "{got}");
}

/// `op: latest` / `earliest`: the value of one field from the child that
/// comes last / first by another, e.g. the cost or tax rate in force today.
const LATEST: &str = r#"
app: { name: costs, timezone: "+08:00" }
roles:
  staff: { title: Staff }
  buyer: { title: Buyer, inherits: [staff] }
entities:
  Product:
    fields:
      name: { type: text, required: true }
    computed:
      unit_cost: { type: money, rollup: { entity: Cost, via: product, op: latest, field: amount, by: valid_from, where: "valid_from <= today()" } }
      next_cost: { type: money, rollup: { entity: Cost, via: product, op: earliest, field: amount, by: valid_from, where: "valid_from > today()" } }
      supplier: { type: text, rollup: { entity: Cost, via: product, op: latest, field: supplier, by: valid_from, where: "valid_from <= today()" } }
      first_cost: { type: money, rollup: { entity: Cost, via: product, op: earliest, field: amount, by: valid_from } }
      first_by_supplier: { type: money, rollup: { entity: Cost, via: product, op: earliest, field: amount, by: supplier } }
      margin: { type: money, expr: "100 - unit_cost" }
  Cost:
    fields:
      product: { type: ref, entity: Product, required: true }
      amount: { type: money, required: true }
      supplier: { type: text }
      valid_from: { type: date }
      note: { type: text, read: [buyer] }
"#;

#[test]
fn latest_picks_the_value_of_the_child_in_force() {
    let (db, c) = crate::test_support::open(LATEST); // today is 2026-11-30
    let p = post(&db, &c, "Product", json!({"name": "Laptop"}));
    let pid = p["id"].as_str().unwrap();
    assert_eq!((p["unit_cost"].clone(), p["first_cost"].clone(), p["margin"].clone()), (Value::Null, Value::Null, Value::Null), "no children, no value");
    for (amount, from, who) in [(60, "2026-01-01", "A"), (70, "2026-11-01", "B"), (80, "2027-01-01", "C"), (50, "2025-06-01", "D")] {
        post(&db, &c, "Cost", json!({"product": pid, "amount": amount, "valid_from": from, "supplier": who}));
    }
    post(&db, &c, "Cost", json!({"product": pid, "amount": 1, "supplier": "no date"}));
    post(&db, &c, "Cost", json!({"product": pid, "amount": 999, "supplier": ""}));
    let get = || handle(&db, &c, &root(), "GET", &format!("/api/v1/records/Product/{}", pid), "").unwrap().1;
    let r = get();
    assert_eq!(r["unit_cost"], json!(70), "the latest that has started: {r}");
    assert_eq!(r["supplier"], json!("B"), "any field type, here text: {r}");
    assert_eq!(r["next_cost"], json!(80), "the earliest still to come: {r}");
    assert_eq!(r["first_cost"], json!(50), "a child with no `by` value is never picked: {r}");
    assert_eq!(r["first_by_supplier"], json!(60), "empty text is no value either: {r}");
    assert_eq!(r["margin"], json!(30), "other computed fields use it: {r}");
    // a newer cost takes over at once
    post(&db, &c, "Cost", json!({"product": pid, "amount": 75, "valid_from": "2026-11-30", "supplier": "E"}));
    assert_eq!(get()["unit_cost"], json!(75));
}

#[test]
fn latest_is_checked_when_the_contract_loads_and_hidden_when_its_order_is() {
    let bad = |from: &str, to: &str| changes::parse_and_check(&LATEST.replacen(from, to, 1)).err().unwrap_or_default().join("\n");
    assert!(bad("by: valid_from, where: \"valid_from <= today()\" } }\n      next", "where: \"valid_from <= today()\" } }\n      next").contains("needs `by`"));
    assert!(bad("by: valid_from, where: \"valid_from <= today()\" } }\n      next", "by: starts, where: \"valid_from <= today()\" } }\n      next").contains("`by` must be a field of Cost; `starts` is not"));
    assert!(bad("op: latest, field: amount", "op: newest, field: amount").contains("sum, count, min, max, avg, latest or earliest"));
    let with_by = LATEST.replace("      margin:", "      total: { type: money, rollup: { entity: Cost, via: product, op: sum, field: amount, by: valid_from } }\n      margin:");
    assert!(changes::parse_and_check(&with_by).unwrap_err().join("\n").contains("`by` is only for"));
    // ordering by a field someone may not read would tell them how it compares
    let c = changes::parse_and_check(&LATEST.replace("by: valid_from }", "by: note }")).unwrap_or_else(|e| panic!("{:?}", e));
    let staff = Actor { via: keelson_core::auth::Via::Screen, client: None, owner: None, name: "sam".into(), scope: Scope::Use, roles: vec!["staff".into()], all_data: false, key: false };
    let buyer = Actor { via: keelson_core::auth::Via::Screen, client: None, owner: None, name: "bo".into(), scope: Scope::Use, roles: vec!["buyer".into()], all_data: false, key: false };
    let h = keelson_core::access::hidden(&c, &c["entities"]["Product"], &staff);
    assert!(h.contains("first_cost") && !h.contains("unit_cost"), "{h:?}");
    assert!(keelson_core::access::hidden(&c, &c["entities"]["Product"], &buyer).is_empty());
}

#[test]
fn a_sum_of_no_children_is_zero_not_negative_zero() {
    let (db, c) = setup();
    let e = post(&db, &c, "Employee", json!({"name": "Ben"}));
    let (_, r) = handle(&db, &c, &root(), "GET", &format!("/api/v1/records/Employee/{}", e["id"].as_str().unwrap()), "").unwrap();
    assert_eq!(r["days_taken"].to_string(), "0.0", "no leave yet: {}", r["days_taken"]);
    assert!(r["days_taken"].as_f64().unwrap().is_sign_positive());
}
