//! `first(Entity, field, value, by, 'where')` in automations: the record that
//! comes first by a value, among those that match and the condition holds
//! for, with computed values worked out. Here an order line picks from the
//! lot with the earliest expiry that still has free stock (FEFO), and a job
//! goes to the technician with the fewest open jobs.
use crate::test_support::{open, root};
use keelson_core::automations::run_due;
use keelson_core::{changes, handle, App};
use serde_json::{json, Value};

const YAML: &str = r#"
keelson: 1
app: { name: first }
roles:
  staff: { title: Staff }
  bot: { title: Automations }
entities:
  Product:
    fields:
      sku: { type: text, required: true }
    access:
      - { roles: [staff, bot], allow: [all] }
  Lot:
    fields:
      product: { type: ref, entity: Product, required: true }
      code: { type: text }
      expiry: { type: date }
      qty: { type: number, required: true }
    computed:
      reserved: { type: number, rollup: { entity: Pick, via: lot, op: sum, field: qty } }
      available: { type: number, expr: "qty - coalesce(reserved, 0)" }
    access:
      - { roles: [staff, bot], allow: [all] }
  OrderLine:
    fields:
      product: { type: ref, entity: Product, required: true }
      qty: { type: number, required: true }
    access:
      - { roles: [staff, bot], allow: [all] }
  Pick:
    fields:
      line: { type: ref, entity: OrderLine, required: true }
      lot: { type: ref, entity: Lot }
      qty: { type: number }
    access:
      - { roles: [staff, bot], allow: [all] }
  Tech:
    fields:
      name: { type: text, required: true }
      team: { type: text, index: true }
    computed:
      open_jobs: { type: number, rollup: { entity: Job, via: tech, op: count } }
    access:
      - { roles: [staff, bot], allow: [all] }
  Job:
    fields:
      team: { type: text }
      tech: { type: ref, entity: Tech }
    access:
      - { roles: [staff, bot], allow: [all] }
automations:
  allocate:
    run_as: bot
    when: { entity: OrderLine, created: true }
    if: "first(Lot, product, product, expiry, 'available > 0') != null"
    do:
      - create:
          entity: Pick
          data:
            line: "id"
            lot: "first(Lot, product, product, expiry, 'available > 0')"
            qty: "min(qty, first(Lot, product, product, expiry, 'available > 0').available)"
  assign:
    run_as: bot
    when: { entity: Job, created: true }
    if: "tech == null"
    do:
      - update: { set: { tech: "first(Tech, team, team, open_jobs)" } }
"#;

fn app(yaml: &str) -> App {
    let (db, contract) = open(yaml);
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}
fn post(app: &App, ent: &str, body: Value) -> String {
    handle(&app.db, &app.contract, &root(), "POST", &format!("/api/v1/records/{}", ent), &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e)).1["id"].as_str().unwrap().to_string()
}
fn list(app: &App, ent: &str) -> Vec<Value> {
    handle(&app.db, &app.contract, &root(), "GET", &format!("/api/v1/records/{}?limit=100", ent), "").unwrap().1["items"].as_array().unwrap().clone()
}
fn run(app: &App) {
    while run_due(app, 100, 60_000).ran > 0 {}
}
fn check(y: &str) -> String {
    changes::parse_and_check(y).err().unwrap_or_default().join("\n")
}

#[test]
fn an_order_line_picks_from_the_earliest_expiry_with_free_stock() {
    let a = app(YAML);
    let milk = post(&a, "Product", json!({"sku": "MLK"}));
    let late = post(&a, "Lot", json!({"product": milk, "code": "L3", "expiry": "2027-03-01", "qty": 10}));
    let soon = post(&a, "Lot", json!({"product": milk, "code": "L1", "expiry": "2027-01-15", "qty": 4}));
    let undated = post(&a, "Lot", json!({"product": milk, "code": "L0", "qty": 50}));
    let _ = undated;
    // 6 wanted: the earliest lot has 4, so this pick takes 4 from it
    let l1 = post(&a, "OrderLine", json!({"product": milk, "qty": 6}));
    run(&a);
    let picks = list(&a, "Pick");
    assert_eq!(picks.len(), 1, "{:?}", picks);
    assert_eq!((picks[0]["lot"].as_str(), picks[0]["qty"].as_f64(), picks[0]["line"].as_str()), (Some(soon.as_str()), Some(4.0), Some(l1.as_str())));
    // that lot is now all reserved: the next line goes to the next expiry; a lot with no expiry comes last
    post(&a, "OrderLine", json!({"product": milk, "qty": 3}));
    run(&a);
    let picks = list(&a, "Pick");
    assert!(picks.iter().any(|p| p["lot"].as_str() == Some(late.as_str()) && p["qty"].as_f64() == Some(3.0)), "{:?}", picks);
}

#[test]
fn a_job_goes_to_the_technician_with_the_fewest_open_jobs() {
    let a = app(YAML);
    let ali = post(&a, "Tech", json!({"name": "Ali", "team": "north"}));
    let bee = post(&a, "Tech", json!({"name": "Bee", "team": "north"}));
    post(&a, "Tech", json!({"name": "Cat", "team": "south"}));
    post(&a, "Job", json!({"team": "north", "tech": ali}));
    let j = post(&a, "Job", json!({"team": "north"}));
    run(&a);
    let job = handle(&a.db, &a.contract, &root(), "GET", &format!("/api/v1/records/Job/{}", j), "").unwrap().1;
    assert_eq!(job["tech"].as_str(), Some(bee.as_str()), "Bee has none, Ali one; Cat is in another team");
    // largest first with `-`
    let yaml = YAML.replace("first(Tech, team, team, open_jobs)", "first(Tech, team, team, -open_jobs)");
    assert_eq!(check(&yaml), "");
}

#[test]
fn first_is_checked() {
    assert_eq!(check(YAML), "");
    let bad = |from: &str, to: &str, want: &str| {
        let e = check(&YAML.replace(from, to));
        assert!(e.contains(want), "expected `{}` in:\n{}", want, e);
    };
    bad("first(Tech, team, team, open_jobs)", "first(Tech, team, team, busy)", "`busy` (what it orders by) is not a field of Tech");
    bad("first(Tech, team, team, open_jobs)", "first(Tech, team, team, open_jobs, 'idle > 0')", "`idle` is not a field of Tech");
    bad("first(Tech, team, team, open_jobs)", "first(Tech, team, team, open_jobs, 'open_jobs >')", "does not parse");
    bad("first(Tech, team, team, open_jobs)", "first(Tech, team, team)", "takes 4 or 5 arguments");
    bad("first(Tech, team, team, open_jobs)", "first(Tech, name, team, open_jobs)", "index");
    bad(".available)\"", ".spare)\"", "`spare` is not a field of Lot");
}
