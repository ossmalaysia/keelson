//! The warehouse template (`templates/wms`): it passes the contract check, is
//! offered in the gallery, and its stock ledger holds on a real database.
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
fn mcp_tool(app: &mut keelson_core::App, actor: &Actor, name: &str, arguments: Value) -> Value {
    keelson_core::mcp::handle(app, actor, &json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}
    })).unwrap()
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
    let wh = post(&db, &c, &admin, "Warehouse", json!({"code": "BRI", "name": "Brindle Depot"}));
    let dz = post(&db, &c, &admin, "Zone", json!({"warehouse": wh, "code": "DOCK", "kind": "RECEIVING"}));
    let pz = post(&db, &c, &admin, "Zone", json!({"warehouse": wh, "code": "P", "kind": "PICKING"}));
    let db1 = post(&db, &c, &admin, "Bin", json!({"zone": dz, "code": "DOCK-01"}));
    let pb1 = post(&db, &c, &admin, "Bin", json!({"zone": pz, "code": "P-01"}));
    let pr = post(&db, &c, &admin, "Product", json!({"sku": "WID-100", "name": "Widget", "barcode": "955001", "unit_cost": 10}));
    let sup = post(&db, &c, &admin, "Supplier", json!({"name": "S"}));
    let dock = post(&db, &c, &rina, "BinStock", json!({"product": pr, "bin": db1}));
    let face = post(&db, &c, &rina, "BinStock", json!({"product": pr, "bin": pb1}));
    let receipt = post(&db, &c, &rina, "Receipt", json!({"supplier": sup, "warehouse": wh}));
    let line = post(&db, &c, &rina, "ReceiptLine", json!({"receipt": receipt, "product": pr, "expected_qty": 50}));
    let receipt_path = format!("records/Receipt/{receipt}");
    call(&db, &c, &rina, "PATCH", &receipt_path, json!({"status": "RECEIVING"})).unwrap();
    post(&db, &c, &rina, "StockMovement", json!({"bin_stock": dock, "qty": 50, "kind": "RECEIPT", "receipt_line": line}));
    call(&db, &c, &rina, "PATCH", &receipt_path, json!({"status": "RECEIVED"})).unwrap();
    let balances = || (on_hand(&db, &c, &rina, &dock), on_hand(&db, &c, &rina, &face));
    assert_eq!(balances(), (50.0, 0.0));
    let err = call(&db, &c, &rina, "POST", "records/StockMovement",
        json!({"bin_stock": dock, "qty": 1, "kind": "RECEIPT", "receipt_line": line})).unwrap_err();
    assert_eq!(err.1, "record_locked", "{err:?}");

    let ledger = || call(&db, &c, &rina, "GET", "records/StockMovement", Value::Null).unwrap();
    for (kind, qty, movement, expected) in [
        ("PUTAWAY", 30.0, "PUTAWAY", (20.0, 30.0)),
        ("REPLENISH", 10.0, "TRANSFER", (10.0, 40.0)),
    ] {
        let id = post(&db, &c, &rina, "StockTransfer", json!({"from_stock": dock, "to_stock": face, "qty": qty, "kind": kind}));
        let path = format!("records/StockTransfer/{id}");
        let before = balances();
        let err = call(&db, &c, &rina, "PATCH", &path, json!({"status": "DONE", "scanned_bin": "DOCK-01"})).unwrap_err();
        assert_eq!(err.1, "guard_failed", "{err:?}");
        assert_eq!(balances(), before);
        let confirm = json!({"status": "DONE", "scanned_bin": "P-01"});
        let done = call(&db, &c, &rina, "PATCH", &path, confirm.clone()).unwrap();
        assert_eq!(done["status"], "DONE");
        assert_eq!(done["done_by"], "rina");
        assert_eq!(call(&db, &c, &rina, "PATCH", &path, confirm).unwrap_err().1, "record_locked");
        assert_eq!(balances(), expected);
        let entries = ledger();
        let legs: Vec<_> = entries["items"].as_array().unwrap().iter().filter(|m| m["transfer"] == id).collect();
        assert_eq!(legs.len(), 2, "{legs:?}");
        for (stock, signed_qty) in [(&dock, -qty), (&face, qty)] {
            let leg = legs.iter().find(|m| m["bin_stock"] == *stock).unwrap();
            assert_eq!(leg["qty"].as_f64(), Some(signed_qty));
            assert_eq!(leg["kind"], movement);
            assert_eq!(leg["posted_by"], "rina");
            assert!(leg["posted_at"].is_string());
            let err = call(&db, &c, &test_support::root(), "DELETE",
                &format!("records/StockMovement/{}", leg["id"].as_str().unwrap()), Value::Null).unwrap_err();
            assert_eq!(err.1, "record_locked", "{err:?}");
        }
        let err = call(&db, &c, &rina, "POST", "records/StockMovement",
            json!({"transfer": id, "bin_stock": face, "qty": qty, "kind": movement})).unwrap_err();
        assert_eq!(err.1, "record_locked", "{err:?}");
    }

    let id = post(&db, &c, &rina, "StockTransfer", json!({"from_stock": dock, "to_stock": face, "qty": 20}));
    let path = format!("records/StockTransfer/{id}");
    let err = call(&db, &c, &rina, "PATCH", &path, json!({"status": "DONE", "scanned_bin": "P-01"})).unwrap_err();
    assert_eq!(err.0, 422, "{err:?}");
    assert!(err.2.contains("Not enough stock"), "{err:?}");
    assert_eq!(call(&db, &c, &rina, "GET", &path, Value::Null).unwrap()["status"], "OPEN");
    assert_eq!(balances(), (10.0, 40.0));
    assert_eq!(ledger()["total"], 5);

    // Force the destination leg to fail after the source leg has been written.
    let mut limited = c.clone();
    limited["entities"]["BinStock"]["invariants"].as_array_mut().unwrap().push(json!({
        "id": "face_capacity", "expr": "bin_code != 'P-01' || on_hand <= 40", "message": "Pick face is full"
    }));
    let id = post(&db, &c, &rina, "StockTransfer", json!({"from_stock": dock, "to_stock": face, "qty": 1}));
    let path = format!("records/StockTransfer/{id}");
    let err = call(&db, &limited, &rina, "PATCH", &path, json!({"status": "DONE", "scanned_bin": "P-01"})).unwrap_err();
    assert!(err.2.contains("Pick face is full"), "{err:?}");
    assert_eq!(call(&db, &c, &rina, "GET", &path, Value::Null).unwrap()["status"], "OPEN");
    assert_eq!(balances(), (10.0, 40.0));
    assert_eq!(ledger()["total"], 5);
}

