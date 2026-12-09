//! The warehouse template (`templates/wms`): it passes the contract check, is
//! offered in the gallery, and its stock ledger holds on a real database: a
//! receipt and a putaway post through a batch, a move without its postings is
//! refused, and stock cannot go below zero.
use crate::test_support::{self, who};
use keelson_core::auth::{Actor, Scope};
use keelson_core::db::Db;
use keelson_core::{handle, template_list, template_text, users};
use serde_json::{json, Value};

type Res = Result<Value, (u16, String, String)>;
fn call(db: &Db, c: &Value, a: &Actor, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, a, method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn post(db: &Db, c: &Value, a: &Actor, ent: &str, body: Value) -> String {
    call(db, c, a, "POST", &format!("records/{}", ent), body).unwrap_or_else(|e| panic!("{} {:?}", ent, e))["id"].as_str().unwrap().to_string()
}
fn batch(db: &Db, c: &Value, a: &Actor, ops: Value) -> Result<(u16, Value), (u16, String, String)> {
    keelson_core::parts::batch(db, c, a, &json!({ "operations": ops }).to_string()).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn on_hand(db: &Db, c: &Value, a: &Actor, id: &str) -> f64 {
    call(db, c, a, "GET", &format!("records/BinStock/{}", id), json!({})).unwrap()["on_hand"].as_f64().unwrap_or(0.0)
}

#[test]
fn the_warehouse_template_is_offered_and_its_ledger_holds() {
    let items = template_list()["items"].as_array().unwrap().clone();
    assert!(items.iter().any(|t| t["id"] == "wms" && t["title"] == "Warehouse"), "{:?}", items);
    let (db, c) = test_support::open(&template_text("wms").unwrap());
    users::ensure(&db).unwrap();
    for n in ["admin", "rina"] {
        users::create(&db, n, "a long password 1", Scope::Use).unwrap();
    }
    let admin = who("admin", &["manager"]);
    let rina = who("rina", &["receiver"]);
    let wh = post(&db, &c, &admin, "Warehouse", json!({"code": "SHA", "name": "Shah Alam DC"}));
    let dz = post(&db, &c, &admin, "Zone", json!({"warehouse": wh, "code": "DOCK", "kind": "RECEIVING"}));
    let pz = post(&db, &c, &admin, "Zone", json!({"warehouse": wh, "code": "P", "kind": "PICKING"}));
    let db1 = post(&db, &c, &admin, "Bin", json!({"zone": dz, "code": "DOCK-01"}));
    let pb1 = post(&db, &c, &admin, "Bin", json!({"zone": pz, "code": "P-01"}));
    let pr = post(&db, &c, &admin, "Product", json!({"sku": "WID-100", "name": "Widget", "barcode": "955001", "unit_cost": 10}));
    let sup = post(&db, &c, &admin, "Supplier", json!({"name": "S"}));
    let dock = post(&db, &c, &rina, "BinStock", json!({"product": pr, "bin": db1}));
    let face = post(&db, &c, &rina, "BinStock", json!({"product": pr, "bin": pb1}));
    // receive 50 onto the dock: receipt, line and movement in one step
    let (s, r) = batch(&db, &c, &rina, json!([
        {"method": "POST", "path": "/api/v1/records/Receipt", "body": {"supplier": sup, "warehouse": wh}, "ref": "r"},
        {"method": "POST", "path": "/api/v1/records/ReceiptLine", "body": {"receipt": "$r.id", "product": pr, "expected_qty": 50}, "ref": "l"},
        {"method": "POST", "path": "/api/v1/records/StockMovement", "body": {"bin_stock": dock, "qty": 50, "kind": "RECEIPT", "receipt_line": "$l.id"}}]))
    .unwrap();
    assert_eq!(s, 200, "{}", r);
    assert_eq!(on_hand(&db, &c, &rina, &dock), 50.0);
    // a putaway confirmed without its postings is refused by the guard
    let t = post(&db, &c, &rina, "StockTransfer", json!({"from_stock": dock, "to_stock": face, "qty": 40}));
    let e = call(&db, &c, &rina, "PATCH", &format!("records/StockTransfer/{}", t), json!({"status": "DONE", "scanned_bin": "P-01"})).unwrap_err();
    assert_eq!(e.0, 422, "{:?}", e);
    // with them, in one step
    let (s, r) = batch(&db, &c, &rina, json!([
        {"method": "POST", "path": "/api/v1/records/StockMovement", "body": {"bin_stock": dock, "qty": -40, "kind": "PUTAWAY", "transfer": t}},
        {"method": "POST", "path": "/api/v1/records/StockMovement", "body": {"bin_stock": face, "qty": 40, "kind": "PUTAWAY", "transfer": t}},
        {"method": "PATCH", "path": format!("/api/v1/records/StockTransfer/{}", t), "body": {"status": "DONE", "scanned_bin": "P-01"}}]))
    .unwrap();
    assert_eq!(s, 200, "{}", r);
    assert_eq!((on_hand(&db, &c, &rina, &dock), on_hand(&db, &c, &rina, &face)), (10.0, 40.0));
    // the dock holds 10: a putaway of 20 more cannot take it below zero
    let t2 = post(&db, &c, &rina, "StockTransfer", json!({"from_stock": dock, "to_stock": face, "qty": 20}));
    let refused = batch(&db, &c, &rina, json!([
        {"method": "POST", "path": "/api/v1/records/StockMovement", "body": {"bin_stock": dock, "qty": -20, "kind": "PUTAWAY", "transfer": t2}},
        {"method": "POST", "path": "/api/v1/records/StockMovement", "body": {"bin_stock": face, "qty": 20, "kind": "PUTAWAY", "transfer": t2}}]));
    assert!(refused.as_ref().map(|(s, _)| *s >= 400).unwrap_or(true), "{:?}", refused);
    assert_eq!((on_hand(&db, &c, &rina, &dock), on_hand(&db, &c, &rina, &face)), (10.0, 40.0), "nothing kept");
}
