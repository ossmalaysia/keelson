//! Connectors, step 1 (framework, no provider), end to end on a real SQLite
//! database with the test connector `test.items`: applying changes (create,
//! replay, update, no-op, removal, failed items, the saved position), the
//! read-only rule on every surface, automations, the audit log, the
//! generated descriptions, `keelson connector ingest`, and the contract
//! checks. Made-up data only.
use crate::test_support::{open, root, who};
use keelson_core::automations::run_due;
use keelson_core::connectors::{self, testing, Batch, Change};
use keelson_core::{changes, handle, params, route, App};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

const BASE: &str = r#"
app: { title: Connector tests, timezone: "+08:00" }
roles:
  sales: { title: Sales }
  bot: { title: Automations }
entities:
  Customer:
    fields:
      name: { type: text, required: true }
  Item:
    source: { connector: test.items, channel: main }
    fields:
      title: { type: text, required: true, from: title }
      note: { type: text, from: note }
      sender: { type: email, from: sender }
      at: { type: datetime, from: at }
      direction: { type: enum, values: [IN, OUT], from: direction }
      size: { type: number, from: size }
      files: { type: file, multiple: true, from: files }
      removed: { type: bool, from: removed }
      owner: { type: user, default: current_user }
      customer: { type: ref, entity: Customer }
      memo: { type: text }
    access:
      - { roles: [sales, bot], allow: [all] }
  Log:
    fields:
      text: { type: text }
      item: { type: ref, entity: Item }
    access:
      - { roles: [bot, sales], allow: [all] }
"#;

#[derive(Default)]
struct MemStore(RefCell<HashMap<String, Vec<u8>>>);
impl keelson_core::files::FileStore for MemStore {
    fn put(&self, id: &str, bytes: &[u8]) -> Result<(), String> {
        self.0.borrow_mut().insert(id.into(), bytes.to_vec());
        Ok(())
    }
    fn get(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.borrow().get(id).cloned())
    }
    fn delete(&self, id: &str) -> Result<(), String> {
        self.0.borrow_mut().remove(id);
        Ok(())
    }
}

fn app_with(autos: &str) -> App {
    app_from(BASE, autos)
}

fn app_from(base: &str, autos: &str) -> App {
    testing::register();
    let text = if autos.is_empty() { base.to_string() } else { format!("{}automations:\n{}", base, autos) };
    let (db, contract) = open(&text);
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: Some(Rc::new(MemStore::default())) }
}

/// The test app with automations the contract check would refuse (to show
/// the write path refuses them too, should one ever get past it).
fn app_unchecked(base: &str, autos: &str) -> App {
    testing::register();
    let contract: Value = serde_yaml::from_str(&format!("{}automations:\n{}", base, autos)).unwrap();
    let db = crate::backends::open(":memory:").unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 }));
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: Some(Rc::new(MemStore::default())) }
}

fn app() -> App {
    app_with("")
}