/// A product picked by lot takes the earliest expiry first (FEFO) or the
/// oldest received first (FIFO); skipping an older free lot needs a reason.
/// A product picked from any bin is not held to an order.
#[test]
fn picks_take_the_earliest_expiry_or_the_oldest_lot_first() {
    let (db, c) = test_support::open(&template_text("wms").unwrap());
    users::ensure(&db).unwrap();
    for n in ["admin", "rina", "sam"] {
        users::create(&db, n, "a long password 1", Scope::Use).unwrap();
    }
    let admin = who("admin", &["manager"]);
    let rina = who("rina", &["receiver"]);
    let sam = who("sam", &["supervisor"]);
    let wh = post(&db, &c, &admin, "Warehouse", json!({"code": "BRI", "name": "Brindle Depot"}));
    let pz = post(&db, &c, &admin, "Zone", json!({"warehouse": wh, "code": "P", "kind": "PICKING"}));
    let a = post(&db, &c, &admin, "Bin", json!({"zone": pz, "code": "P-01"}));
    let b = post(&db, &c, &admin, "Bin", json!({"zone": pz, "code": "P-02"}));
    let milk = post(&db, &c, &admin, "Product", json!({"sku": "MLK-1L", "name": "Milk 1L", "pick_rule": "FEFO"}));
    let tile = post(&db, &c, &admin, "Product", json!({"sku": "TIL-30", "name": "Tile 30cm", "pick_rule": "FIFO"}));
    let bolt = post(&db, &c, &admin, "Product", json!({"sku": "BLT-M8", "name": "Bolt M8"}));
    let sup = post(&db, &c, &admin, "Supplier", json!({"name": "S"}));
    let cu = post(&db, &c, &admin, "Customer", json!({"name": "Fallow Workshop"}));
    // a product picked by lot needs its lot, and its expiry or received date
    let refused = |body: Value, want: &str| {
        let e = call(&db, &c, &rina, "POST", "records/BinStock", body).unwrap_err();
        assert!(e.2.contains(want), "{:?}", e);
    };
    refused(json!({"product": milk, "bin": a}), "give the lot number");
    refused(json!({"product": milk, "bin": a, "lot": "L1"}), "give the lot's expiry date");
    refused(json!({"product": tile, "bin": a, "lot": "T1"}), "give the date the lot was received");
    let late = post(&db, &c, &rina, "BinStock", json!({"product": milk, "bin": a, "lot": "L-0301", "expiry": "2027-03-01"}));
    let soon = post(&db, &c, &rina, "BinStock", json!({"product": milk, "bin": b, "lot": "L-0115", "expiry": "2027-01-15"}));
    let new = post(&db, &c, &rina, "BinStock", json!({"product": tile, "bin": a, "lot": "T-1201", "received_on": "2026-12-01"}));
    let old = post(&db, &c, &rina, "BinStock", json!({"product": tile, "bin": b, "lot": "T-1102", "received_on": "2026-11-02"}));
    let b1 = post(&db, &c, &rina, "BinStock", json!({"product": bolt, "bin": a}));
    let b2 = post(&db, &c, &rina, "BinStock", json!({"product": bolt, "bin": b}));
    for (stock, product) in [(&late, &milk), (&soon, &milk), (&new, &tile), (&old, &tile), (&b1, &bolt), (&b2, &bolt)] {
        let receipt = post(&db, &c, &rina, "Receipt", json!({"supplier": sup, "warehouse": wh}));
        let line = post(&db, &c, &rina, "ReceiptLine", json!({"receipt": receipt, "product": product, "expected_qty": 10}));
        call(&db, &c, &rina, "PATCH", &format!("records/Receipt/{receipt}"), json!({"status": "RECEIVING"})).unwrap();
        post(&db, &c, &rina, "StockMovement", json!({"bin_stock": stock, "qty": 10, "kind": "RECEIPT", "receipt_line": line}));
    }
    let order = post(&db, &c, &sam, "OutboundOrder", json!({"customer": cu, "warehouse": wh}));
    let line = |product: &str, qty: u32| post(&db, &c, &sam, "OrderLine", json!({"order": order, "product": product, "qty": qty}));
    let (milk_line, tile_line, bolt_line) = (line(&milk, 14), line(&tile, 4), line(&bolt, 4));
    let pick = |stock: &str, line: &str, qty: u32, reason: Option<&str>| {
        call(&db, &c, &sam, "POST", "records/PickTask", json!({"order": order, "order_line": line, "bin_stock": stock, "qty": qty, "skip_reason": reason}))
    };
    let skipped = |r: Res| assert!(r.as_ref().unwrap_err().2.contains("An older lot of this product is free"), "{:?}", r);
    // FEFO: the later expiry is refused while the earlier one is free; once that is all reserved, the later one is next
    skipped(pick(&late, &milk_line, 4, None));
    pick(&soon, &milk_line, 10, None).unwrap();
    pick(&late, &milk_line, 4, None).unwrap();
    // FIFO: the newer lot is refused, unless a reason is given
    skipped(pick(&new, &tile_line, 2, None));
    let p = pick(&new, &tile_line, 2, Some("Customer asked for the new batch")).unwrap();
    assert_eq!(p["oldest_first"], json!(false));
    assert_eq!(pick(&old, &tile_line, 2, None).unwrap()["oldest_first"], json!(true));
    // any bin: no order
    pick(&b1, &bolt_line, 2, None).unwrap();
    pick(&b2, &bolt_line, 2, None).unwrap();
    // a transfer keeps lots apart
    let e = call(&db, &c, &rina, "POST", "records/StockTransfer", json!({"from_stock": old, "to_stock": new, "qty": 1})).unwrap_err();
    assert!(e.2.contains("same lot"), "{:?}", e);
}

