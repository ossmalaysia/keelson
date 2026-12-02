//! Search across the app (search.rs): `GET /api/v1/search` and MCP
//! `search_records` find records by name and searchable fields, never by a
//! field or a record the person may not read.
use crate::documents_tests::{workspace, T};
use serde_json::{json, Value};

const APP: &str = r#"
keelson: 1
app: { name: s, title: Search }
roles:
  sales:   { title: Sales }
  manager: { title: Manager, inherits: [sales] }
entities:
  Customer:
    label: name
    menu: { group: People, order: 2 }
    fields:
      name: { type: text, required: true }
      code: { type: text, searchable: true }
      secret: { type: text, searchable: true, read: [manager] }
      city: { type: text }
  Deal:
    label: "{number} {title}"
    menu: { group: Work, order: 1 }
    fields:
      number: { type: text }
      title: { type: text, required: true }
      owner: { type: text }
    access:
      - { roles: [sales], allow: [read, create, update], where: "owner == user.name" }
      - { roles: [manager], allow: [all] }
  Rate:
    label: currency
    search: false
    fields:
      currency: { type: text, required: true }
  Line:
    menu: false
    fields:
      name: { type: text, required: true }
  Note:
    menu: false
    search: true
    fields:
      name: { type: text, required: true }
  Bare:
    fields:
      amount: { type: money }
"#;

fn search(t: &mut T, key: &str, q: &str) -> Value {
    let (c, r) = t.json(key, "GET", &format!("/api/v1/search?{}", q), Value::Null);
    assert_eq!(c, 200, "{}", r);
    r
}

fn found(r: &Value) -> Vec<(String, String)> {
    r["items"].as_array().unwrap().iter().map(|i| (i["entity"].as_str().unwrap().to_string(), i["label"].as_str().unwrap_or("").to_string())).collect()
}

fn add(t: &mut T, key: &str, ent: &str, body: Value) {
    let (c, r) = t.json(key, "POST", &format!("/api/v1/records/{}", ent), body);
    assert_eq!(c, 201, "{}", r);
}

fn seeded() -> T {
    let mut t = workspace(APP);
    let admin = t.admin.clone();
    add(&mut t, &admin, "Customer", json!({"name": "Acme Trading", "code": "ACM", "secret": "zebra plan", "city": "Ipoh"}));
    add(&mut t, &admin, "Customer", json!({"name": "Big Acme Holdings", "code": "BAH"}));
    add(&mut t, &admin, "Deal", json!({"number": "D-1", "title": "Acme renewal", "owner": "sales"}));
    add(&mut t, &admin, "Deal", json!({"number": "D-2", "title": "Acme expansion", "owner": "someone"}));
    add(&mut t, &admin, "Rate", json!({"currency": "ACME"}));
    add(&mut t, &admin, "Line", json!({"name": "Acme line"}));
    add(&mut t, &admin, "Note", json!({"name": "Acme note"}));
    t
}

