//! How an app is presented, as /api/v1/meta (and MCP describe_app) tells any
//! client: entity and field titles, the menu, list columns, header lines.
use crate::documents_tests::{workspace, T};
use keelson_core::changes;
use serde_json::{json, Value};

const APP: &str = r#"
keelson: 1
app: { name: sales, title: Sales }
roles:
  sales:   { title: Sales }
  manager: { title: Manager, inherits: [sales] }
entities:
  Customer:
    title: Business partner
    menu: { group: Sales, order: 2 }
    fields:
      company_name: { type: text, required: true }
      SST_number: { type: text }
      credit_limit: { type: money, label: Credit limit (MYR), read: [manager] }
  QuotationLine:
    menu: false
    access:
      - { roles: [sales], allow: [all] }
    fields:
      quotation: { type: ref, entity: Quotation, required: true, part_of: true }
      title: { type: text, required: true }
      amount: { type: money }
  Quotation:
    label: number
    menu: { group: Sales, order: 1 }
    list: [number, customer, status, display_total, cost]
    fields:
      number: { type: text }
      customer: { type: ref, entity: Customer }
      status: { type: enum, values: [Draft, Issued], default: Draft }
      created_by: { type: text }
      cost: { type: money, read: [manager] }
    computed:
      display_total: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: amount } }
"#;

fn meta(t: &mut T, key: &str) -> Value {
    let (c, m) = t.json(key, "GET", "/api/v1/meta", Value::Null);
    assert_eq!(c, 200, "{}", m);
    m
}

fn check(y: &str) -> String {
    changes::parse_and_check(y).err().unwrap_or_default().join("\n")
}

#[test]
fn meta_gives_every_entity_and_field_a_title() {
    let mut t = workspace(APP);
    let admin = t.admin.clone();
    let m = meta(&mut t, &admin);
    let e = &m["entities"];
    assert_eq!(e["Customer"]["title"], json!("Business partner"), "its own title");
    assert_eq!(e["QuotationLine"]["title"], json!("Quotation line"), "the name in words");
    assert_eq!(e["Quotation"]["fields"]["created_by"]["title"], json!("Created by"));
    assert_eq!(e["Customer"]["fields"]["SST_number"]["title"], json!("SST number"));
    assert_eq!(e["Customer"]["fields"]["credit_limit"]["title"], json!("Credit limit (MYR)"), "a label wins");
    assert_eq!(e["Quotation"]["computed"]["display_total"]["title"], json!("Display total"));
    assert!(check(&APP.replace("title: Business partner", "title: \"\"")).contains("Customer.title: must be text"));
}

#[test]
fn the_change_report_says_how_an_entity_is_shown_changes() {
    let mut t = workspace(APP);
    let admin = t.admin.clone();
    let next = APP.replace("title: Business partner", "title: Client").replace("menu: { group: Sales, order: 1 }", "menu: false").replace("    label: number\n", "    label: \"{number} {status}\"\n");
    let (c, r) = t.json(&admin, "POST", "/api/v1/changes/validate", json!({"contract": next}));
    assert_eq!(c, 200, "{}", r);
    let texts: Vec<&str> = r["changes"].as_array().unwrap().iter().filter_map(|x| x["text"].as_str()).collect();
    for want in ["Change how Customer is shown (title)", "Change how Quotation is shown (menu)", "Change how Quotation is shown (label)"] {
        assert!(texts.contains(&want), "`{}` not in {:?}", want, texts);
    }
}

#[test]
fn a_proposed_change_tells_each_owner_it_waits_for_review() {
    let mut t = workspace(APP);
    keelson_core::users::ensure(&t.s.app.db).unwrap();
    for (name, role) in [("olive", "owner"), ("uma", "use")] {
        t.s.app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, ?2, '', '', 1, '')", keelson_core::params![name, role]).unwrap();
    }
    let admin = t.admin.clone();
    let next = APP.replace("title: Business partner", "title: Client");
    let (c, r) = t.json(&admin, "POST", "/api/v1/changes", json!({"contract": next, "summary": "Call customers clients"}));
    assert_eq!(c, 201, "{}", r);
    let mut q = t.s.app.db.prepare("SELECT \"user\", title, body, url FROM _notifications").unwrap();
    let told: Vec<(String, String, String, String)> = q.query_map(keelson_core::params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().flatten().collect();
    assert_eq!(told.len(), 1, "only the owner, not a user: {:?}", told);
    assert_eq!((told[0].0.as_str(), told[0].1.as_str(), told[0].3.as_str()), ("olive", "Contract change to review", "#/Changes"));
    assert!(told[0].2.starts_with("Call customers clients (proposed by "), "{:?}", told[0]);
}