#[test]
fn creates_review_warehouse_approval_postings_are_owned_by_the_moves() {
    let c = keelson_core::changes::parse_and_check(&template_text("wms").unwrap()).unwrap();
    let transitions = |ent: &str| c["entities"][ent]["lifecycle"]["transitions"].as_array().unwrap();
    let post = |ent: &str| transitions(ent).iter().find(|m| m["name"] == "post").unwrap();
    let submit = transitions("Adjustment").iter().find(|m| m["name"] == "submit").unwrap();
    let movement = &c["entities"]["StockMovement"];
    let matching_rules = movement["invariants"].as_array().unwrap().iter()
        .filter(|r| ["receipt_matches", "transfer_matches", "pick_matches"].contains(&r["id"].as_str().unwrap_or(""))).count();
    assert_eq!(
        (post("Adjustment")["creates"][0]["entity"].as_str(), post("CycleCount")["creates"][0]["for_each"]["entity"].as_str(),
         submit["set"]["requested_by"].as_str(), movement["fields"]["adjustment"]["part_of"].as_bool(),
         movement["fields"]["count_line"]["part_of"].as_bool(), matching_rules),
        (Some("StockMovement"), Some("CountLine"), Some("current_owner"), Some(true), Some(true), 3),
    );
}

fn approval_stock() -> (keelson_core::App, String, String, String, String) {
    let (db, c) = test_support::open(&template_text("wms").unwrap());
    users::ensure(&db).unwrap();
    for name in ["nemi", "tavi", "vesa"] {
        users::create(&db, name, "a long password 1", Scope::Use).unwrap();
    }
    let manager = who("vesa", &["manager"]);
    let receiver = who("nemi", &["receiver"]);
    let wh = post(&db, &c, &manager, "Warehouse", json!({"code": "WH-A", "name": "Brindle Depot"}));
    let zone = post(&db, &c, &manager, "Zone", json!({"warehouse": wh, "code": "ZA"}));
    let a = post(&db, &c, &manager, "Bin", json!({"zone": zone, "code": "A-01"}));
    let b = post(&db, &c, &manager, "Bin", json!({"zone": zone, "code": "A-02"}));
    let product = post(&db, &c, &manager, "Product", json!({"sku": "SP-1", "name": "Spindle", "unit_cost": 5}));
    let supplier = post(&db, &c, &manager, "Supplier", json!({"name": "Thimble Supply"}));
    let bin = post(&db, &c, &receiver, "BinStock", json!({"bin": a, "product": product}));
    let other = post(&db, &c, &receiver, "BinStock", json!({"bin": b, "product": product}));
    let receipt = post(&db, &c, &receiver, "Receipt", json!({"warehouse": wh, "supplier": supplier}));
    let line = post(&db, &c, &receiver, "ReceiptLine", json!({"receipt": receipt, "product": product, "expected_qty": 20}));
    call(&db, &c, &receiver, "PATCH", &format!("records/Receipt/{receipt}"), json!({"status": "RECEIVING"})).unwrap();
    post(&db, &c, &receiver, "StockMovement", json!({"bin_stock": bin, "qty": 20, "kind": "RECEIPT", "receipt_line": line}));
    let app = keelson_core::App { db, contract: c, contract_path: String::new(), throttle: Default::default(), files: None };
    (app, zone, bin, other, line)
}

fn order_for_receipt_product(app: &keelson_core::App, supervisor: &Actor, receipt_line: &str, qty: u32) -> (String, String) {
    let (db, c) = (&app.db, &app.contract);
    let seed = call(db, c, supervisor, "GET", &format!("records/ReceiptLine/{receipt_line}"), Value::Null).unwrap();
    let receipt = call(db, c, supervisor, "GET", &format!("records/Receipt/{}", seed["receipt"].as_str().unwrap()), Value::Null).unwrap();
    let customer = post(db, c, supervisor, "Customer", json!({"name": "Fallow Workshop"}));
    let order = post(db, c, supervisor, "OutboundOrder", json!({"warehouse": receipt["warehouse"], "customer": customer}));
    let line = post(db, c, supervisor, "OrderLine", json!({"order": order, "product": seed["product"], "qty": qty}));
    (order, line)
}

