//! Starting a record from another (create_from.rs): the buttons worked out on
//! the record as the viewer, `when`, the batch they hand back saved through the
//! ordinary checks, withheld buttons, the contract checks, change review and
//! the REST and MCP doors.
use crate::test_support::*;
use keelson_core::auth::Actor;
use keelson_core::{changes, create_from};
use serde_json::{json, Value};

const CONTRACT: &str = include_str!("create_from_contract.yaml");

/// Customers c1 (owner a) and c2 (owner b); invoice i1 (c1, issued, 950),
/// i2 (c1, draft), i3 (c2, issued).
fn fixture() -> keelson_core::App {
    let (db, c) = open(CONTRACT);
    let at = Some("2026-01-01T00:00:00.000Z");
    for (id, owner) in [("c1", "a"), ("c2", "b")] {
        insert_raw(&db, "Customer", id, at, at, &json!({"name": format!("Customer {id}"), "owner": owner}).to_string());
    }
    for (id, customer, status) in [("i1", "c1", "ISSUED"), ("i2", "c1", "DRAFT"), ("i3", "c2", "ISSUED")] {
        insert_raw(&db, "Invoice", id, at, at, &json!({"number": format!("I-{id}"), "customer": customer, "currency": "MYR", "total": 950, "status": status, "margin": 120}).to_string());
    }
    keelson_core::App { db, contract: c, contract_path: String::new(), throttle: keelson_core::users::Throttle::default(), files: None }
}

fn call(app: &mut keelson_core::App, actor: &Actor, method: &str, path: &str, body: &str) -> Result<Value, (u16, String, String)> {
    match keelson_core::route(app, actor, method, path, body) {
        // a batch answers its refusal as a body with the operation's status
        Ok((code, v)) if code >= 400 => Err((code, v["error"]["code"].as_str().unwrap_or("").to_string(), v["error"]["message"].as_str().unwrap_or("").to_string())),
        Ok((_, v)) => Ok(v),
        Err((code, kind, msg, _)) => Err((code, kind.to_string(), msg)),
    }
}

fn get(app: &mut keelson_core::App, actor: &Actor, path: &str) -> Result<Value, (u16, String)> {
    call(app, actor, "GET", path, "").map_err(|(c, k, _)| (c, k))
}