fn facts(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn up(id: &str, f: Value) -> Change {
    Change::Upsert { id: id.into(), facts: facts(f) }
}

fn rm(id: &str) -> Change {
    Change::Remove { id: id.into() }
}

fn first() -> Value {
    json!({"title": "Quote request", "note": "Please send prices", "sender": "buyer@example.test", "at": "2026-11-30T09:15:00+08:00", "direction": "IN", "size": 1200})
}

fn items(app: &App) -> Vec<Value> {
    handle(&app.db, &app.contract, &root(), "GET", "/api/v1/records/Item", "").unwrap().1["items"].as_array().unwrap().clone()
}

fn record_of(app: &App, pid: &str) -> Value {
    let it = connectors::item(&app.db, "Item", pid).unwrap().expect("item kept");
    keelson_core::get_one(&app.db, "Item", it.record_id.as_deref().expect("has a record")).unwrap()
}

fn audit_rows(app: &App, ent: &str) -> Vec<(String, String, String)> {
    app.db
        .prepare("SELECT action, actor, surface FROM _audit WHERE entity = ?1")
        .unwrap()
        .query_map(params![ent], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|x| x.unwrap())
        .collect()
}

fn run_all(app: &App) {
    while run_due(app, 100, 60_000).ran > 0 {}
}

fn runs(app: &App) -> Vec<Value> {
    keelson_core::automations::runs(&app.db, &root(), "").unwrap()["items"].as_array().unwrap().clone()
}

// ---- applying changes

#[test]
fn an_item_is_created_once_and_a_replay_writes_nothing() {
    let app = app();
    let r = connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    assert_eq!((r.created, r.updated, r.unchanged), (1, 0, 0));
    let rec = record_of(&app, "m-1");
    assert_eq!(rec["title"], "Quote request");
    assert_eq!(rec["at"], "2026-11-30T01:15:00Z", "kept in UTC by the normal write path");
    assert_eq!(rec["removed"], false);
    assert!(rec.get("owner").is_none() || rec["owner"].is_null(), "no person made it: `current_user` is left empty, {}", rec);
    // the audit row: the app itself, through the connector
    assert_eq!(audit_rows(&app, "Item"), vec![("create".to_string(), "connector:test.items".to_string(), "connector".to_string())]);

    // the same item again (a repeated batch): no new record, no write, no audit row
    let again = connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    assert_eq!((again.created, again.updated, again.unchanged), (0, 0, 1));
    assert_eq!(items(&app).len(), 1);
    let same = record_of(&app, "m-1");
    assert_eq!((same["version"].clone(), same["updated_at"].clone()), (rec["version"].clone(), rec["updated_at"].clone()));
    assert_eq!(audit_rows(&app, "Item").len(), 1);
    // the same instant written in another time zone is the same value
    let mut utc = first();
    utc["at"] = json!("2026-11-30T01:15:00Z");
    assert_eq!(connectors::apply(&app, "Item", &[up("m-1", utc)]).unwrap().unchanged, 1);
    assert_eq!(audit_rows(&app, "Item").len(), 1);
    assert_eq!(keelson_core::get_one(&app.db, "Item", rec["id"].as_str().unwrap()).unwrap()["version"], 1);
}

#[test]
fn an_update_changes_only_from_fields_and_leaves_what_people_wrote() {
    let app = app();
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    let rec = record_of(&app, "m-1");
    let id = rec["id"].as_str().unwrap();
    let cust = handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Customer", &json!({"name": "Example Trading"}).to_string()).unwrap().1;
    // a person files it on a customer (the form sends every field back, unchanged ones too)
    let mut form = rec.clone();
    form["customer"] = cust["id"].clone();
    form["memo"] = json!("call back");
    handle(&app.db, &app.contract, &who("sam", &["sales"]), "PATCH", &format!("/api/v1/records/Item/{}", id), &form.to_string()).unwrap();

    // at the source the title changes; `note` is not sent this time
    let mut changed = first();
    changed["title"] = json!("Quote request (updated)");
    changed.as_object_mut().unwrap().remove("note");
    let r = connectors::apply(&app, "Item", &[up("m-1", changed)]).unwrap();
    assert_eq!((r.created, r.updated), (0, 1));
    let now = record_of(&app, "m-1");
    assert_eq!(now["title"], "Quote request (updated)");
    assert_eq!(now["note"], "Please send prices", "a fact left out leaves its field as it is");
    assert_eq!(now["customer"], cust["id"], "the customer a person set is kept");
    assert_eq!(now["memo"], "call back");
    assert_eq!(now["version"], 3);
    // a null fact empties its field
    let mut cleared = first();
    cleared["title"] = json!("Quote request (updated)");
    cleared["note"] = Value::Null;
    connectors::apply(&app, "Item", &[up("m-1", cleared)]).unwrap();
    assert!(record_of(&app, "m-1")["note"].is_null());
    assert_eq!(record_of(&app, "m-1")["customer"], cust["id"]);
}

#[test]
fn removal_flags_and_keeps_the_record() {
    let app = app();
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    let r = connectors::apply(&app, "Item", &[rm("m-1"), rm("never-seen")]).unwrap();
    assert_eq!((r.removed, r.skipped), (1, 1));
    assert_eq!(items(&app).len(), 1, "kept");
    assert_eq!(record_of(&app, "m-1")["removed"], true);
    assert!(connectors::item(&app.db, "Item", "m-1").unwrap().unwrap().removed);
    assert!(connectors::item(&app.db, "Item", "never-seen").unwrap().is_none(), "a removal of an item never seen is ignored");
    let audits = audit_rows(&app, "Item").len();
    // removed again: nothing more to do
    assert_eq!(connectors::apply(&app, "Item", &[rm("m-1")]).unwrap().unchanged, 1);
    assert_eq!(audit_rows(&app, "Item").len(), audits);
    // back at the source (restored from the bin): the flag comes off
    let r = connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    assert_eq!(r.updated, 1);
    assert_eq!(record_of(&app, "m-1")["removed"], false);
    assert!(!connectors::item(&app.db, "Item", "m-1").unwrap().unwrap().removed);
}

#[test]
fn a_failing_item_does_not_stop_the_batch_and_is_tried_again() {
    let app = app();
    let mut bad = first();
    bad["sender"] = json!("not an address");
    let mut second = first();
    second["title"] = json!("Order confirmation");
    let r = connectors::apply(&app, "Item", &[up("m-bad", bad), up("m-2", second), up("m-odd", json!({"title": "x", "colour": "red"}))]).unwrap();
    assert_eq!(r.created, 1);
    assert_eq!(r.failed.len(), 2);
    assert_eq!(r.failed[0].0, "m-bad");
    assert!(r.failed[0].1.contains("email"), "{:?}", r.failed);
    assert!(r.failed[1].1.contains("`colour` is not a fact"), "{:?}", r.failed);
    let failed = connectors::item(&app.db, "Item", "m-bad").unwrap().unwrap();
    assert!(failed.record_id.is_none() && failed.error.as_deref().unwrap_or("").contains("email"));
    assert_eq!(items(&app).len(), 1, "nothing of the failed item was written");
    // the next time the item comes, it is tried again
    let r = connectors::apply(&app, "Item", &[up("m-bad", first())]).unwrap();
    assert_eq!((r.created, r.failed.len()), (1, 0));
    let ok = connectors::item(&app.db, "Item", "m-bad").unwrap().unwrap();
    assert!(ok.record_id.is_some() && ok.error.is_none());
    // a known item whose change fails keeps its record and values
    let mut worse = first();
    worse["direction"] = json!("SIDEWAYS");
    let r = connectors::apply(&app, "Item", &[up("m-bad", worse)]).unwrap();
    assert_eq!(r.failed.len(), 1);
    let kept = connectors::item(&app.db, "Item", "m-bad").unwrap().unwrap();
    assert_eq!(kept.record_id, ok.record_id);
    assert_eq!(record_of(&app, "m-bad")["direction"], "IN");
}

#[test]
fn the_position_is_saved_only_after_the_batch() {
    let app = app();
    let pos = |k: &str| BTreeMap::from([("cursor".to_string(), k.to_string())]);
    testing::queue(Ok(Batch { changes: vec![up("m-1", first())], position: pos("1"), more: true }));
    let (r, more) = connectors::pull_once(&app, "Item").unwrap();
    assert_eq!((r.created, more), (1, true));
    assert_eq!(connectors::position(&app.db, "Item").unwrap(), pos("1"));
    // a failing item is recorded, and the batch (and its position) still counts
    let mut bad = first();
    bad["size"] = json!("big");
    testing::queue(Ok(Batch { changes: vec![up("m-2", bad)], position: pos("2"), more: false }));
    let (r, _) = connectors::pull_once(&app, "Item").unwrap();
    assert_eq!(r.failed.len(), 1);
    assert_eq!(connectors::position(&app.db, "Item").unwrap(), pos("2"));
    // the connector failing: nothing applied, position kept
    testing::queue(Err("the source did not answer".into()));
    assert_eq!(connectors::pull_once(&app, "Item").unwrap_err().1, "connector_failed");
    assert_eq!(connectors::position(&app.db, "Item").unwrap(), pos("2"));
    assert_eq!(testing::asked(), vec![BTreeMap::new(), pos("1"), pos("2")], "each pull starts from the saved position");
    // the database failing part way: the position is not moved, so the batch comes again
    app.db.execute_batch("ALTER TABLE _connector_items RENAME TO _items_away").unwrap();
    testing::queue(Ok(Batch { changes: vec![up("m-3", first())], position: pos("3"), more: false }));
    assert!(connectors::pull_once(&app, "Item").is_err());
    assert_eq!(connectors::position(&app.db, "Item").unwrap(), pos("2"));
    app.db.execute_batch("ALTER TABLE _items_away RENAME TO _connector_items").unwrap();
    assert!(connectors::item(&app.db, "Item", "m-3").unwrap().is_none());
    assert_eq!(items(&app).len(), 1, "the item's record was undone with it");
}

#[test]
fn a_pull_first_asks_again_for_the_items_that_failed() {
    let app = app();
    let mut bad = first();
    bad["sender"] = json!("not an address");
    testing::queue(Ok(Batch { changes: vec![up("m-1", bad), Change::Failed { id: "m-2".into(), error: "attachment not readable".into() }], position: BTreeMap::new(), more: false }));
    let (r, _) = connectors::pull_once(&app, "Item").unwrap();
    assert_eq!(r.failed.len(), 2);
    assert_eq!(connectors::failed_ids(&app.db, "Item", 10).unwrap().len(), 2);
    // the source has them now: one readable, one gone
    testing::queue_fetch(vec![up("m-1", first()), rm("m-2")]);
    let (r, _) = connectors::pull_once(&app, "Item").unwrap();
    assert_eq!((r.created, r.skipped), (1, 1), "{:?}", r);
    let asked = testing::fetched();
    assert_eq!(asked.len(), 1);
    let mut ids = asked[0].clone();
    ids.sort();
    assert_eq!(ids, vec!["m-1".to_string(), "m-2".to_string()]);
    assert!(connectors::failed_ids(&app.db, "Item", 10).unwrap().is_empty(), "nothing left to ask for");
    // a third pull asks for nothing
    connectors::pull_once(&app, "Item").unwrap();
    assert_eq!(testing::fetched().len(), 1);
}

#[test]
fn file_facts_are_stored_once_and_replaced_when_they_change() {
    let app = app();
    let b64 = |s: &str| keelson_core::assets::base64(s.as_bytes());
    let mut f = first();
    f["files"] = json!([{"name": "prices.txt", "mime": "text/plain", "data": b64("price list v1")}]);
    connectors::apply(&app, "Item", &[up("m-1", f.clone())]).unwrap();
    let rec = record_of(&app, "m-1");
    assert_eq!(rec["files"][0]["name"], "prices.txt");
    let first_id = rec["files"][0]["id"].clone();
    // the same file again: not uploaded again, nothing written
    assert_eq!(connectors::apply(&app, "Item", &[up("m-1", f.clone())]).unwrap().unchanged, 1);
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM _files", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    // a new version of the file replaces it
    f["files"] = json!([{"name": "prices.txt", "mime": "text/plain", "data": b64("price list v2")}]);
    assert_eq!(connectors::apply(&app, "Item", &[up("m-1", f)]).unwrap().updated, 1);
    let rec = record_of(&app, "m-1");
    assert_ne!(rec["files"][0]["id"], first_id);
    assert_eq!(rec["files"].as_array().unwrap().len(), 1);
}

#[test]
fn a_failing_item_leaves_no_file_behind() {
    let store = Rc::new(MemStore::default());
    let mut app = app();
    app.files = Some(store.clone());
    let mut f = first();
    f["sender"] = json!("not an address");
    f["files"] = json!([{"name": "a.txt", "mime": "text/plain", "data": keelson_core::assets::base64(b"made-up")}]);
    assert_eq!(connectors::apply(&app, "Item", &[up("m-1", f.clone())]).unwrap().failed.len(), 1);
    assert!(store.0.borrow().is_empty(), "the uploaded bytes are deleted with the failed write");
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM _files", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    // fixed at the source: stored once
    f["sender"] = json!("buyer@example.test");
    assert_eq!(connectors::apply(&app, "Item", &[up("m-1", f)]).unwrap().created, 1);
    assert_eq!(store.0.borrow().len(), 1);
}

#[test]
fn the_file_store_failing_stops_the_batch_instead_of_passing_the_item_over() {
    let mut app = app();
    app.files = None;
    let mut f = first();
    f["files"] = json!([{"name": "a.txt", "mime": "text/plain", "data": keelson_core::assets::base64(b"made-up")}]);
    let pos = BTreeMap::from([("cursor".to_string(), "9".to_string())]);
    let e = connectors::apply_batch(&app, "Item", &Batch { changes: vec![up("m-1", f)], position: pos, more: false }).unwrap_err();
    assert_eq!(e.1, "files_not_configured");
    assert!(connectors::position(&app.db, "Item").unwrap().is_empty(), "the batch comes again");
    assert!(connectors::item(&app.db, "Item", "m-1").unwrap().is_none(), "not recorded as the item's failure");
}

// ---- the read-only rule, on every surface

fn rest(app: &App, actor: &keelson_core::auth::Actor, method: &str, path: &str, body: Value) -> Result<Value, (u16, &'static str, String)> {
    handle(&app.db, &app.contract, actor, method, path, &body.to_string()).map(|r| r.1).map_err(|e| (e.0, e.1, e.2))
}

#[test]
fn rest_refuses_from_fields_create_and_delete_for_everyone() {
    let app = app();
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    let id = record_of(&app, "m-1")["id"].as_str().unwrap().to_string();
    let path = format!("/api/v1/records/Item/{}", id);
    for actor in [root(), who("sam", &["sales"])] {
        let e = rest(&app, &actor, "PATCH", &path, json!({"title": "Changed by hand"})).unwrap_err();
        assert_eq!((e.0, e.1), (403, "read_only"), "{:?}", e);
        assert!(e.2.contains("comes from the connector `test.items`"), "{}", e.2);
        let e = rest(&app, &actor, "PATCH", &path, json!({"removed": true})).unwrap_err();
        assert_eq!(e.1, "read_only");
        let e = rest(&app, &actor, "POST", "/api/v1/records/Item", json!({"title": "Made by hand"})).unwrap_err();
        assert_eq!((e.0, e.1), (403, "connector_records"), "{:?}", e);
        let e = rest(&app, &actor, "DELETE", &path, json!({})).unwrap_err();
        assert_eq!((e.0, e.1), (403, "connector_records"), "{:?}", e);
    }
    // the other fields stay writable, under the normal access rules
    let saved = rest(&app, &who("sam", &["sales"]), "PATCH", &path, json!({"memo": "seen", "title": "Quote request"})).unwrap();
    assert_eq!(saved["memo"], "seen");
    let e = rest(&app, &who("eve", &[]), "PATCH", &path, json!({"memo": "x"}));
    assert!(e.is_err(), "no role, no access");
    // nothing changed underneath
    assert_eq!(record_of(&app, "m-1")["title"], "Quote request");
    assert_eq!(items(&app).len(), 1);
}

#[test]
fn a_batch_cannot_get_round_the_rule() {
    let mut app = app();
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    let id = record_of(&app, "m-1")["id"].as_str().unwrap().to_string();
    let body = json!({"operations": [
        {"method": "PATCH", "path": format!("/api/v1/records/Item/{}", id), "body": {"memo": "ok"}},
        {"method": "PATCH", "path": format!("/api/v1/records/Item/{}", id), "body": {"title": "sneaky"}}]});
    let (status, e) = route(&mut app, &root(), "POST", "/api/v1/batch", &body.to_string()).unwrap();
    assert_eq!((status, e["error"]["code"].as_str(), e["error"]["operation"].as_i64()), (403, Some("read_only"), Some(1)));
    let body = json!({"operations": [{"method": "DELETE", "path": format!("/api/v1/records/Item/{}", id)}]});
    let (status, e) = route(&mut app, &root(), "POST", "/api/v1/batch", &body.to_string()).unwrap();
    assert_eq!((status, e["error"]["code"].as_str()), (403, Some("connector_records")));
    assert!(record_of(&app, "m-1")["memo"].is_null(), "all or nothing");
}

fn mcp(app: &mut App, tool: &str, args: Value) -> (bool, String) {
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}});
    let r = keelson_core::mcp::handle(app, &root(), &msg).unwrap();
    (r["result"]["isError"].as_bool().unwrap(), r["result"]["content"][0]["text"].as_str().unwrap().to_string())
}