#[test]
fn warehouse_full_and_short_picks_post_once_when_confirmed() {
    let (app, _, bin, other, seed_line) = approval_stock();
    let (db, c) = (&app.db, &app.contract);
    let picker = who("tavi", &["picker"]);
    let supervisor = who("vesa", &["supervisor"]);
    let (order, line) = order_for_receipt_product(&app, &supervisor, &seed_line, 20);
    call(db, c, &supervisor, "PATCH", &format!("records/OutboundOrder/{order}"), json!({"status": "RELEASED"})).unwrap();
    let task = |qty| post(db, c, &supervisor, "PickTask",
        json!({"order": order, "order_line": line, "bin_stock": bin, "qty": qty, "assigned_to": picker.name}));
    let full = task(6);
    let short = task(14);
    let other_picker = who("luro", &["picker"]);
    assert_eq!(call(db, c, &other_picker, "GET", &format!("records/PickTask/{full}"), Value::Null).unwrap_err().0, 404);
    let read_stock = || call(db, c, &supervisor, "GET", &format!("records/BinStock/{bin}"), Value::Null).unwrap();
    assert_eq!(read_stock()["available"].as_f64(), Some(0.0));
    let transfer = post(db, c, &supervisor, "StockTransfer", json!({"from_stock": bin, "to_stock": other, "qty": 1}));
    let err = call(db, c, &supervisor, "PATCH", &format!("records/StockTransfer/{transfer}"),
        json!({"status": "DONE", "scanned_bin": "A-02"})).unwrap_err();
    assert!(err.2.contains("Not enough unreserved stock"), "{err:?}");
    assert_eq!(on_hand(db, c, &supervisor, &other), 0.0);

    let full_path = format!("records/PickTask/{full}");
    for bad in [
        json!({"status": "PICKED", "scanned_bin": "A-02", "scanned_item": "SP-1", "picked_qty": 6}),
        json!({"status": "PICKED", "scanned_bin": "A-01", "scanned_item": "SP-2", "picked_qty": 6}),
        json!({"status": "PICKED", "scanned_bin": "A-01", "picked_qty": 6}),
        json!({"status": "PICKED", "scanned_bin": "A-01", "scanned_item": "SP-1", "picked_qty": 7}),
        json!({"status": "PICKED", "scanned_bin": "A-01", "scanned_item": "SP-1", "picked_qty": 5}),
    ] {
        assert_eq!(call(db, c, &picker, "PATCH", &full_path, bad).unwrap_err().1, "guard_failed");
    }
    assert_eq!(on_hand(db, c, &picker, &bin), 20.0);
    assert_eq!(call(db, c, &picker, "GET", &full_path, Value::Null).unwrap()["status"], "OPEN");

    for (id, actor, qty, reason, balance, reserved) in [
        (&full, &picker, 6.0, None, 14.0, 14.0),
        (&short, &supervisor, 5.0, Some("Crushed carton"), 9.0, 0.0),
    ] {
        let path = format!("records/PickTask/{id}");
        let confirm = json!({"status": "PICKED", "scanned_bin": "A-01", "scanned_item": "SP-1", "picked_qty": qty, "short_reason": reason});
        let picked = call(db, c, actor, "PATCH", &path, confirm.clone()).unwrap();
        assert_eq!(picked["status"], "PICKED");
        assert_eq!(picked["picked_by"], actor.name);
        for reader in [&other_picker, &who("nemi", &["receiver"]), &who("robot", &["ops_bot"])] {
            assert_eq!(call(db, c, reader, "GET", &path, Value::Null).unwrap()["status"], "PICKED");
        }
        assert_eq!(call(db, c, actor, "PATCH", &path, confirm).unwrap_err().1, "record_locked");
        let stock = read_stock();
        assert_eq!((stock["on_hand"].as_f64(), stock["reserved"].as_f64()), (Some(balance), Some(reserved)));
        let ledger = call(db, c, actor, "GET", "records/StockMovement", Value::Null).unwrap();
        let entries: Vec<_> = ledger["items"].as_array().unwrap().iter().filter(|m| m["pick_task"] == *id).collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        let entry = entries[0];
        assert_eq!(entry["kind"], "PICK");
        assert_eq!(entry["bin_stock"], bin);
        assert_eq!(entry["qty"].as_f64(), Some(-qty));
        assert_eq!(entry["posted_by"], actor.name);
        assert!(entry["posted_at"].is_string());
        let err = call(db, c, actor, "POST", "records/StockMovement",
            json!({"pick_task": id, "bin_stock": bin, "qty": -qty, "kind": "PICK"})).unwrap_err();
        assert_eq!(err.1, "record_locked", "{err:?}");
        let err = call(db, c, &test_support::root(), "PATCH",
            &format!("records/StockMovement/{}", entry["id"].as_str().unwrap()), json!({"qty": -1})).unwrap_err();
        assert_eq!(err.1, "record_locked", "{err:?}");
    }
    let line = call(db, c, &supervisor, "GET", &format!("records/OrderLine/{line}"), Value::Null).unwrap();
    assert_eq!(line["picked_qty"].as_f64(), Some(11.0));
}

#[test]
fn warehouse_legacy_postings_prevent_confirmation_and_cancellation() {
    let (app, _, bin, other, seed_line) = approval_stock();
    let (db, c) = (&app.db, &app.contract);
    let receiver = who("nemi", &["receiver"]);
    let supervisor = who("vesa", &["supervisor"]);
    let mut legacy = c.clone();
    for (entity, removed) in [
        ("StockMovement", &["transfer_matches", "pick_matches"][..]),
        ("Receipt", &["stock_requires_receiving"][..]),
    ] {
        legacy["entities"][entity]["invariants"].as_array_mut().unwrap()
            .retain(|r| !removed.contains(&r["id"].as_str().unwrap()));
    }

    for (dest, qty) in [(&bin, -2), (&other, 2)] {
        let id = post(db, c, &receiver, "StockTransfer", json!({"from_stock": bin, "to_stock": other, "qty": 2}));
        post(db, &legacy, &receiver, "StockMovement", json!({"kind": "PUTAWAY", "bin_stock": dest, "qty": qty, "transfer": id}));
        let path = format!("records/StockTransfer/{id}");
        for status in ["DONE", "CANCELLED"] {
            let err = call(db, c, &receiver, "PATCH", &path, json!({"status": status, "scanned_bin": "A-02"})).unwrap_err();
            assert_eq!(err.1, "guard_failed", "{err:?}");
        }
        assert_eq!(call(db, c, &receiver, "GET", &path, Value::Null).unwrap()["status"], "OPEN");
    }

    let (order, line) = order_for_receipt_product(&app, &supervisor, &seed_line, 4);
    let id = post(db, c, &supervisor, "PickTask", json!({"order": order, "order_line": line, "bin_stock": bin, "qty": 4}));
    post(db, &legacy, &supervisor, "StockMovement", json!({"kind": "PICK", "bin_stock": bin, "qty": -1, "pick_task": id}));
    let path = format!("records/PickTask/{id}");
    for request in [
        json!({"status": "PICKED", "scanned_bin": "A-01", "scanned_item": "SP-1", "picked_qty": 4}),
        json!({"status": "CANCELLED"}),
    ] {
        assert_eq!(call(db, c, &supervisor, "PATCH", &path, request).unwrap_err().1, "guard_failed");
    }
    assert_eq!(call(db, c, &supervisor, "GET", &path, Value::Null).unwrap()["status"], "OPEN");

    let seed = call(db, c, &receiver, "GET", &format!("records/ReceiptLine/{seed_line}"), Value::Null).unwrap();
    let receipt = call(db, c, &receiver, "GET", &format!("records/Receipt/{}", seed["receipt"].as_str().unwrap()), Value::Null).unwrap();
    let id = post(db, c, &receiver, "Receipt", json!({"warehouse": receipt["warehouse"], "supplier": receipt["supplier"]}));
    let line = post(db, c, &receiver, "ReceiptLine", json!({"receipt": id, "product": seed["product"], "expected_qty": 1}));
    post(db, &legacy, &receiver, "StockMovement", json!({"kind": "RECEIPT", "bin_stock": other, "qty": 1, "receipt_line": line}));
    let path = format!("records/Receipt/{id}");
    assert_eq!(call(db, c, &receiver, "PATCH", &path, json!({"status": "CANCELLED"})).unwrap_err().1, "invariant_failed");
    call(db, c, &receiver, "PATCH", &path, json!({"status": "RECEIVING"})).unwrap();
    call(db, c, &receiver, "PATCH", &path, json!({"status": "RECEIVED"})).unwrap();
    assert_eq!((on_hand(db, c, &receiver, &bin), on_hand(db, c, &receiver, &other)), (17.0, 3.0));
}

