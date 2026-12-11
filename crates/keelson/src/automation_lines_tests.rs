//! Automations that add lines (`create` inside a `for_each`, `from`, and a
//! `via` through another record): opening a cycle count adds one line per
//! stock record in its zone, each through the rules as the automation's role,
//! never twice; and the contract checks.
use crate::test_support::{open, root};
use keelson_core::automations::run_due;
use keelson_core::{changes, handle, users, App};
use serde_json::{json, Value};

const BASE: &str = r#"
app: { title: Counts, timezone: "+08:00" }
roles:
  ops_bot: { title: Automations }
entities:
  Zone:
    fields:
      code: { type: text, required: true }
    access:
      - { roles: [ops_bot], allow: [read] }
  Bin:
    fields:
      code: { type: text, required: true }
      zone: { type: ref, entity: Zone, required: true }
    access:
      - { roles: [ops_bot], allow: [read] }
  BinStock:
    fields:
      bin: { type: ref, entity: Bin, required: true }
      qty: { type: number, required: true }
    access:
      - { roles: [ops_bot], allow: [read] }
  Count:
    fields:
      zone: { type: ref, entity: Zone, required: true }
      note: { type: text }
    access:
      - { roles: [ops_bot], allow: [read, update] }
  CountLine:
    fields:
      count: { type: ref, entity: Count, required: true, part_of: true }
      bin_stock: { type: ref, entity: BinStock, required: true }
      expected: { type: number }
    access:
      - { roles: [ops_bot], allow: [read, create] }
automations:
  count_lines:
    title: A new count lists every stocked bin in its zone
    run_as: ops_bot
    when: { entity: Count, created: true }
    do:
      - for_each:
          entity: BinStock
          from: zone
          via: bin.zone
          where: "qty > 0"
          do:
            - create: { entity: CountLine, link: count, data: { bin_stock: "id", expected: "qty" } }
"#;

fn app(src: &str) -> App {
    let (db, contract) = open(src);
    users::ensure(&db).unwrap();
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

fn post(app: &App, ent: &str, body: Value) -> String {
    let r = handle(&app.db, &app.contract, &root(), "POST", &format!("/api/v1/records/{}", ent), &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e)).1;
    r["id"].as_str().unwrap().to_string()
}

fn lines(app: &App) -> Vec<(String, f64)> {
    let items = handle(&app.db, &app.contract, &root(), "GET", "/api/v1/records/CountLine", "").unwrap().1["items"].as_array().unwrap().clone();
    let mut out: Vec<(String, f64)> = items.iter().map(|l| (l["bin_stock"].as_str().unwrap().to_string(), l["expected"].as_f64().unwrap())).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn run(app: &App) {
    while run_due(app, 100, 60_000).ran > 0 {}
}

#[test]
fn a_new_count_gets_one_line_per_stocked_bin_in_its_zone() {
    let app = app(BASE);
    let (a, b) = (post(&app, "Zone", json!({"code": "A"})), post(&app, "Zone", json!({"code": "B"})));
    let a1 = post(&app, "Bin", json!({"code": "A-01", "zone": a}));
    let a2 = post(&app, "Bin", json!({"code": "A-02", "zone": a}));
    let b1 = post(&app, "Bin", json!({"code": "B-01", "zone": b}));
    let s1 = post(&app, "BinStock", json!({"bin": a1, "qty": 4}));
    let s2 = post(&app, "BinStock", json!({"bin": a2, "qty": 9}));
    post(&app, "BinStock", json!({"bin": a2, "qty": 0}));
    post(&app, "BinStock", json!({"bin": b1, "qty": 7}));
    let count = post(&app, "Count", json!({"zone": a}));
    run(&app);
    let mut want = vec![(s1, 4.0), (s2, 9.0)];
    want.sort_by(|x, y| x.0.cmp(&y.0));
    assert_eq!(lines(&app), want, "zone A's stocked records only");
    let items = handle(&app.db, &app.contract, &root(), "GET", "/api/v1/records/CountLine", "").unwrap().1;
    assert!(items["items"].as_array().unwrap().iter().all(|l| l["count"] == count.as_str()), "each a line of the count");
    // run again: nothing made twice
    run(&app);
    assert_eq!(lines(&app).len(), 2);
}

#[test]
fn the_contract_check_names_what_is_wrong_with_lines() {
    let bad = |from: &str, to: &str| -> String {
        let src = BASE.replace(from, to);
        assert_ne!(src, BASE, "the replacement must apply");
        changes::parse_and_check(&src).map(|_| ()).unwrap_err().join("\n")
    };
    for (from, to, says) in [
        ("from: zone", "from: note", "from: `note` must be a ref field of Count"),
        ("via: bin.zone", "via: bin", "via: `bin` must be a ref field of BinStock that points at Zone (the record `from` points at)"),
        ("via: bin.zone", "via: bin.zone.code", "goes through 3 links"),
        ("link: count", "link: bin_stock", "link: `bin_stock` must be a ref field of CountLine that points at Count"),
        ("link: count,", "link: count, as: line,", "cannot be named"),
        ("bin_stock: \"id\"", "bin_stock: \"id\", count: \"id\"", "`link` sets it"),
        ("- create: { entity: CountLine", "- notify: { to: ops_bot, title: Hi }\n            - create: { entity: CountLine", "cannot notify"),
    ] {
        let e = bad(from, to);
        assert!(e.contains(says), "{to}: {e}");
    }
}
