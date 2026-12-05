//! Reading values through a link (lookups) end to end, on a real SQLite
//! database: rules that read `customer.credit_limit`, a move that copies
//! `product.price`, numbers with `{customer.code}`, and what each role sees.
use crate::backends;
use keelson_core::auth::{Actor, Scope};
use keelson_core::db::Db;
use keelson_core::{access, changes, handle, params, users};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { name: sales, timezone: "+08:00" }
entities:
  Region:
    fields:
      code: { type: text, required: true }
  Customer:
    fields:
      name: { type: text, required: true }
      code: { type: text, required: true }
      credit_limit: { type: money }
      active: { type: bool, default: true }
      region: { type: ref, entity: Region }
  Product:
    fields:
      name: { type: text, required: true }
      price: { type: money, required: true }
  Order:
    fields:
      number: { type: text, numbering: { pattern: "{customer.code}-{yyyy}-Q{seq:4}" } }
      customer: { type: ref, entity: Customer, required: true }
      referrer: { type: ref, entity: Customer }
      amount: { type: money, required: true }
      status: { type: enum, values: [Draft, Confirmed], default: Draft }
    computed:
      customer_name: { type: text, expr: "customer.name" }
      region_code: { type: text, expr: "customer.region.code" }
      referrer_name: { type: text, expr: "referrer.name" }
      referrer_limit: { type: money, expr: "referrer.credit_limit" }
      subtotal: { type: money, rollup: { entity: OrderLine, via: order, op: sum, field: line_total } }
      dear_lines: { type: number, rollup: { entity: OrderLine, via: order, op: count, where: "product.price > 100" } }
    invariants:
      - { id: within_limit, expr: "amount <= customer.credit_limit", message: "Over the customer's credit limit" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Confirmed]
      transitions:
        - { name: confirm, from: [Draft], to: Confirmed, guard: "customer.active == true", message: "The customer is not active" }
  OrderLine:
    fields:
      order: { type: ref, entity: Order, required: true }
      product: { type: ref, entity: Product, required: true }
      quantity: { type: number, required: true }
      unit_price: { type: money }
      status: { type: enum, values: [Open, Priced], default: Open }
    computed:
      line_total: { type: money, expr: "quantity * product.price" }
      priced_total: { type: money, expr: "quantity * unit_price" }
    lifecycle:
      field: status
      initial: Open
      states: [Open, Priced]
      transitions:
        - { name: price, from: [Open], to: Priced, set: { unit_price: product.price } }
"#;

fn admin() -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some("root".into()), name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

fn who(name: &str, roles: &[&str]) -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some(name.into()), name: name.into(), scope: Scope::Use, roles: roles.iter().map(ToString::to_string).collect(), all_data: false, key: false }
}

fn setup(yaml: &str) -> (Db, Value) {
    let db = backends::open(":memory:").unwrap();
    let c = changes::parse_and_check(yaml).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &c).unwrap();
    users::ensure(&db).unwrap();
    for name in ["sam", "mei", "fin", "root"] {
        db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, 'use', '', '', 1, '')", params![name]).unwrap();
    }
    keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 })); // 2026-11-30 04:00 at +08:00
    (db, c)
}