#[test]
fn meta_describes_the_menu() {
    let mut t = workspace(APP);
    let admin = t.admin.clone();
    let m = meta(&mut t, &admin);
    let e = &m["entities"];
    assert_eq!(e["Quotation"]["menu"], json!({"show": true, "group": "Sales", "path": ["Sales"], "order": 1}));
    assert_eq!(e["QuotationLine"]["menu"], json!({"show": false, "group": null, "path": [], "order": null}));
    // left out of the menu, not out of the API
    assert_eq!(t.json(&admin, "GET", "/api/v1/records/QuotationLine", Value::Null).0, 200);
    let add = |extra: &str| APP.replace("  Customer:\n    title: Business partner\n    menu: { group: Sales, order: 2 }\n", &format!("  Customer:\n    title: Business partner\n{}", extra));
    assert!(check(&add("    menu: Sales\n")).contains("Customer.menu: must be `false`"));
    assert!(check(&add("    menu: { group: Sales, position: 2 }\n")).contains("unknown option `position`"));
    assert!(check(&add("    menu: { order: first }\n")).contains("menu.order: must be a number"));
}

#[test]
fn meta_gives_the_list_columns_each_person_may_read() {
    let mut t = workspace(APP);
    let (admin, sales) = (t.admin.clone(), t.sales.clone());
    assert_eq!(meta(&mut t, &admin)["entities"]["Quotation"]["list"], json!(["number", "customer", "status", "display_total", "cost"]));
    assert_eq!(meta(&mut t, &sales)["entities"]["Quotation"]["list"], json!(["number", "customer", "status", "display_total"]), "not a column they may not read");
    assert_eq!(meta(&mut t, &admin)["entities"]["Customer"]["list"], Value::Null, "every field, as before");
    // sorting on a listed computed column still works on the server
    let (c, r) = t.json(&admin, "GET", "/api/v1/records/Quotation?sort=-display_total", Value::Null);
    assert_eq!(c, 200, "{}", r);
    let bad = |l: &str| check(&APP.replace("list: [number, customer, status, display_total, cost]", l));
    assert!(bad("list: [number, totl]").contains("Quotation.list: `totl` is not a field of Quotation"));
    assert!(bad("list: [number, number]").contains("listed twice"));
    assert!(bad("list: number").contains("Quotation.list: must be a list"));
}

#[test]
fn meta_gives_only_sections_this_person_may_read() {
    let with = APP.replace("    label: number", "    label: number\n    sections:\n      - { title: Details, fields: [number, cost, display_total] }\n      - { title: Internal, fields: [created_by], folded: true }")
        .replace("created_by: { type: text }", "created_by: { type: text, read: [manager] }");
    let mut t = workspace(&with);
    let (admin, sales) = (t.admin.clone(), t.sales.clone());
    assert_eq!(meta(&mut t, &admin)["entities"]["Quotation"]["sections"], json!([
        {"title": "Details", "fields": ["number", "cost", "display_total"]},
        {"title": "Internal", "fields": ["created_by"], "folded": true}
    ]));
    let m = meta(&mut t, &sales);
    assert_eq!(m["entities"]["Quotation"]["sections"], json!([{"title": "Details", "fields": ["number", "display_total"]}]));
    assert_eq!(m["entities"]["Customer"]["sections"], Value::Null);
}

