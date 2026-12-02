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
fn meta_describes_the_menu() {
    let mut t = workspace(APP);
    let admin = t.admin.clone();
    let m = meta(&mut t, &admin);
    let e = &m["entities"];
    assert_eq!(e["Quotation"]["menu"], json!({"show": true, "group": "Sales", "order": 1}));
    assert_eq!(e["QuotationLine"]["menu"], json!({"show": false, "group": null, "order": null}));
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
