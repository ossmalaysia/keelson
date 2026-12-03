//! Fields unique together (`unique: [a, b]` on an entity), end to end on a
//! real SQLite database: create, update and import.
use crate::test_support::{open, root, who};
use keelson_core::db::Db;
use keelson_core::import::{self, Options};
use keelson_core::{changes, handle, params};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
roles:
  staff: { title: Staff }
  boss: { title: Boss }
entities:
  Item:
    fields:
      name: { type: text, required: true }
  Price:
    unique: [item, currency]
    fields:
      item: { type: ref, entity: Item, required: true }
      currency: { type: enum, values: [MYR, SGD, USD], label: Currency }
      tier: { type: number }
      amount: { type: money, required: true }
  Slot:
    unique: [[room, day, hour], [booked_by, day, hour]]
    fields:
      room: { type: text, required: true }
      day: { type: date, required: true }
      hour: { type: number, required: true }
      booked_by: { type: text }
      secret: { type: text, read: [boss] }
  Note:
    unique: [title, secret]
    fields:
      title: { type: text }
      secret: { type: text, read: [boss] }
"#;

type Res = Result<Value, (u16, String, String)>;
fn call(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, &root(), method, &format!("/api/v1/records/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}

#[test]
fn a_pair_must_be_unique_on_create_and_update() {
    let (db, c) = open(&CONTRACT.replace("read: [boss]", "read: [staff]"));
    let laptop = call(&db, &c, "POST", "Item", json!({"name": "Laptop"})).unwrap();
    let mouse = call(&db, &c, "POST", "Item", json!({"name": "Mouse"})).unwrap();
    let p = call(&db, &c, "POST", "Price", json!({"item": laptop["id"], "currency": "MYR", "amount": 3000})).unwrap();
    // the same item in another currency, or another item in the same currency, is fine
    call(&db, &c, "POST", "Price", json!({"item": laptop["id"], "currency": "SGD", "amount": 900})).unwrap();
    let m = call(&db, &c, "POST", "Price", json!({"item": mouse["id"], "currency": "MYR", "amount": 40})).unwrap();
    let e = call(&db, &c, "POST", "Price", json!({"item": laptop["id"], "currency": "MYR", "amount": 2900})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "not_unique"), "{}", e.2);
    assert!(e.2.contains("`item` and Currency must be unique together") && !e.2.contains("MYR"), "{}", e.2);
    // a record does not clash with itself; moving onto a pair that is taken does
    call(&db, &c, "PATCH", &format!("Price/{}", p["id"].as_str().unwrap()), json!({"amount": 3100})).unwrap();
    let e = call(&db, &c, "PATCH", &format!("Price/{}", m["id"].as_str().unwrap()), json!({"item": laptop["id"]})).unwrap_err();
    assert_eq!(e.1, "not_unique");
    // an empty member turns the check off (as with a single unique field)
    call(&db, &c, "POST", "Price", json!({"item": mouse["id"], "amount": 1})).unwrap();
    call(&db, &c, "POST", "Price", json!({"item": mouse["id"], "amount": 2})).unwrap();
    // several sets, with numbers and dates: each is checked on its own
    call(&db, &c, "POST", "Slot", json!({"room": "A", "day": "2026-12-01", "hour": 9, "booked_by": "sam"})).unwrap();
    call(&db, &c, "POST", "Slot", json!({"room": "A", "day": "2026-12-01", "hour": 10, "booked_by": "sam"})).unwrap();
    call(&db, &c, "POST", "Slot", json!({"room": "B", "day": "2026-12-01", "hour": 9, "booked_by": "mei"})).unwrap();
    let e = call(&db, &c, "POST", "Slot", json!({"room": "A", "day": "2026-12-01", "hour": 9, "booked_by": "ali"})).unwrap_err();
    assert!(e.2.contains("`room` and `day` and `hour`"), "{}", e.2);
    let e = call(&db, &c, "POST", "Slot", json!({"room": "C", "day": "2026-12-01", "hour": 9, "booked_by": "sam"})).unwrap_err();
    assert!(e.2.contains("`booked_by` and `day` and `hour`"), "{}", e.2);
}

#[test]
fn the_contract_is_checked_and_an_index_serves_the_check() {
    let bad = |from: &str, to: &str| changes::parse_and_check(&CONTRACT.replacen(from, to, 1)).err().unwrap_or_default().join("\n");
    assert!(bad("unique: [item, currency]", "unique: [item, price]").contains("Price.unique: `price` is not a field of Price"));
    assert!(bad("unique: [item, currency]", "unique: [item]").contains("mark the field itself `unique: true`"));
    assert!(bad("unique: [item, currency]", "unique: [item, item]").contains("named twice"));
    assert!(bad("unique: [item, currency]", "unique: true").contains("list the fields"));
    assert!(bad("unique: [item, currency]", "unique: [item, [currency]]").contains("list the fields"));
    let computed = CONTRACT.replacen("unique: [item, currency]", "unique: [item, doubled]", 1).replacen("      amount: { type: money, required: true }\n", "      amount: { type: money, required: true }\n    computed:\n      doubled: { type: money, expr: \"amount * 2\" }\n", 1);
    assert!(changes::parse_and_check(&computed).unwrap_err().join("\n").contains("`doubled` is computed"));

    let (db, c) = open(CONTRACT);
    let names: Vec<String> = {
        let mut st = db.prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'Slot' AND name LIKE 'kx_%' AND name NOT LIKE '%~%' ORDER BY name").unwrap();
        st.query_map(params![], |r| r.get::<_, String>(0)).unwrap().flatten().collect()
    };
    assert_eq!(names, vec!["kx_Slot_booked_by+day+hour", "kx_Slot_room+day+hour"]);
    let sql = format!("EXPLAIN QUERY PLAN SELECT COUNT(*) FROM \"Slot\" WHERE {} = 'A' AND {} = '2026-12-01'", db.data_field("room"), db.data_field("day"));
    let plan: Vec<String> = db.prepare(&sql).unwrap().query_map(params![], |r| r.get::<_, String>(3)).unwrap().flatten().collect();
    assert!(plan.join(" ").contains("kx_Slot_room+day+hour"), "{plan:?}");
    // loading the contract again keeps them (not dropped and made again)
    keelson_core::ensure_tables(&db, &c).unwrap();
    let again: i64 = db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name LIKE 'kx_Slot_%+%'", params![], |r| r.get(0)).unwrap();
    assert_eq!(again, 2);
    // a set that names a field someone may not read is not shown to them
    let mine = keelson_core::access::contract_for(&c, &who("sam", &["staff"]));
    assert_eq!(mine["entities"]["Slot"]["unique"], json!([["room", "day", "hour"], ["booked_by", "day", "hour"]]));
    assert!(mine["entities"]["Note"].get("unique").is_none(), "{}", mine["entities"]["Note"]);
}

#[test]
fn an_import_that_repeats_a_pair_is_refused() {
    let (db, c) = open(CONTRACT);
    let line = |id: &str, item: &str, cur: &str| json!({"entity": "Price", "id": id, "data": {"item": item, "currency": cur, "amount": 1}}).to_string();
    let items = [json!({"entity": "Item", "id": "i1", "data": {"name": "A"}}).to_string(), json!({"entity": "Item", "id": "i2", "data": {"name": "B"}}).to_string()];
    let read = |_: &str| -> Result<Vec<u8>, String> { Err("no files".into()) };
    let ok = [items[0].clone(), items[1].clone(), line("p1", "i1", "MYR"), line("p2", "i2", "MYR")].join("\n");
    import::run(&db, &c, None, &read, &ok, &Options::default()).unwrap_or_else(|e| panic!("{e:?}"));
    let again = line("p3", "i1", "MYR");
    let e = import::run(&db, &c, None, &read, &again, &Options::default()).unwrap_err().join("\n");
    assert!(e.contains("Price `p3`") && e.contains("unique together"), "{e}");
    let n: i64 = db.query_row("SELECT COUNT(*) FROM \"Price\"", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 2, "nothing of a refused import is kept");
}