#[test]
fn meta_gives_the_page_size_and_the_phone_card() {
    let with = APP.replace("    list: [number, customer, status, display_total, cost]\n", "    list: [number, customer, status, display_total, cost]\n    page_size: 40\n    card: { subtitle: [customer], amount: display_total, badge: status }\n");
    let mut t = workspace(&with);
    let (admin, sales) = (t.admin.clone(), t.sales.clone());
    let q = &meta(&mut t, &admin)["entities"]["Quotation"];
    assert_eq!(q["page_size"], json!(40));
    assert_eq!(q["card"], json!({"title": null, "subtitle": ["customer"], "amount": "display_total", "badge": "status", "meta": []}));
    let m = meta(&mut t, &sales);
    assert_eq!(m["entities"]["Customer"]["page_size"], Value::Null, "none unless the contract says");
    assert_eq!(m["entities"]["Customer"]["card"], Value::Null);
    // a name this person may not read is left out of the card
    let hidden = APP.replace("    list: [number, customer, status, display_total, cost]\n", "    card: { subtitle: [customer, cost], title: number }\n");
    let mut t = workspace(&hidden);
    let sales = t.sales.clone();
    assert_eq!(meta(&mut t, &sales)["entities"]["Quotation"]["card"]["subtitle"], json!(["customer"]));
    // the meta line: one or two more fields, the same read check
    let with_meta = APP.replace("    list: [number, customer, status, display_total, cost]\n", "    card: { badge: status, meta: [cost, created_by] }\n");
    let mut t = workspace(&with_meta);
    let (admin, sales) = (t.admin.clone(), t.sales.clone());
    assert_eq!(meta(&mut t, &admin)["entities"]["Quotation"]["card"]["meta"], json!(["cost", "created_by"]));
    assert_eq!(meta(&mut t, &sales)["entities"]["Quotation"]["card"]["meta"], json!(["created_by"]), "not a field they may not read");
    let bad = |extra: &str| check(&APP.replace("    list: [number, customer, status, display_total, cost]\n", &format!("    list: [number, customer, status, display_total, cost]\n{}", extra)));
    assert!(bad("    page_size: 500\n").contains("Quotation.page_size: must be a whole number from 1 to 200"));
    assert!(bad("    card: { amount: status }\n").contains("Quotation.card.amount: `status` must be a money or number"));
    assert!(bad("    card: { badge: stat }\n").contains("`stat` is not a field of Quotation"));
    assert!(bad("    card: { meta: [cost, number, status] }\n").contains("Quotation.card.meta: one or two fields"));
    assert!(bad("    card: { meta: [cots] }\n").contains("Quotation.card.meta: `cots` is not a field of Quotation"));
}

#[test]
fn a_header_names_its_lines_and_they_are_read_and_written_through_the_record_endpoints() {
    let mut t = workspace(APP);
    let (admin, sales, nobody) = (t.admin.clone(), t.sales.clone(), t.nobody.clone());
    let m = meta(&mut t, &sales);
    assert_eq!(m["entities"]["Quotation"]["parts"], json!([{"entity": "QuotationLine", "via": "quotation"}]));
    assert_eq!(m["entities"]["Customer"]["parts"], json!([]));
    assert_eq!(meta(&mut t, &nobody)["entities"]["Quotation"]["parts"], json!([]), "not lines they may never read");
    // what a header-and-lines screen does: one page of the header's lines with their names, then writes
    let (_, q) = t.json(&sales, "POST", "/api/v1/records/Quotation", json!({"number": "Q-1"}));
    let qid = q["id"].as_str().unwrap().to_string();
    let (_, other) = t.json(&admin, "POST", "/api/v1/records/Quotation", json!({"number": "Q-2"}));
    for (n, quote) in [(1, &qid), (2, &qid), (3, &other["id"].as_str().unwrap().to_string())] {
        let (c, r) = t.json(&sales, "POST", "/api/v1/records/QuotationLine", json!({"quotation": quote, "title": format!("Line {}", n), "amount": 100 * n}));
        assert_eq!(c, 201, "{}", r);
    }
    let (c, r) = t.json(&sales, "GET", &format!("/api/v1/records/QuotationLine?quotation={}&labels=1&limit=200", qid), Value::Null);
    assert_eq!(c, 200, "{}", r);
    assert_eq!(r["total"], json!(2), "only this header's lines");
    assert_eq!(r["_labels"]["Quotation"][&qid], json!("Q-1"));
    let (_, h) = t.json(&sales, "GET", &format!("/api/v1/records/Quotation/{}", qid), Value::Null);
    assert_eq!(h["display_total"].as_f64(), Some(300.0), "the header's total after its lines");
}