#[test]
fn warehouse_batch_cannot_attach_manual_postings_to_confirmation() {
    let (app, _, bin, other, seed_line) = approval_stock();
    let (db, c) = (&app.db, &app.contract);
    let supervisor = who("vesa", &["supervisor"]);
    let (order, line) = order_for_receipt_product(&app, &supervisor, &seed_line, 4);
    let pick = post(db, c, &supervisor, "PickTask", json!({"order": order, "order_line": line, "bin_stock": bin, "qty": 4}));
    let transfer = post(db, c, &supervisor, "StockTransfer", json!({"from_stock": bin, "to_stock": other, "qty": 3}));
    for (path, movement, confirm) in [
        (format!("/api/v1/records/PickTask/{pick}"),
            json!({"kind": "PICK", "bin_stock": bin, "qty": -4, "pick_task": pick}),
            json!({"status": "PICKED", "scanned_bin": "A-01", "scanned_item": "SP-1", "picked_qty": 4})),
        (format!("/api/v1/records/StockTransfer/{transfer}"),
            json!({"kind": "PUTAWAY", "bin_stock": other, "qty": 3, "transfer": transfer}),
            json!({"status": "DONE", "scanned_bin": "A-02"})),
    ] {
        let (status, body) = batch(db, c, &supervisor, json!([
            {"method": "POST", "path": "/api/v1/records/StockMovement", "body": movement},
            {"method": "PATCH", "path": path, "body": confirm},
        ])).unwrap();
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], "guard_failed", "{body}");
        assert_eq!(handle(db, c, &supervisor, "GET", &path, "").unwrap().1["status"], "OPEN");
    }
    assert_eq!((on_hand(db, c, &supervisor, &bin), on_hand(db, c, &supervisor, &other)), (20.0, 0.0));
}

#[test]
fn warehouse_manual_postings_respect_document_state() {
    let receiver = who("nemi", &["receiver"]);
    let supervisor = who("vesa", &["supervisor"]);
    let mut failures = Vec::new();
    for (role, actor) in [
        ("receiver", receiver.clone()),
        ("picker", who("tavi", &["picker"])),
        ("supervisor", supervisor.clone()),
    ] {
        for via_batch in [false, true] {
            let (mut app, _, bin, other, seed_line) = approval_stock();
            let read = |app: &keelson_core::App, path: &str| {
                call(&app.db, &app.contract, &receiver, "GET", path, Value::Null).unwrap()
            };
            let seed = read(&app, &format!("records/ReceiptLine/{seed_line}"));
            let receipt = read(&app, &format!("records/Receipt/{}", seed["receipt"].as_str().unwrap()));
            let stock = |app: &keelson_core::App, id: &str| on_hand(&app.db, &app.contract, &receiver, id);
            let surface = if via_batch { "batch" } else { "REST" };
            let mut check = |app: &mut keelson_core::App, case: &str, method: &str, path: &str, body: Value, allowed: bool| {
                let path = format!("/api/v1/{path}");
                let response = if via_batch {
                    let batch = json!({"operations": [{"method": method, "path": path, "body": body}]});
                    keelson_core::route(app, &actor, "POST", "/api/v1/batch", &batch.to_string())
                } else {
                    keelson_core::route(app, &actor, method, &path, &body.to_string())
                };
                let (status, error) = match response {
                    Ok((status, body)) => (status, body["error"]["code"].as_str().unwrap_or("").to_owned()),
                    Err((status, code, _, _)) => (status, code.to_owned()),
                };
                let succeeded = status < 300;
                let result = format!("{role} {surface} {case}: {status} {error}");
                println!("{result}");
                if succeeded != allowed {
                    failures.push(result);
                }
                succeeded
            };

            for (kind, movement) in [("PUTAWAY", "PUTAWAY"), ("REPLENISH", "TRANSFER")] {
                for (direction, dest, qty) in [("inbound", &other, 2.0), ("outbound", &bin, -2.0)] {
                    let transfer = post(&app.db, &app.contract, &receiver, "StockTransfer",
                        json!({"from_stock": bin, "to_stock": other, "qty": 2, "kind": kind}));
                    let path = format!("records/StockTransfer/{transfer}");
                    let before = stock(&app, dest);
                    let posted = check(&mut app, &format!("{movement} {direction} alone"), "POST", "records/StockMovement",
                        json!({"kind": movement, "bin_stock": dest, "qty": qty, "transfer": transfer}), false);
                    assert_eq!(read(&app, &path)["status"], "OPEN");
                    assert_eq!(stock(&app, dest), before + if posted { qty } else { 0.0 });
                    check(&mut app, &format!("cancel after {movement} {direction} attempt"), "PATCH", &path,
                        json!({"status": "CANCELLED"}), role != "picker" && !posted);
                }
            }

            let (order, line) = order_for_receipt_product(&app, &supervisor, &seed_line, 4);
            let pick = post(&app.db, &app.contract, &supervisor, "PickTask",
                json!({"order": order, "order_line": line, "bin_stock": bin, "qty": 4}));
            let before = stock(&app, &bin);
            let posted = check(&mut app, "PICK left OPEN", "POST", "records/StockMovement",
                json!({"kind": "PICK", "bin_stock": bin, "qty": -2, "pick_task": pick}), false);
            let path = format!("records/PickTask/{pick}");
            assert_eq!(call(&app.db, &app.contract, &supervisor, "GET", &path, Value::Null).unwrap()["status"], "OPEN");
            assert_eq!(stock(&app, &bin), before - if posted { 2.0 } else { 0.0 });
            check(&mut app, "cancel after PICK attempt", "PATCH", &path, json!({"status": "CANCELLED"}), role == "supervisor" && !posted);

            let make_receipt = |app: &keelson_core::App| {
                let id = post(&app.db, &app.contract, &receiver, "Receipt",
                    json!({"warehouse": receipt["warehouse"], "supplier": receipt["supplier"]}));
                let line = post(&app.db, &app.contract, &receiver, "ReceiptLine",
                    json!({"receipt": id, "product": seed["product"], "expected_qty": 10}));
                (format!("records/Receipt/{id}"), line)
            };
            let (path, line) = make_receipt(&app);
            let body = |line: &str, qty: u32| json!({"kind": "RECEIPT", "bin_stock": other, "qty": qty, "receipt_line": line});
            let before = stock(&app, &other);
            let posted = check(&mut app, "RECEIPT left EXPECTED", "POST", "records/StockMovement", body(&line, 10), false);
            assert_eq!(read(&app, &path)["status"], "EXPECTED");
            let cancelled = check(&mut app, "cancel after EXPECTED receipt attempt", "PATCH", &path,
                json!({"status": "CANCELLED"}), role != "picker" && !posted);
            if cancelled {
                check(&mut app, "RECEIPT on CANCELLED", "POST", "records/StockMovement", body(&line, 1), false);
            }
            assert_eq!(stock(&app, &other), before + if posted { 10.0 } else { 0.0 });

            let (path, line) = make_receipt(&app);
            call(&app.db, &app.contract, &receiver, "PATCH", &path, json!({"status": "RECEIVING"})).unwrap();
            let before = stock(&app, &other);
            check(&mut app, "RECEIPT beyond 10% tolerance", "POST", "records/StockMovement", body(&line, 12), false);
            assert_eq!(stock(&app, &other), before);
            let posted = check(&mut app, "RECEIPT within 10% tolerance left RECEIVING", "POST", "records/StockMovement", body(&line, 11), true);
            assert_eq!(read(&app, &path)["status"], "RECEIVING");
            check(&mut app, "cancel RECEIVING receipt", "PATCH", &path, json!({"status": "CANCELLED"}), false);
            let line_path = format!("records/ReceiptLine/{line}");
            if posted {
                check(&mut app, "reduce expected quantity below tolerance after posting", "PATCH", &line_path,
                    json!({"expected_qty": 9}), false);
                check(&mut app, "delete receipt line after posting", "DELETE", &line_path, Value::Null, false);
                let target = post(&app.db, &app.contract, &receiver, "Receipt",
                    json!({"warehouse": receipt["warehouse"], "supplier": receipt["supplier"]}));
                check(&mut app, "move a posted line to an EXPECTED receipt", "PATCH", &line_path,
                    json!({"receipt": target}), false);
            }
            assert_eq!(stock(&app, &other), before + if posted { 11.0 } else { 0.0 });
        }
    }
    assert!(failures.is_empty(), "Unexpected posting or lifecycle results:\n{}", failures.join("\n"));
}