#[test]
fn mcp_refuses_from_fields_create_and_delete() {
    let mut app = app();
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    let id = record_of(&app, "m-1")["id"].as_str().unwrap().to_string();
    let (err, text) = mcp(&mut app, "update_record", json!({"entity": "Item", "id": id, "data": {"title": "x"}}));
    assert!(err && text.contains("read_only"), "{}", text);
    let (err, text) = mcp(&mut app, "create_record", json!({"entity": "Item", "data": {"title": "x"}}));
    assert!(err && text.contains("connector_records"), "{}", text);
    let (err, text) = mcp(&mut app, "delete_record", json!({"entity": "Item", "id": id, "confirm": true}));
    assert!(err && text.contains("connector_records"), "{}", text);
    let (err, text) = mcp(&mut app, "update_record", json!({"entity": "Item", "id": id, "data": {"memo": "fine"}}));
    assert!(!err, "{}", text);
    // describe_app tells an agent the same: from: fields read-only, no create or delete
    let (_, text) = mcp(&mut app, "describe_app", json!({}));
    let meta: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(meta["entities"]["Item"]["fields"]["title"]["readonly"], true);
    assert!(meta["entities"]["Item"]["fields"]["memo"].get("readonly").is_none());
    assert_eq!(meta["entities"]["Item"]["can"], json!({"create": false, "update": true, "delete": false, "merge": false}));
}