const MENU: &str = r#"
keelson: 1
app: { name: m, title: Menu }
roles:
  sales: { title: Sales }
  boss: { title: Boss }
menu_groups:
  Settings: { title: Administration, order: 900 }
entities:
  Rate:
    menu: { group: Settings, order: 5 }
    fields: { code: { type: text } }
  Customer:
    menu: { group: Sales, order: 20 }
    fields: { name: { type: text } }
  Quotation:
    menu: { group: [Sales, Quotes], order: 10 }
    fields: { number: { type: text }, status: { type: enum, values: [Draft, Issued], default: Draft } }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued]
      transitions:
        - { name: issue_now, from: [Draft], to: Issued }
        - { from: [Issued], to: Draft, title: Back to draft }
  Version:
    menu: { group: [Sales, Quotes], order: 11 }
    fields: { n: { type: number } }
  Task:
    menu: { order: 15 }
    fields: { title: { type: text } }
  Secret:
    menu: { group: Vault }
    access:
      - { roles: [boss], allow: [read] }
    fields: { x: { type: text } }
  Loose:
    fields: { y: { type: text } }
"#;

#[test]
fn the_menu_nests_groups_and_orders_them_by_what_is_inside() {
    let mut t = workspace(MENU);
    let (admin, sales) = (t.admin.clone(), t.sales.clone());
    let m = meta(&mut t, &admin);
    assert_eq!(m["entities"]["Quotation"]["menu"], json!({"show": true, "group": "Sales / Quotes", "path": ["Sales", "Quotes"], "order": 10}));
    // Sales takes the lowest order inside it (10, its Quotes group), so it comes before
    // Task (15); Settings has its own order (900) despite Rate's 5; Vault and Loose have
    // no order and keep contract order after the rest
    let tree = &m["menu"];
    let tops: Vec<&str> = tree.as_array().unwrap().iter().map(|x| x["group"].as_str().or(x["entity"].as_str()).unwrap()).collect();
    assert_eq!(tops, vec!["Sales", "Task", "Settings", "Vault", "Loose"]);
    assert_eq!(tree[0]["items"], json!([
        {"group": "Quotes", "title": "Quotes", "path": ["Sales", "Quotes"], "items": [{"entity": "Quotation", "title": "Quotation"}, {"entity": "Version", "title": "Version"}]},
        {"entity": "Customer", "title": "Customer"},
    ]));
    assert_eq!(tree[2]["title"], json!("Administration"), "a group's own title");
    // a group with nothing this person may know is not named at all
    let tops: Vec<String> = meta(&mut t, &sales)["menu"].as_array().unwrap().iter().filter_map(|x| x["group"].as_str().map(String::from)).collect();
    assert!(!tops.contains(&"Vault".to_string()), "{:?}", tops);
    // moves get a name for people
    let ts = &m["entities"]["Quotation"]["lifecycle"]["transitions"];
    assert_eq!(ts[0]["title"], json!("Issue now"));
    assert_eq!(ts[1]["title"], json!("Back to draft"));
    // the checks
    let bad = |from: &str, to: &str| check(&MENU.replace(from, to));
    assert!(bad("group: [Sales, Quotes], order: 10", "group: [], order: 10").contains("Quotation.menu.group: must be"));
    assert!(bad("group: [Sales, Quotes], order: 10", "group: [Sales, 3], order: 10").contains("Quotation.menu.group: must be"));
    assert!(bad("Settings: { title: Administration, order: 900 }", "Setings: { order: 900 }").contains("menu_groups.Setings: no entity is listed under"));
    assert!(bad("title: Administration, order: 900", "title: Administration, order: last").contains("menu_groups.Settings.order"));
    assert!(bad("title: Administration, order: 900", "colour: red").contains("unknown option `colour`"));
    assert_eq!(check(MENU), "");
}
