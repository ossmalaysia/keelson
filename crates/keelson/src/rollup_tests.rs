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
    Actor { name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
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
    let staff = Actor { name: "sam".into(), scope: Scope::Use, roles: vec!["staff".into()], all_data: false, key: false };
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