#[test]
fn import_refuses_records_of_a_connector_entity() {
    let app = app();
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    let id = record_of(&app, "m-1")["id"].as_str().unwrap().to_string();
    let none = |_: &str| -> Result<Vec<u8>, String> { Err("no files".into()) };
    for (line, opts) in [
        (json!({"entity": "Item", "data": {"title": "Imported"}}), keelson_core::import::Options::default()),
        (json!({"entity": "Item", "id": id, "data": {"title": "Replaced"}}), keelson_core::import::Options { replace: true, ..Default::default() }),
    ] {
        let e = keelson_core::import::run(&app.db, &app.contract, None, &none, &line.to_string(), &opts).unwrap_err();
        assert!(e[0].contains("Item records come from the connector `test.items`; they cannot be imported"), "{:?}", e);
    }
    assert_eq!(record_of(&app, "m-1")["title"], "Quote request");
    assert_eq!(items(&app).len(), 1);
}

#[test]
fn an_automation_fires_on_a_created_record_and_may_write_ordinary_fields() {
    let app = app_with(
        r#"
  log_new:
    run_as: bot
    when: { entity: Item, created: true }
    do:
      - create: { entity: Log, data: { item: "id", text: "'new: ' + title" } }
      - update: { set: { memo: "'logged'" } }
"#,
    );
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    run_all(&app);
    let logs = handle(&app.db, &app.contract, &root(), "GET", "/api/v1/records/Log", "").unwrap().1["items"].clone();
    assert_eq!(logs.as_array().unwrap().len(), 1);
    assert_eq!(logs[0]["text"], "new: Quote request");
    assert_eq!(record_of(&app, "m-1")["memo"], "logged");
    // a replay fires nothing more
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    run_all(&app);
    assert_eq!(runs(&app).len(), 1);
}