#[test]
fn warehouse_approval_is_the_only_way_to_post_an_adjustment_or_count() {
    let (mut app, zone, bin, other, _) = approval_stock();
    let receiver = who("nemi", &["receiver"]);
    let picker = who("tavi", &["picker"]);
    let supervisor = who("vesa", &["supervisor"]);
    let manager = who("luro", &["manager"]);
    let admin = Actor { name: "sovin".into(), owner: Some("sovin".into()), ..test_support::root() };
    users::create(&app.db, &manager.name, "a long password 1", Scope::Use).unwrap();
    users::create(&app.db, &admin.name, "a long password 1", Scope::Owner).unwrap();
    let make = |app: &keelson_core::App, a: &Actor, ent: &str, body| post(&app.db, &app.contract, a, ent, body);
    let read = |app: &keelson_core::App, a: &Actor, path: &str| call(&app.db, &app.contract, a, "GET", path, Value::Null);
    let change = |app: &keelson_core::App, a: &Actor, path: &str, body| call(&app.db, &app.contract, a, "PATCH", path, body);
    let draft = || json!({"bin_stock": bin, "qty": 2, "reason": "FOUND"});

    let adj = make(&app, &receiver, "Adjustment", draft());
    let adjustment = format!("records/Adjustment/{adj}");
    assert_eq!(read(&app, &receiver, &adjustment).unwrap()["requested_by"], "nemi");
    assert_eq!(read(&app, &picker, &adjustment).unwrap_err().0, 404);
    assert_eq!(change(&app, &receiver, &adjustment, json!({"requested_by": "tavi"})).unwrap_err().0, 403);
    assert_eq!(change(&app, &receiver, &adjustment, json!({"status": "SUBMITTED", "requested_by": "tavi"})).unwrap()["requested_by"], "nemi");
    assert_eq!(read(&app, &picker, &adjustment).unwrap_err().0, 404);
    assert_eq!(change(&app, &receiver, &adjustment, json!({"status": "POSTED"})).unwrap_err().0, 403);

    let count = make(&app, &supervisor, "CycleCount", json!({"zone": zone}));
    let count_path = format!("records/CycleCount/{count}");
    let line = make(&app, &supervisor, "CountLine", json!({"count": count, "bin_stock": bin}));
    let duplicate = call(&app.db, &app.contract, &supervisor, "POST", "records/CountLine", json!({"count": count, "bin_stock": bin})).unwrap_err();
    assert_eq!(duplicate.1, "not_unique", "{duplicate:?}");
    let matched = make(&app, &supervisor, "CountLine", json!({"count": count, "bin_stock": other}));
    change(&app, &picker, &count_path, json!({"status": "COUNTING"})).unwrap();
    change(&app, &picker, &format!("records/CountLine/{line}"), json!({"counted_qty": 25})).unwrap();
    change(&app, &picker, &format!("records/CountLine/{matched}"), json!({"counted_qty": 0})).unwrap();
    assert_eq!(change(&app, &picker, &count_path, json!({"status": "SUBMITTED", "counted_by": "nemi"})).unwrap()["counted_by"], "tavi");

    let adj_post = json!({"bin_stock": bin, "qty": 2, "kind": "ADJUSTMENT", "adjustment": adj});
    let count_post = json!({"bin_stock": bin, "qty": 5, "kind": "COUNT", "count": count, "count_line": line});
    for body in [&adj_post, &count_post] {
        for actor in [&receiver, &picker, &supervisor, &test_support::root()] {
            let refused = call(&app.db, &app.contract, actor, "POST", "records/StockMovement", body.clone()).unwrap_err();
            assert_eq!(refused.1, "invariant_failed", "{refused:?}");
        }
        let (status, refused) = batch(&app.db, &app.contract, &receiver, json!([
            {"method": "POST", "path": "/api/v1/records/StockMovement", "body": body}
        ])).unwrap();
        assert_eq!(status, 409, "{refused}");
        let refused = mcp_tool(&mut app, &picker, "create_record", json!({"entity": "StockMovement", "data": body}));
        assert_eq!(refused["result"]["isError"], true, "{refused}");
        assert!(refused.to_string().contains("posted only by"), "{refused}");
    }
    assert_eq!(on_hand(&app.db, &app.contract, &receiver, &bin), 20.0);
    assert_eq!(change(&app, &supervisor, &adjustment, json!({"status": "POSTED"})).unwrap()["approved_by"], "vesa");
    assert_eq!(on_hand(&app.db, &app.contract, &receiver, &bin), 22.0);
    assert_eq!(change(&app, &supervisor, &count_path, json!({"status": "POSTED"})).unwrap()["approved_by"], "vesa");
    assert_eq!(on_hand(&app.db, &app.contract, &receiver, &bin), 25.0);
    assert_eq!(on_hand(&app.db, &app.contract, &receiver, &other), 0.0);
    for path in [&adjustment, &count_path] {
        assert_eq!(change(&app, &supervisor, path, json!({"status": "POSTED"})).unwrap_err().0, 409);
    }
    let moves = read(&app, &receiver, "records/StockMovement").unwrap();
    let moves = moves["items"].as_array().unwrap();
    assert_eq!(moves.iter().filter(|m| m["kind"] == "ADJUSTMENT").count(), 1);
    assert_eq!(moves.iter().filter(|m| m["kind"] == "COUNT").count(), 1);

    let zero_variance_post = json!({"bin_stock": other, "qty": 1, "kind": "COUNT", "count": count, "count_line": matched});
    let mut refused_write = |actor: &Actor, method: &str, id: Option<&str>, body: &Value, parent: &str, via: &str| {
        let path = match id {
            Some(id) => format!("/api/v1/records/StockMovement/{id}"),
            None => "/api/v1/records/StockMovement".into(),
        };
        let (tool, args) = match method {
            "POST" => ("create_record", json!({"entity": "StockMovement", "data": body})),
            "PATCH" => ("update_record", json!({"entity": "StockMovement", "id": id, "data": body})),
            "DELETE" => ("delete_record", json!({"entity": "StockMovement", "id": id, "confirm": true})),
            _ => unreachable!(),
        };
        let (status, code, field) = if method == "POST" || actor.all_data {
            (409, "record_locked", Some(via))
        } else {
            (403, "not_allowed", None)
        };
        let context = format!("{} {method} with {parent} via {via}", actor.name);
        let check_stock = |app: &keelson_core::App, surface: &str| {
            assert_eq!(on_hand(&app.db, &app.contract, &receiver, &bin), 25.0, "{context} {surface}");
            assert_eq!(on_hand(&app.db, &app.contract, &receiver, &other), 0.0, "{context} {surface}");
        };

        let rest = keelson_core::route(&mut app, actor, method, &path, &body.to_string());
        let (actual_status, actual_code, message, actual_field) = rest.expect_err(&format!("{context} REST"));
        assert_eq!((actual_status, actual_code, actual_field.as_deref()), (status, code, field), "{context} REST: {message}");
        if code == "record_locked" {
            assert!(message.contains(&format!("{parent} is POSTED")), "{context} REST: {message}");
        }
        check_stock(&app, "REST");

        let operations = json!({"operations": [{"method": method, "path": path, "body": body}]});
        let (batch_status, response) = keelson_core::route(&mut app, actor, "POST", "/api/v1/batch", &operations.to_string()).unwrap();
        assert_eq!(batch_status, status, "{context} batch: {response}");
        assert_eq!(response["error"], json!({"code": code, "message": message, "field": field, "operation": 0}), "{context} batch");
        check_stock(&app, "batch");

        let response = mcp_tool(&mut app, actor, tool, args);
        assert_eq!(response["result"]["isError"], true, "{context} MCP: {response}");
        let error: Value = serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(error, json!({"code": code, "message": message, "field": field}), "{context} MCP");
        check_stock(&app, "MCP");
    };
    for actor in [&receiver, &picker, &supervisor, &manager, &admin] {
        refused_write(actor, "POST", None, &zero_variance_post, "CycleCount", "count_line");
        for (kind, body, parent, via) in [
            ("COUNT", &count_post, "CycleCount", "count_line"),
            ("ADJUSTMENT", &adj_post, "Adjustment", "adjustment"),
        ] {
            refused_write(actor, "POST", None, body, parent, via);
            let id = moves.iter().find(|m| m["kind"] == kind).unwrap()["id"].as_str().unwrap();
            refused_write(actor, "PATCH", Some(id), &json!({"qty": 1}), parent, via);
            refused_write(actor, "DELETE", Some(id), &Value::Null, parent, via);
        }
    }

    let own = make(&app, &supervisor, "Adjustment", draft());
    let own = format!("records/Adjustment/{own}");
    assert_eq!(change(&app, &supervisor, &own, json!({"status": "SUBMITTED", "requested_by": "nemi"})).unwrap()["requested_by"], "vesa");
    assert_eq!(change(&app, &supervisor, &own, json!({"status": "POSTED"})).unwrap_err().1, "guard_failed");
    let key = Actor { via: keelson_core::auth::Via::Api, name: "workbench".into(), key: true, ..supervisor.clone() };
    assert_eq!(change(&app, &key, &own, json!({"status": "POSTED"})).unwrap_err().1, "guard_failed");

    let own_count = make(&app, &supervisor, "CycleCount", json!({"zone": zone}));
    make(&app, &supervisor, "CountLine", json!({"count": own_count, "bin_stock": other, "counted_qty": 0}));
    let own_count = format!("records/CycleCount/{own_count}");
    for status in ["COUNTING", "SUBMITTED"] {
        change(&app, &supervisor, &own_count, json!({"status": status})).unwrap();
    }
    assert_eq!(change(&app, &key, &own_count, json!({"status": "POSTED"})).unwrap_err().1, "guard_failed");
}