fn mcp(app: &mut keelson_core::App, actor: &Actor, name: &str, args: Value) -> Result<Value, String> {
    let out = keelson_core::mcp::handle(app, actor, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
    let text = out["result"]["content"][0]["text"].as_str().unwrap().to_string();
    if out["result"]["isError"] == true { Err(text) } else { Ok(serde_json::from_str(&text).unwrap()) }
}

fn names(all: &Value) -> Vec<String> {
    all["buttons"].as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn create_from_fills_the_new_record_and_its_line_from_the_record() {
    let mut app = fixture();
    let a = who("a", &["clerk"]);
    let all = get(&mut app, &a, "/api/v1/records/Invoice/i1/create_from").unwrap();
    // the margin is hidden from a clerk, so "Pay the margin" is withheld
    assert_eq!(names(&all), ["record_payment", "plain"]);
    let b = &all["buttons"][0];
    assert_eq!(b["title"], "Record payment");
    assert_eq!(b["entity"], "Payment");
    assert_eq!(b["from"], json!({"entity": "Invoice", "id": "i1"}));
    assert_eq!(b["values"]["customer"], "c1");
    assert_eq!(b["values"]["currency"], "MYR");
    assert_eq!(b["values"]["amount"], 950.0);
    assert_eq!(b["values"]["notes"], "For I-i1");
    assert!(b["values"]["date"].as_str().unwrap().len() == 10);
    assert_eq!(b["line"], json!({"entity": "Allocation", "link": "payment", "values": {"document": "i1"}, "copy": {"amount": "amount"}}));
    let ops = b["batch"]["operations"].as_array().unwrap();
    assert_eq!(ops[0]["path"], "/api/v1/records/Payment");
    assert_eq!(ops[0]["ref"], "new");
    assert_eq!(ops[1]["body"], json!({"document": "i1", "payment": "$new.id", "amount": "$new.amount"}));
    // one button on its own answers the same
    assert_eq!(&get(&mut app, &a, "/api/v1/records/Invoice/i1/create_from/record_payment").unwrap(), b);
}

#[test]
fn create_from_batch_saves_both_as_the_person_with_their_changes() {
    let mut app = fixture();
    let a = who("a", &["clerk"]);
    let b = get(&mut app, &a, "/api/v1/records/Invoice/i1/create_from/record_payment").unwrap();
    let mut batch = b["batch"].clone();
    // a part payment: the person changes the amount, and the line follows it
    batch["operations"][0]["body"]["amount"] = json!(900);
    let out = call(&mut app, &a, "POST", "/api/v1/batch", &batch.to_string()).unwrap();
    let pay = &out["results"][0]["body"];
    let line = &out["results"][1]["body"];
    assert_eq!(pay["amount"], 900.0);
    assert_eq!(pay["status"], "WAITING");
    assert_eq!(line["payment"], pay["id"]);
    assert_eq!(line["amount"], 900.0);
    assert_eq!(line["document"], "i1");
    // what is still owed counts the waiting payment, so the next start offers the rest
    let next = get(&mut app, &a, "/api/v1/records/Invoice/i1/create_from/record_payment").unwrap();
    assert_eq!(next["values"]["amount"], 50.0);
}

#[test]
fn create_from_batch_is_refused_whole_by_the_ordinary_rules() {
    let mut app = fixture();
    let a = who("a", &["clerk"]);
    let b = get(&mut app, &a, "/api/v1/records/Invoice/i1/create_from/record_payment").unwrap();
    // pointing the line at another customer's invoice is the person's own write: refused, nothing saved
    let mut batch = b["batch"].clone();
    batch["operations"][1]["body"]["document"] = json!("i3");
    assert_eq!(call(&mut app, &a, "POST", "/api/v1/batch", &batch.to_string()).unwrap_err().1, "not_allowed");
    // so is a draft invoice (the line's own rule)
    batch["operations"][1]["body"]["document"] = json!("i2");
    let err = call(&mut app, &a, "POST", "/api/v1/batch", &batch.to_string()).unwrap_err();
    assert_eq!(err.0, 422, "{err:?}");
    assert_eq!(get(&mut app, &who("boss", &["boss"]), "/api/v1/records/Payment").unwrap()["items"].as_array().unwrap().len(), 0);
}

#[test]
fn create_from_applies_only_when_its_when_holds() {
    let mut app = fixture();
    let a = who("a", &["clerk"]);
    // a draft invoice has nothing to pay: Record payment is not offered, the button without `when` is
    assert_eq!(names(&get(&mut app, &a, "/api/v1/records/Invoice/i2/create_from").unwrap()), ["plain"]);
    assert_eq!(get(&mut app, &a, "/api/v1/records/Invoice/i2/create_from/record_payment").unwrap_err(), (409, "not_available".into()));
}

#[test]
fn create_from_needs_the_record_readable_and_the_button_usable() {
    let mut app = fixture();
    let a = who("a", &["clerk"]);
    // i3 is b's customer's invoice: for a it does not exist
    for path in ["/api/v1/records/Invoice/i3/create_from", "/api/v1/records/Invoice/i3/create_from/record_payment", "/api/v1/records/Invoice/nope/create_from"] {
        assert_eq!(get(&mut app, &a, path).unwrap_err(), (404, "not_found".into()), "{path}");
    }
    // a button reading a field hidden from them is not theirs, even by name
    assert_eq!(get(&mut app, &a, "/api/v1/records/Invoice/i1/create_from/bonus").unwrap_err(), (404, "not_found".into()));
    assert_eq!(get(&mut app, &a, "/api/v1/records/Invoice/i1/create_from/nope").unwrap_err(), (404, "not_found".into()));
    // someone who may only read gets no buttons
    let v = who("v", &["viewer"]);
    assert!(names(&get(&mut app, &v, "/api/v1/records/Invoice/i1/create_from").unwrap()).is_empty());
    // someone who may create the payment but not its line gets only the buttons without a line
    let p = who("p", &["payer"]);
    assert_eq!(names(&get(&mut app, &p, "/api/v1/records/Invoice/i1/create_from").unwrap()), ["plain"]);
    // the boss sees the margin, so gets every button
    let boss = who("boss", &["boss"]);
    let all = get(&mut app, &boss, "/api/v1/records/Invoice/i1/create_from").unwrap();
    assert_eq!(names(&all), ["record_payment", "bonus", "plain"]);
    assert_eq!(all["buttons"][1]["values"]["amount"], 120.0);
}

#[test]
fn create_from_is_served_in_meta_only_where_usable() {
    let mut app = fixture();
    let meta = |app: &mut keelson_core::App, who: &Actor| get(app, who, "/api/v1/meta").unwrap()["entities"]["Invoice"].get("create_from").cloned();
    let clerk = meta(&mut app, &who("a", &["clerk"])).unwrap();
    assert_eq!(clerk.as_object().unwrap().keys().collect::<Vec<_>>(), ["record_payment", "plain"]);
    assert_eq!(clerk["plain"]["title"], "plain");
    assert_eq!(clerk["record_payment"]["title"], "Record payment");
    assert!(meta(&mut app, &who("v", &["viewer"])).is_none());
}

#[test]
fn create_from_over_mcp_gives_the_same_answer() {
    let mut app = fixture();
    let a = who("a", &["clerk"]);
    let rest = get(&mut app, &a, "/api/v1/records/Invoice/i1/create_from").unwrap();
    assert_eq!(mcp(&mut app, &a, "start_from", json!({"entity": "Invoice", "id": "i1"})).unwrap(), rest);
    assert_eq!(mcp(&mut app, &a, "start_from", json!({"entity": "Invoice", "id": "i1", "name": "record_payment"})).unwrap(), rest["buttons"][0]);
    assert!(mcp(&mut app, &a, "start_from", json!({"entity": "Invoice", "id": "i2", "name": "record_payment"})).unwrap_err().contains("not_available"));
    assert!(mcp(&mut app, &a, "start_from", json!({"entity": "Invoice", "id": "i3"})).unwrap_err().contains("not_found"));
}

#[test]
fn create_from_contract_checks() {
    let base: Value = serde_yaml::from_str(CONTRACT).unwrap();
    let errs = |button: Value| {
        let mut c = base.clone();
        c["entities"]["Invoice"]["create_from"] = json!({"x": button});
        create_from::check(&c).join("\n")
    };
    assert_eq!(errs(json!({"create": "Payment", "fill": {"customer": "customer"}})), "");
    assert!(errs(json!({"create": "Nope"})).contains("`Nope` is not an entity"));
    assert!(errs(json!({"fill": {}})).contains("create: name the entity"));
    assert!(errs(json!({"create": "Payment", "colour": "red"})).contains("unknown key `colour`"));
    assert!(errs(json!({"create": "Payment", "when": "status =="})).contains("x.when"));
    assert!(errs(json!({"create": "Payment", "fill": {"nope": "1"}})).contains("`nope` is not a field of Payment"));
    // the stage is the lifecycle's to set, and a computed value is never given
    assert!(errs(json!({"create": "Payment", "fill": {"status": "'CONFIRMED'"}})).contains("`status` is not a field of Payment"));
    assert!(errs(json!({"create": "Payment", "fill": {"allocated": "1"}})).contains("`allocated` is not a field"));
    assert!(errs(json!({"create": "Payment", "fill": {"amount": 5}})).contains("must be an expression in quotes"));
    assert!(errs(json!({"create": "Payment", "line": {"entity": "Invoice"}})).contains("Invoice has no `part_of: true` link to Payment"));
    assert!(errs(json!({"create": "Payment", "line": {"entity": "Allocation", "fill": {"payment": "id"}}})).contains("`payment` links the line to the new Payment by itself"));
    assert!(errs(json!({"create": "Payment", "line": {"entity": "Allocation", "copy": {"amount": "allocated"}}})).contains("must name a stored field of Payment"));
    assert!(errs(json!({"create": "Payment", "line": {"entity": "Allocation", "fill": {"amount": "1"}, "copy": {"amount": "amount"}}})).contains("both filled and copied"));
    let mut c = base.clone();
    c["entities"]["Invoice"]["create_from"] = json!({"Bad Name": {"create": "Payment"}});
    assert!(create_from::check(&c).join("\n").contains("must match [a-z]"));
    // the whole contract check runs it
    assert!(changes::parse_and_check(&CONTRACT.replace("create: Payment\n        fill: {customer: customer}\n", "create: Nope\n")).is_err());
}

#[test]
fn create_from_change_review_names_who_gets_each_button() {
    let new: Value = serde_yaml::from_str(CONTRACT).unwrap();
    let mut old = new.clone();
    old["entities"]["Invoice"].as_object_mut().unwrap().remove("create_from");
    let roles: Vec<String> = ["clerk", "viewer"].iter().map(|s| s.to_string()).collect();
    let lines: Vec<String> = create_from::review(&old, &new, &roles).iter().map(|l| l["text"].as_str().unwrap().to_string()).collect();
    assert!(lines.contains(&"Add button record_payment on Invoice (starts a Payment with one Allocation)".to_string()), "{lines:?}");
    assert!(lines.contains(&"Role clerk gets the button for button record_payment on Invoice".to_string()));
    assert!(lines.contains(&"Role viewer gets nothing (withheld) for button record_payment on Invoice".to_string()));
    assert!(lines.contains(&"Role clerk gets nothing (withheld) for button bonus on Invoice".to_string()));
    let back: Vec<String> = create_from::review(&new, &old, &roles).iter().map(|l| l["text"].as_str().unwrap().to_string()).collect();
    assert!(back.contains(&"Remove button record_payment from Invoice".to_string()));
}