#[test]
fn an_automation_cannot_write_a_from_field_or_create_a_record() {
    // the contract check refuses these (connector_server_tests); the write path does too
    let app = app_unchecked(
        &BASE.replace("      owner: { type: user, default: current_user }\n", ""),
        r#"
  retitle:
    run_as: bot
    when: { entity: Item, created: true }
    do:
      - update: { set: { title: "'changed by a rule'" } }
  make_item:
    run_as: bot
    when: { entity: Customer, created: true }
    do:
      - create: { entity: Item, data: { title: "'made by a rule'" } }
"#,
    );
    connectors::apply(&app, "Item", &[up("m-1", first())]).unwrap();
    handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Customer", &json!({"name": "Example Trading"}).to_string()).unwrap();
    run_all(&app);
    let rs = runs(&app);
    let by = |name: &str| rs.iter().find(|r| r["automation"] == name).unwrap().clone();
    for (name, code) in [("retitle", "comes from the connector"), ("make_item", "cannot be created here")] {
        let r = by(name);
        assert_eq!(r["status"], "failed", "{}", r);
        assert!(r["error"].as_str().unwrap_or("").contains(code), "{}", r);
    }
    assert_eq!(record_of(&app, "m-1")["title"], "Quote request");
    assert_eq!(items(&app).len(), 1);
}