type Res = Result<Value, (u16, String, String)>;
fn call_as(db: &Db, c: &Value, actor: &Actor, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, actor, method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn call(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Res {
    call_as(db, c, &admin(), method, path, body)
}
fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

/// A region, an active customer in it with a credit limit, and a product.
fn base(db: &Db, c: &Value) -> (String, String) {
    let kl = call(db, c, "POST", "records/Region", json!({"code": "KL"})).unwrap();
    let cust = call(db, c, "POST", "records/Customer", json!({"name": "Sinar Maju", "code": "SMA", "credit_limit": 1000, "region": id(&kl)})).unwrap();
    let prod = call(db, c, "POST", "records/Product", json!({"name": "Laptop", "price": 250})).unwrap();
    (id(&cust), id(&prod))
}

#[test]
fn computed_fields_and_totals_read_through_links() {
    let (db, c) = setup(CONTRACT);
    let (cust, prod) = base(&db, &c);
    let order = call(&db, &c, "POST", "records/Order", json!({"customer": cust, "amount": 500})).unwrap();
    assert_eq!(order["customer_name"], "Sinar Maju");
    assert_eq!(order["region_code"], "KL", "two links: customer, then its region");
    assert_eq!(order["number"], "SMA-2026-Q0001", "a number through a link");
    let line = call(&db, &c, "POST", "records/OrderLine", json!({"order": id(&order), "product": prod, "quantity": 3})).unwrap();
    assert_eq!(line["line_total"].as_f64(), Some(750.0));
    let cheap = call(&db, &c, "POST", "records/Product", json!({"name": "Mouse", "price": 20})).unwrap();
    call(&db, &c, "POST", "records/OrderLine", json!({"order": id(&order), "product": id(&cheap), "quantity": 2})).unwrap();
    let o = call(&db, &c, "GET", &format!("records/Order/{}", id(&order)), json!({})).unwrap();
    assert_eq!(o["subtotal"].as_f64(), Some(790.0), "the children read their products");
    assert_eq!(o["dear_lines"], 1, "a rollup's where can read through a link");
    // a later change to the product shows in the computed value at once
    call(&db, &c, "PATCH", &format!("records/Product/{}", prod), json!({"price": 300})).unwrap();
    let l = call(&db, &c, "GET", &format!("records/OrderLine/{}", id(&line)), json!({})).unwrap();
    assert_eq!(l["line_total"].as_f64(), Some(900.0));
    // and lists work out each row, reading each linked record once
    let list = call(&db, &c, "GET", "records/OrderLine?sort=-line_total", json!({})).unwrap();
    assert_eq!(list["items"][0]["line_total"].as_f64(), Some(900.0));
    assert_eq!(list["items"][1]["line_total"].as_f64(), Some(40.0));
    // the linked records never end up stored
    let raw: String = db.query_row("SELECT data FROM \"Order\" WHERE id = ?1", params![id(&order)], |r| r.get(0)).unwrap();
    assert!(!raw.contains("$links") && !raw.contains("Laptop"), "{raw}");
}

#[test]
fn an_empty_link_reads_as_no_value() {
    let (db, c) = setup(CONTRACT);
    let (cust, _) = base(&db, &c);
    let o = call(&db, &c, "POST", "records/Order", json!({"customer": cust, "amount": 5})).unwrap();
    assert_eq!(o["referrer_name"], "", "text through an empty link reads as ''");
    assert!(o["referrer_limit"].is_null(), "anything else reads as null");
    let r = call(&db, &c, "POST", "records/Order", json!({"customer": cust, "amount": 5, "referrer": cust})).unwrap();
    assert_eq!(r["referrer_name"], "Sinar Maju");
    // a link to a record that does not exist is still refused
    let e = call(&db, &c, "POST", "records/Order", json!({"customer": cust, "amount": 5, "referrer": "nope"})).unwrap_err();
    assert_eq!(e.1, "invalid_reference");
}

#[test]
fn invariants_and_guards_read_through_links() {
    let (db, c) = setup(CONTRACT);
    let (cust, _) = base(&db, &c);
    let e = call(&db, &c, "POST", "records/Order", json!({"customer": cust, "amount": 1500})).unwrap_err();
    assert_eq!((e.0, e.1.as_str(), e.2.as_str()), (422, "invariant_failed", "Over the customer's credit limit"));
    let o = call(&db, &c, "POST", "records/Order", json!({"customer": cust, "amount": 900})).unwrap();
    // raising the limit lets a bigger order through: the rule reads the customer as it is now
    call(&db, &c, "PATCH", &format!("records/Customer/{}", cust), json!({"credit_limit": 2000})).unwrap();
    call(&db, &c, "PATCH", &format!("records/Order/{}", id(&o)), json!({"amount": 1500})).unwrap();
    // the guard on confirm reads customer.active
    call(&db, &c, "PATCH", &format!("records/Customer/{}", cust), json!({"active": false})).unwrap();
    let e = call(&db, &c, "PATCH", &format!("records/Order/{}", id(&o)), json!({"status": "Confirmed"})).unwrap_err();
    assert_eq!((e.1.as_str(), e.2.as_str()), ("guard_failed", "The customer is not active"));
    call(&db, &c, "PATCH", &format!("records/Customer/{}", cust), json!({"active": true})).unwrap();
    assert_eq!(call(&db, &c, "PATCH", &format!("records/Order/{}", id(&o)), json!({"status": "Confirmed"})).unwrap()["status"], "Confirmed");
}

#[test]
fn a_move_copies_a_linked_value_that_then_stays() {
    let (db, c) = setup(CONTRACT);
    let (cust, prod) = base(&db, &c);
    let order = call(&db, &c, "POST", "records/Order", json!({"customer": cust, "amount": 5})).unwrap();
    let line = call(&db, &c, "POST", "records/OrderLine", json!({"order": id(&order), "product": prod, "quantity": 2})).unwrap();
    assert!(line["unit_price"].is_null(), "nothing copied before the move");
    let path = format!("records/OrderLine/{}", id(&line));
    let priced = call(&db, &c, "PATCH", &path, json!({"status": "Priced"})).unwrap();
    assert_eq!(priced["unit_price"].as_f64(), Some(250.0));
    call(&db, &c, "PATCH", &format!("records/Product/{}", prod), json!({"price": 999})).unwrap();
    let l = call(&db, &c, "GET", &path, json!({})).unwrap();
    assert_eq!(l["unit_price"].as_f64(), Some(250.0), "the price at the time of the move");
    assert_eq!(l["priced_total"].as_f64(), Some(500.0));
    assert_eq!(l["line_total"].as_f64(), Some(1998.0), "a lookup in a computed field follows the product");
    // the copied value belongs to the move
    let e = call(&db, &c, "PATCH", &path, json!({"unit_price": 1})).unwrap_err();
    assert_eq!(e.1, "not_allowed");
}

#[test]
fn each_customer_gets_its_own_number_series() {
    let (db, c) = setup(CONTRACT);
    let (sma, _) = base(&db, &c);
    let other = call(&db, &c, "POST", "records/Customer", json!({"name": "Teguh", "code": "TGH", "credit_limit": 10})).unwrap();
    let n = |cust: &str| call(&db, &c, "POST", "records/Order", json!({"customer": cust, "amount": 1})).unwrap()["number"].clone();
    assert_eq!(n(&sma), "SMA-2026-Q0001");
    assert_eq!(n(&id(&other)), "TGH-2026-Q0001");
    assert_eq!(n(&sma), "SMA-2026-Q0002");
}

const ACCESS: &str = r#"
roles:
  sales: { title: Sales }
  manager: { title: Manager, inherits: [sales] }
  clerk: { title: Clerk }
entities:
  Customer:
    fields:
      name: { type: text, required: true }
      credit_limit: { type: money, read: [manager], write: [manager] }
  Account:
    fields:
      owner: { type: user }
      balance: { type: money }
    access:
      - { roles: [manager], allow: [all] }
      - { roles: [sales], allow: [read], where: "owner == user.name" }
  Deal:
    fields:
      customer: { type: ref, entity: Customer, required: true }
      account: { type: ref, entity: Account }
      amount: { type: money, required: true }
    computed:
      customer_name: { type: text, expr: "customer.name" }
      headroom: { type: money, expr: "customer.credit_limit - amount" }
      tight: { type: bool, expr: "headroom < 100" }
      account_balance: { type: money, expr: "account.balance" }
    invariants:
      - { id: within_limit, expr: "amount <= customer.credit_limit", message: "Over the customer's credit limit" }
"#;

#[test]
fn a_lookup_never_shows_what_the_person_cannot_read() {
    let (db, c) = setup(ACCESS);
    let cust = call(&db, &c, "POST", "records/Customer", json!({"name": "Sinar Maju", "credit_limit": 1000})).unwrap();
    let acct = call(&db, &c, "POST", "records/Account", json!({"owner": "sam", "balance": 42})).unwrap();
    let (sam, mei, fin) = (who("sam", &["sales"]), who("mei", &["manager"]), who("fin", &["clerk"]));
    let deal = call_as(&db, &c, &sam, "POST", "records/Deal", json!({"customer": id(&cust), "account": id(&acct), "amount": 950})).unwrap();
    // sales may not read credit_limit, so nothing worked out from it is shown to them
    assert_eq!(deal["customer_name"], "Sinar Maju");
    assert!(deal.get("headroom").is_none() && deal.get("tight").is_none(), "{deal}");
    // sales reads only some accounts, so a value read through any account is hidden too
    assert!(deal.get("account_balance").is_none(), "{deal}");
    let path = format!("records/Deal/{}", id(&deal));
    let m = call_as(&db, &c, &mei, "GET", &path, json!({})).unwrap();
    assert_eq!((m["headroom"].as_f64(), m["tight"].as_bool(), m["account_balance"].as_f64()), (Some(50.0), Some(true), Some(42.0)));
    // a clerk cannot read accounts at all
    let f = call_as(&db, &c, &fin, "GET", &path, json!({})).unwrap();
    assert!(f.get("account_balance").is_none() && f.get("headroom").is_none());
    assert_eq!(f["customer_name"], "Sinar Maju");
    // lists, explain and /meta say nothing either
    let list = call_as(&db, &c, &sam, "GET", "records/Deal", json!({})).unwrap();
    assert!(!list.to_string().contains("headroom") && !list.to_string().contains("1000"));
    let ex = call_as(&db, &c, &sam, "GET", &format!("explain/Deal/{}", id(&deal)), json!({})).unwrap();
    assert!(!ex.to_string().contains("1000") && !ex.to_string().contains("credit_limit"), "{ex}");
    assert!(call_as(&db, &c, &mei, "GET", &format!("explain/Deal/{}", id(&deal)), json!({})).unwrap().to_string().contains("credit_limit"));
    let meta = access::contract_for(&c, &sam);
    let d = &meta["entities"]["Deal"];
    assert!(d["computed"].get("headroom").is_none() && d["computed"].get("account_balance").is_none() && d["computed"].get("customer_name").is_some());
    assert_eq!(d["invariants"], json!([]), "a rule reading a hidden linked value is not shown");
    // the rule still applies to everyone, and its refusal does not give the value away
    let e = call_as(&db, &c, &sam, "PATCH", &path, json!({"amount": 1200})).unwrap_err();
    assert_eq!((e.1.as_str(), e.2.as_str()), ("invariant_failed", "Over the customer's credit limit"));
    assert!(!e.2.contains("1000"));
}

#[test]
fn a_contract_with_a_wrong_lookup_is_refused() {
    let refused = |from: &str, to: &str| {
        let yaml = CONTRACT.replace(from, to);
        assert_ne!(yaml, CONTRACT, "{from}");
        changes::parse_and_check(&yaml).unwrap_err().join("\n")
    };
    let e = refused("expr: \"customer.name\"", "expr: \"customer.nmae\"");
    assert!(e.contains("Order.computed.customer_name: `customer.nmae`: `nmae` is not a field of Customer"), "{e}");
    let e = refused("expr: \"amount <= customer.credit_limit\"", "expr: \"amount <= customer.credt_limit\"");
    assert!(e.contains("`credt_limit` is not a field of Customer"), "{e}");
    assert!(refused("\"customer.active == true\"", "\"amount.active == true\"").contains("`amount` is not a link"));
    assert!(refused("\"customer.region.code\"", "\"customer.name.code\"").contains("`name` of Customer is not a link"));
    assert!(refused("where: \"product.price > 100\"", "where: \"product.cost > 100\"").contains("`cost` is not a field of Product"));
    assert!(refused("set: { unit_price: product.price }", "set: { unit_price: product.name }").contains("`product.name` is a `text`, which `unit_price` (a `money` field) cannot hold"));
    assert!(refused("set: { unit_price: product.price }", "set: { unit_price: product.prize }").contains("`prize` is not a field of Product"));
    assert!(refused("{customer.code}-", "{customer.region.code}-").contains("the link `region` must be `required`"));
    assert!(refused("{customer.code}-", "{customer.credit_limit}-").contains("must be `required`"));
    // an access rule may follow a link to a stored field, never to one with a `read` list
    let mut c: Value = serde_yaml::from_str(ACCESS).unwrap();
    c["entities"]["Deal"]["access"] = json!([{"roles": ["sales"], "allow": ["read"], "where": "customer.name != ''"}]);
    assert!(changes::parse_and_check(&serde_yaml::to_string(&c).unwrap()).is_ok());
    c["entities"]["Deal"]["access"] = json!([{"roles": ["sales"], "allow": ["read"], "where": "customer.credit_limit > 10"}]);
    let e = changes::parse_and_check(&serde_yaml::to_string(&c).unwrap()).unwrap_err().join("\n");
    assert!(e.contains("`customer.credit_limit`: `credit_limit` of Customer has a `read` list"), "{e}");
    // a number or a copy that would show a hidden linked value is refused
    let mut c: Value = serde_yaml::from_str(ACCESS).unwrap();
    c["entities"]["Deal"]["fields"]["ref_no"] = json!({"type": "text", "numbering": {"pattern": "{customer.credit_limit}-{seq}"}});
    c["entities"]["Customer"]["fields"]["credit_limit"]["required"] = json!(true);
    let e = changes::parse_and_check(&serde_yaml::to_string(&c).unwrap()).unwrap_err().join("\n");
    assert!(e.contains("is not visible to everyone who can read `ref_no`"), "{e}");
    c["entities"]["Deal"]["fields"]["ref_no"]["read"] = json!(["manager"]);
    assert!(changes::parse_and_check(&serde_yaml::to_string(&c).unwrap()).is_ok(), "a number only managers read may show it");
    let mut c: Value = serde_yaml::from_str(ACCESS).unwrap();
    c["entities"]["Deal"]["fields"]["stage"] = json!({"type": "enum", "values": ["Open", "Won"]});
    c["entities"]["Deal"]["fields"]["limit_then"] = json!({"type": "money"});
    c["entities"]["Deal"]["lifecycle"] = json!({"field": "stage", "initial": "Open", "transitions": [{"name": "win", "from": ["Open"], "to": "Won", "set": {"limit_then": "account.balance"}}]});
    let e = changes::parse_and_check(&serde_yaml::to_string(&c).unwrap()).unwrap_err().join("\n");
    assert!(e.contains("`account.balance` is not visible to everyone who can read `limit_then`"), "{e}");
}

#[test]
fn a_list_gives_the_same_values_whatever_the_row_order() {
    let chain = r#"
entities:
  Employee:
    fields:
      name: { type: text, required: true }
      manager: { type: ref, entity: Employee }
    computed:
      manager_name: { type: text, expr: "manager.name" }
      skip: { type: text, expr: "manager.manager_name" }
"#;
    let (db, c) = setup(chain);
    let mut prev: Option<String> = None;
    let mut ids = vec![];
    for n in ["E4", "E3", "E2", "E1", "E0"] {
        let body = match &prev { Some(p) => json!({"name": n, "manager": p}), None => json!({"name": n}) };
        let r = call(&db, &c, "POST", "records/Employee", body).unwrap();
        prev = Some(id(&r));
        ids.push(id(&r));
    }
    let e2 = &ids[2];
    let one = call(&db, &c, "GET", &format!("records/Employee/{}", e2), json!(null)).unwrap();
    assert_eq!(one["skip"], "E4");
    for sort in ["name", "-name"] {
        let list = call(&db, &c, "GET", &format!("records/Employee?sort={}", sort), json!(null)).unwrap();
        let row = list["items"].as_array().unwrap().iter().find(|r| r["id"] == json!(e2)).unwrap().clone();
        assert_eq!(row["skip"], "E4", "sorted by {}", sort);
    }
}

#[test]
fn an_access_rule_cannot_use_a_value_worked_out_through_a_link() {
    let yaml = r#"
roles:
  staff: { title: Staff }
entities:
  Secret:
    fields:
      code: { type: text, required: true }
  Employee:
    fields:
      name: { type: text, required: true }
      secret: { type: ref, entity: Secret, required: true }
    computed:
      region_code: { type: text, expr: "secret.code" }
      shout: { type: text, expr: "upper(region_code)" }
    access:
      - { roles: [staff], allow: [read], where: "shout == 'KL'" }
"#;
    let errs = changes::parse_and_check(yaml).err().unwrap_or_default().join("\n");
    assert!(errs.contains("`shout` is worked out through a link"), "{}", errs);
}