#[test]
fn warehouse_adjustment_value_follows_product_cost_visibility() {
    let (mut app, _, bin, _, _) = approval_stock();
    let receiver = who("nemi", &["receiver"]);
    let picker = who("tavi", &["picker"]);
    let supervisor = who("vesa", &["supervisor"]);
    let manager = who("vesa", &["manager"]);
    let ops_bot = who("kelvo", &["ops_bot"]);
    let product = call(&app.db, &app.contract, &manager, "GET", &format!("records/BinStock/{bin}"), Value::Null).unwrap();
    let product_path = format!("records/Product/{}", product["product"].as_str().unwrap());

    for requester in [&receiver, &picker] {
        let id = post(&app.db, &app.contract, requester, "Adjustment", json!({"bin_stock": bin, "qty": 2, "reason": "FOUND"}));
        let path = format!("records/Adjustment/{id}");
        let draft = call(&app.db, &app.contract, requester, "GET", &path, Value::Null).unwrap();
        assert_eq!(draft["status"], "DRAFT");
        assert!(draft.get("value").is_none(), "{} can read draft value", requester.name);
        for (actor, status) in [(requester, "SUBMITTED"), (&supervisor, "POSTED")] {
            call(&app.db, &app.contract, actor, "PATCH", &path, json!({"status": status})).unwrap();
        }

        for (actor, can_read_cost) in [(&receiver, false), (&picker, false), (&supervisor, false), (&ops_bot, false), (&manager, true)] {
            let product = call(&app.db, &app.contract, actor, "GET", &product_path, Value::Null).unwrap();
            let adjustment = call(&app.db, &app.contract, actor, "GET", &path, Value::Null).unwrap();
            assert_eq!(adjustment["status"], "POSTED");
            if can_read_cost {
                assert_eq!(product["unit_cost"].as_f64(), Some(5.0));
                assert_eq!(adjustment["value"].as_f64(), Some(10.0));
            } else {
                assert!(product.get("unit_cost").is_none(), "{:?} can read unit cost", actor.roles);
                assert!(adjustment.get("value").is_none(), "{:?} can read posted value", actor.roles);
                let response = mcp_tool(&mut app, actor, "get_record", json!({"entity": "Adjustment", "id": id}));
                assert_eq!(response["result"]["isError"], false, "{response}");
                let adjustment: Value = serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(adjustment["id"], id);
                assert!(adjustment.get("value").is_none(), "{:?} can read posted value over MCP", actor.roles);
            }
        }
    }
}