#[test]
fn the_generated_descriptions_do_not_offer_what_is_refused() {
    let app = app();
    for actor in [root(), who("sam", &["sales"])] {
        let m = keelson_core::access::contract_for(&app.contract, &actor);
        let item = &m["entities"]["Item"];
        assert_eq!(item["fields"]["title"]["readonly"], true);
        assert_eq!(item["fields"]["files"]["readonly"], true);
        assert!(item["fields"]["customer"].get("readonly").is_none());
        assert_eq!((item["can"]["create"].as_bool(), item["can"]["delete"].as_bool(), item["can"]["update"].as_bool()), (Some(false), Some(false), Some(true)));
        assert!(m["entities"]["Customer"].get("can").map(|c| c["create"] == true).unwrap_or(true), "other entities untouched");
    }
    let api = keelson_core::openapi::build(&app.contract, "http://localhost", 1);
    let list = &api["paths"]["/api/v1/records/Item"];
    assert!(list.get("get").is_some() && list.get("post").is_none());
    let one = &api["paths"]["/api/v1/records/Item/{id}"];
    assert!(one.get("patch").is_some() && one.get("delete").is_none());
    let input = &api["components"]["schemas"]["ItemInput"];
    assert!(input["properties"].get("title").is_none() && input["properties"].get("memo").is_some());
    assert!(!input["required"].as_array().unwrap().contains(&json!("title")));
    assert_eq!(api["components"]["schemas"]["Item"]["properties"]["title"]["readOnly"], true);
    assert!(api["paths"]["/api/v1/records/Customer"].get("post").is_some());
}

// ---- keelson connector ingest