#[test]
fn finds_records_by_name_and_searchable_fields_in_menu_order() {
    let mut t = seeded();
    let admin = t.admin.clone();
    let r = search(&mut t, &admin, "q=acme");
    // Work (order 1) before People (order 2); names starting with the text first within one;
    // not Rate (search: false) nor Line (not in the menu); Note (search: true) although not in the menu
    let mut got = found(&r);
    got[..2].sort();
    assert_eq!(
        got,
        vec![
            ("Deal".into(), "D-1 Acme renewal".into()),
            ("Deal".into(), "D-2 Acme expansion".into()),
            ("Customer".into(), "Acme Trading".into()),
            ("Customer".into(), "Big Acme Holdings".into()),
            ("Note".into(), "Acme note".into()),
        ]
    );
    assert_eq!(r["truncated"], json!(false));
    assert_eq!(r["items"][2]["match"], json!({"field": "name", "value": "Acme Trading"}));
    // a searchable field that is not the name; a field that is neither is not searched
    let r = search(&mut t, &admin, "q=bah");
    assert_eq!(found(&r), vec![("Customer".into(), "Big Acme Holdings".into())]);
    assert_eq!(r["items"][0]["match"], json!({"field": "code", "value": "BAH"}));
    assert!(found(&search(&mut t, &admin, "q=ipoh")).is_empty(), "city is not searchable");
    // ignoring case, and LIKE's wildcards are plain characters
    assert_eq!(found(&search(&mut t, &admin, "q=ACME%20TRAD")).len(), 1);
    assert!(found(&search(&mut t, &admin, "q=%25")).is_empty());
    assert!(found(&search(&mut t, &admin, "q=_")).is_empty());
    assert!(found(&search(&mut t, &admin, "q=")).is_empty());
    // only some entities: even one left out of the search, if asked for by name
    assert_eq!(found(&search(&mut t, &admin, "q=acme&entity=Rate")), vec![("Rate".into(), "ACME".into())]);
    assert_eq!(t.json(&admin, "GET", "/api/v1/search?q=a&entity=Nope", Value::Null).0, 404);
    assert_eq!(t.json(&admin, "GET", "/api/v1/search?q=a&colour=red", Value::Null).0, 400);
}

#[test]
fn never_matches_a_field_or_a_record_the_person_may_not_read() {
    let mut t = seeded();
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    // `secret` is read: [manager]: matching on it would give its value away
    assert!(found(&search(&mut t, &sales, "q=zebra")).is_empty());
    assert_eq!(found(&search(&mut t, &manager, "q=zebra")), vec![("Customer".into(), "Acme Trading".into())]);
    // the `where` rule: sales see only their own deal
    let deals: Vec<String> = found(&search(&mut t, &sales, "q=acme")).into_iter().filter(|x| x.0 == "Deal").map(|x| x.1).collect();
    assert_eq!(deals, vec!["D-1 Acme renewal".to_string()]);
    // someone with no role reads no deal at all
    let nobody = t.nobody.clone();
    assert!(found(&search(&mut t, &nobody, "q=acme")).iter().all(|x| x.0 != "Deal"));
}

#[test]
fn the_answer_is_bounded_and_says_when_it_was_cut_short() {
    let mut t = seeded();
    let admin = t.admin.clone();
    for n in 0..8 {
        add(&mut t, &admin, "Customer", json!({"name": format!("Zed {}", n)}));
    }
    let r = search(&mut t, &admin, "q=zed");
    assert_eq!(r["items"].as_array().unwrap().len(), 5, "five from one entity by default");
    assert_eq!(r["truncated"], json!(true));
    let r = search(&mut t, &admin, "q=zed&per_entity=20&limit=3");
    assert_eq!(r["items"].as_array().unwrap().len(), 3);
    assert_eq!(r["truncated"], json!(true));
    let r = search(&mut t, &admin, "q=zed&per_entity=20");
    assert_eq!(r["items"].as_array().unwrap().len(), 8);
    assert_eq!(r["truncated"], json!(false));
}

#[test]
fn mcp_search_records_is_the_same_search() {
    let mut t = seeded();
    let sales = t.sales.clone();
    let (_, out) = t.json(&sales, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "search_records", "arguments": {"q": "acme ren", "entities": ["Deal"]}}}));
    assert_eq!(out["result"]["isError"], json!(false), "{}", out);
    let v: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(found(&v), vec![("Deal".into(), "D-1 Acme renewal".into())]);
    let (_, out) = t.json(&sales, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "search_records", "arguments": {"q": "zebra"}}}));
    let v: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(v["items"], json!([]), "not through a field they may not read");
}

#[test]
fn search_is_a_checked_contract_option() {
    let bad = keelson_core::changes::parse_and_check(&APP.replace("search: false", "search: maybe")).err().unwrap_or_default().join("\n");
    assert!(bad.contains("Rate.search: must be true"), "{}", bad);
}