#[test]
fn warehouse_movements_match_their_source_documents() {
    let (app, _, bin, other, receipt_line) = approval_stock();
    let (db, c) = (&app.db, &app.contract);
    let receiver = who("nemi", &["receiver"]);
    let manager = who("vesa", &["manager"]);
    let supplier = post(db, c, &manager, "Supplier", json!({"name": "Dovetail Supply"}));
    let product = post(db, c, &manager, "Product", json!({"sku": "SP-2", "name": "Mallet"}));
    let stock = call(db, c, &receiver, "GET", &format!("records/BinStock/{bin}"), Value::Null).unwrap();
    let bin_id = stock["bin"].as_str().unwrap();
    let wrong_product = post(db, c, &receiver, "BinStock", json!({"bin": bin_id, "product": product}));
    let transfer = post(db, c, &receiver, "StockTransfer", json!({"from_stock": bin, "to_stock": other, "qty": 4}));
    let warehouse = post(db, c, &manager, "Warehouse", json!({"code": "WH-B", "name": "Thimble Depot"}));
    let wrong_warehouse_receipt = post(db, c, &receiver, "Receipt", json!({"warehouse": warehouse, "supplier": supplier}));
    let wrong_warehouse_line = post(db, c, &receiver, "ReceiptLine", json!({"receipt": wrong_warehouse_receipt, "product": stock["product"], "expected_qty": 10}));
    call(db, c, &receiver, "PATCH", &format!("records/Receipt/{wrong_warehouse_receipt}"), json!({"status": "RECEIVING"})).unwrap();
    for (body, message) in [
        (json!({"kind": "RECEIPT", "bin_stock": wrong_product, "qty": 1, "receipt_line": receipt_line}), "receipt's warehouse"),
        (json!({"kind": "RECEIPT", "bin_stock": bin, "qty": 1, "receipt_line": wrong_warehouse_line}), "receipt's warehouse"),
        (json!({"kind": "RECEIPT", "bin_stock": bin, "qty": 1, "transfer": transfer, "receipt_line": receipt_line}), "only the source"),
    ] {
        let refused = call(db, c, &receiver, "POST", "records/StockMovement", body).unwrap_err();
        assert_eq!(refused.1, "invariant_failed", "{refused:?}");
        assert!(refused.2.contains(message), "{refused:?}");
    }
    assert_eq!(on_hand(db, c, &receiver, &bin), 20.0);
    assert_eq!(on_hand(db, c, &receiver, &other), 0.0);
}

#[test]
fn warehouse_approval_rolls_back_a_count_with_legacy_duplicate_lines() {
    let (app, zone, bin, _, _) = approval_stock();
    let (db, c) = (&app.db, &app.contract);
    let supervisor = who("vesa", &["supervisor"]);
    let picker = who("tavi", &["picker"]);
    let count = post(db, c, &supervisor, "CycleCount", json!({"zone": zone}));
    let data = json!({"count": count, "bin_stock": bin, "counted_qty": 24});
    post(db, c, &supervisor, "CountLine", data.clone());
    // A count saved before the composite key was added.
    let now = keelson_core::now();
    test_support::insert_raw(db, "CountLine", "legacy-line", Some(&now), Some(&now), &data.to_string());
    let path = format!("records/CycleCount/{count}");
    for status in ["COUNTING", "SUBMITTED"] {
        call(db, c, &picker, "PATCH", &path, json!({"status": status})).unwrap();
    }
    let refused = call(db, c, &supervisor, "PATCH", &path, json!({"status": "POSTED"})).unwrap_err();
    assert_eq!(refused.1, "not_unique", "{refused:?}");
    assert_eq!(on_hand(db, c, &picker, &bin), 20.0);
    assert_eq!(call(db, c, &picker, "GET", &path, Value::Null).unwrap()["status"], "SUBMITTED");
}

#[test]
fn all_builtin_templates_validate() {
    for id in ["crm", "empty", "wms"] {
        if let Err(errors) = keelson_core::changes::parse_and_check(&template_text(id).unwrap()) {
            panic!("{id}: {errors:?}");
        }
    }
}