#[test]
fn ingest_applies_a_file_of_changes() {
    testing::register();
    let dir = std::env::temp_dir().join(format!("keelson-connector-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let contract = dir.join("contract.yaml");
    std::fs::write(&contract, BASE).unwrap();
    std::fs::write(dir.join("terms.txt"), "made-up terms").unwrap();
    let changes = json!([
        {"id": "m-1", "facts": first()},
        {"id": "m-2", "facts": {"title": "With a file", "at": "2026-11-30T10:00:00Z", "direction": "OUT", "files": [{"path": "terms.txt", "mime": "text/plain"}]}}
    ]);
    std::fs::write(dir.join("changes.json"), changes.to_string()).unwrap();
    let args = |file: &str| -> Vec<String> {
        ["ingest", "Item", file, "--contract", contract.to_str().unwrap(), "--db", dir.join("k.db").to_str().unwrap()].iter().map(|s| s.to_string()).collect()
    };
    let out = crate::connector_cli::run(&args(dir.join("changes.json").to_str().unwrap())).unwrap();
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["created"].as_i64(), Some(2), "{}", out);
    // again: nothing new
    let out = crate::connector_cli::run(&args(dir.join("changes.json").to_str().unwrap())).unwrap();
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!((report["created"].as_i64(), report["unchanged"].as_i64()), (Some(0), Some(2)), "{}", out);
    // removed at the source, given as {"changes": [...]}
    std::fs::write(dir.join("removed.json"), json!({"changes": [{"id": "m-1", "removed": true}]}).to_string()).unwrap();
    let out = crate::connector_cli::run(&args(dir.join("removed.json").to_str().unwrap())).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["removed"].as_i64(), Some(1), "{}", out);
    // a malformed file applies nothing; a failing change is reported
    std::fs::write(dir.join("bad.json"), json!([{"id": "m-9", "facts": first()}, {"id": "m-10"}]).to_string()).unwrap();
    assert!(crate::connector_cli::run(&args(dir.join("bad.json").to_str().unwrap())).unwrap_err().contains("change 2"));
    std::fs::write(dir.join("fails.json"), json!([{"id": "m-11", "facts": {"title": "x", "sender": "nobody"}}]).to_string()).unwrap();
    assert!(crate::connector_cli::run(&args(dir.join("fails.json").to_str().unwrap())).unwrap_err().contains("1 change(s) failed"));
    std::fs::write(dir.join("escape.json"), json!([{"id": "m-12", "facts": {"title": "x", "files": [{"path": "../outside.txt"}]}}]).to_string()).unwrap();
    assert!(crate::connector_cli::run(&args(dir.join("escape.json").to_str().unwrap())).unwrap_err().contains("must stay inside"));
    assert!(crate::connector_cli::run(&["ingest".to_string()]).unwrap_err().starts_with("usage"));
    assert!(crate::help::command("connector").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- contract checks

fn errors_for(entities: &str) -> String {
    testing::register();
    let text = format!("app: {{ title: T }}\nentities:\n  Customer:\n    fields:\n      name: {{ type: text }}\n{}", entities);
    changes::parse_and_check(&text).err().map(|e| e.join("\n")).unwrap_or_default()
}

#[test]
fn the_contract_checks_source_and_from() {
    let ok = "  Item:\n    source: { connector: test.items }\n    fields:\n      title: { type: text, required: true, from: title }\n";
    assert_eq!(errors_for(ok), "");
    let cases = [
        ("    source: { connector: nowhere.mail }\n    fields:\n      title: { type: text }\n", "Item.source.connector: `nowhere.mail` is not a connector this build has (it has: microsoft365.mail, test.items)"),
        ("    source: test.items\n    fields:\n      title: { type: text }\n", "Item.source: must be a map naming its connector"),
        ("    source: { connector: test.items, colour: red }\n    fields:\n      title: { type: text }\n", "Item.source: `colour` is not an option of test.items"),
        ("    fields:\n      title: { type: text, from: title }\n", "Item.title: `from` takes a value from the entity's connector, but Item has no `source`"),
        ("    source: { connector: test.items }\n    fields:\n      title: { type: text, from: headline }\n", "Item.title.from: `headline` is not a fact of `test.items`"),
        ("    source: { connector: test.items }\n    fields:\n      size: { type: text, from: size }\n", "Item.size.from: fact `size` is a number; it does not fit a `text` field (use number or money)"),
        ("    source: { connector: test.items }\n    fields:\n      direction: { type: enum, values: [IN], from: direction }\n", "Item.direction.from: fact `direction` can be IN, OUT; the field's values must include OUT"),
        ("    source: { connector: test.items }\n    fields:\n      files: { type: file, from: files }\n", "Item.files.from: fact `files` is a list of files; the field needs `multiple: true`"),
        ("    source: { connector: test.items }\n    fields:\n      note: { type: text, required: true, from: note }\n", "Item.note: required, but fact `note` of `test.items` is not always filled"),
        ("    source: { connector: test.items }\n    fields:\n      memo: { type: text, required: true }\n", "Item.memo: required, but Item records are made by the connector"),
        ("    source: { connector: test.items }\n    fields:\n      owner: { type: user, required: true, default: current_user }\n", "Item.owner: required, but Item records are made by the connector"),
        ("    source: { connector: test.items }\n    fields:\n      no: { type: text, numbering: { pattern: \"M-{seq:4}\" } }\n", "Item.no: an entity filled by a connector cannot have numbered fields"),
        ("    source: { connector: test.items }\n    fields:\n      customer: { type: ref, entity: Customer, part_of: true }\n", "Item.customer: an entity filled by a connector cannot be a part of another record"),
        ("    source: { connector: test.items }\n    fields:\n      state: { type: enum, values: [Open, Done], default: Open }\n    lifecycle: { field: state, initial: Open, states: [Open, Done], terminal: [Done], lock_terminal: true, transitions: [{ name: done, from: [Open], to: Done }] }\n", "Item.lifecycle: an entity filled by a connector cannot lock its records"),
    ];
    for (def, want) in cases {
        let got = errors_for(&format!("  Item:\n{}", def));
        assert!(got.contains(want), "want: {}\ngot: {}", want, got);
    }
}

#[test]
fn items_marked_to_be_read_again_are_fetched_updated_and_never_failed() {
    let app = app();
    let r = connectors::apply(&app, "Item", &[up("m-1", first()), up("m-2", first()), up("m-3", first()), up("m-gone", first())]).unwrap();
    assert_eq!(r.created, 4);
    connectors::apply(&app, "Item", &[rm("m-gone"), up("m-bad", json!({"title": "x", "colour": "red"}))]).unwrap();
    app.db.execute("UPDATE _connector_items SET first_seen = '2026-01-05T00:00:00Z' WHERE provider_id IN ('m-1', 'm-2')", params![]).unwrap();
    app.db.execute("UPDATE _connector_items SET first_seen = '2026-03-01T00:00:00Z' WHERE provider_id = 'm-3'", params![]).unwrap();
    // `since` limits to items first seen on or after it; failed and removed items are never marked
    assert_eq!(connectors::mark_reread(&app.db, "Item", Some("2026-02-01")).unwrap(), 1);
    assert_eq!(connectors::reread_ids(&app.db, "Item", 10).unwrap(), vec!["m-3".to_string()]);
    assert_eq!(connectors::mark_reread(&app.db, "Item", None).unwrap(), 3);
    assert_eq!(connectors::rereading(&app.db, "Item").unwrap(), 3);
    assert_eq!(connectors::failed_ids(&app.db, "Item", 10).unwrap(), vec!["m-bad".to_string()], "marked items are not failed");
    // the next pull asks for the failed one, then the marked ones; a changed fact is written
    let mut newer = first();
    newer["direction"] = json!("OUT");
    testing::queue_fetch(vec![Change::Failed { id: "m-bad".into(), error: "still broken".into() }]);
    testing::queue_fetch(vec![up("m-1", newer), up("m-2", first()), Change::Failed { id: "m-3".into(), error: "attachment not readable".into() }]);
    let (r, _) = connectors::pull_once(&app, "Item").unwrap();
    let asked = testing::fetched();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0], vec!["m-bad".to_string()]);
    assert_eq!(asked[1], vec!["m-1".to_string(), "m-2".to_string(), "m-3".to_string()]);
    assert_eq!((r.updated, r.unchanged), (1, 1), "{:?}", r);
    assert_eq!(record_of(&app, "m-1")["direction"], "OUT");
    // one that fails when read again is an ordinary failure; the others are cleared
    let mut failed = connectors::failed_ids(&app.db, "Item", 10).unwrap();
    failed.sort();
    assert_eq!(failed, vec!["m-3".to_string(), "m-bad".to_string()]);
    assert_eq!(connectors::rereading(&app.db, "Item").unwrap(), 0);
    assert!(connectors::reread_ids(&app.db, "Item", 10).unwrap().is_empty());
    // an id the source did not give back is not asked for again
    connectors::mark_reread(&app.db, "Item", None).unwrap();
    testing::queue_fetch(vec![]);
    testing::queue_fetch(vec![]);
    connectors::pull_once(&app, "Item").unwrap();
    assert_eq!(connectors::rereading(&app.db, "Item").unwrap(), 0);
}

#[test]
fn reading_again_is_bounded_per_run() {
    let app = app();
    let changes: Vec<Change> = (0..connectors::REREAD_PER_RUN + 5).map(|i| up(&format!("m-{:03}", i), first())).collect();
    connectors::apply(&app, "Item", &changes).unwrap();
    assert_eq!(connectors::mark_reread(&app.db, "Item", None).unwrap(), connectors::REREAD_PER_RUN + 5);
    connectors::pull_once(&app, "Item").unwrap();
    assert_eq!(testing::fetched()[0].len(), connectors::REREAD_PER_RUN);
    assert_eq!(connectors::rereading(&app.db, "Item").unwrap(), 5);
    connectors::pull_once(&app, "Item").unwrap();
    assert_eq!(connectors::rereading(&app.db, "Item").unwrap(), 0);
}

#[test]
fn a_database_from_before_reading_again_gets_the_column() {
    let contract = app().contract;
    let db = crate::backends::open(":memory:").unwrap();
    db.execute_batch("CREATE TABLE _connector_items (entity TEXT NOT NULL, provider_id TEXT NOT NULL, record_id TEXT, removed INTEGER NOT NULL DEFAULT 0, error TEXT, first_seen TEXT NOT NULL, last_seen TEXT NOT NULL, PRIMARY KEY (entity, provider_id)); INSERT INTO _connector_items VALUES ('Item', 'm-1', 'r-1', 0, NULL, '2026-01-01', '2026-01-01');").unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    assert_eq!(connectors::rereading(&db, "Item").unwrap(), 0);
    assert_eq!(connectors::mark_reread(&db, "Item", None).unwrap(), 1);
    assert!(!connectors::is_filed(&db, "Item", "m-1"), "a marked item is read in full");
}
