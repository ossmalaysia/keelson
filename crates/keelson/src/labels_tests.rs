//! Record labels: what a record is called where another record points at it
//! (`label:` on an entity, and `?labels=1` on lists and MCP `list_records`).
use crate::documents_tests::{workspace, T};
use keelson_core::changes;
use serde_json::{json, Value};

const CRM: &str = r#"
keelson: 1
app: { name: crm, title: CRM }
roles:
  sales:   { title: Sales }
  manager: { title: Manager, inherits: [sales] }
entities:
  Company:
    label: "{code} {company_name}"
    fields:
      code: { type: text }
      company_name: { type: text, required: true }
  Customer:
    fields:
      owner: { type: text }
      company_name: { type: text, required: true }
      company: { type: ref, entity: Company }
    access:
      - { roles: [sales], allow: [read], where: "owner == user.name" }
      - { roles: [manager], allow: [all] }
  Secret:
    fields:
      name: { type: text, required: true, read: [manager] }
  Deal:
    fields:
      title: { type: text, required: true }
      amount: { type: money }
      customer: { type: ref, entity: Customer }
      company: { type: ref, entity: Company }
      secret: { type: ref, entity: Secret }
"#;

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn post(t: &mut T, ent: &str, body: Value) -> String {
    let admin = t.admin.clone();
    let (c, r) = t.json(&admin, "POST", &format!("/api/v1/records/{}", ent), body);
    assert_eq!(c, 201, "{}", r);
    id(&r)
}

#[test]
fn a_list_names_the_records_it_points_at_as_each_person_may_see_them() {
    let mut t = workspace(CRM);
    let (admin, sales, manager) = (t.admin.clone(), t.sales.clone(), t.manager.clone());
    let co = post(&mut t, "Company", json!({"code": "C-1", "company_name": "Happy Co"}));
    let mine = post(&mut t, "Customer", json!({"owner": "sales", "company_name": "Happy Client", "company": co}));
    let theirs = post(&mut t, "Customer", json!({"owner": "someone", "company_name": "Other Client"}));
    let sec = post(&mut t, "Secret", json!({"name": "Project X"}));
    let d1 = post(&mut t, "Deal", json!({"title": "First deal", "customer": mine, "company": co, "secret": sec}));
    post(&mut t, "Deal", json!({"title": "Second deal", "customer": theirs}));

    // an admin: every record named, the listed ones too
    let (c, r) = t.json(&admin, "GET", "/api/v1/records/Deal?labels=1", Value::Null);
    assert_eq!(c, 200, "{}", r);
    assert_eq!(r["_labels"]["Company"][&co], json!("C-1 Happy Co"), "a template label: {}", r);
    assert_eq!(r["_labels"]["Customer"][&mine], json!("Happy Client"), "the default: the first required text field");
    assert_eq!(r["_labels"]["Customer"][&theirs], json!("Other Client"));
    assert_eq!(r["_labels"]["Secret"][&sec], json!("Project X"));
    assert_eq!(r["_labels"]["Deal"][&d1], json!("First deal"), "the listed records are named as well");
    assert_eq!(r["items"].as_array().unwrap().iter().find(|d| d["id"] == json!(d1)).unwrap()["customer"], json!(mine), "the values themselves stay ids");

    // sales: only the customer they may read, and no name made of a field they may not read
    let (_, r) = t.json(&sales, "GET", "/api/v1/records/Deal?labels=1", Value::Null);
    assert_eq!(r["_labels"]["Customer"], json!({ mine.clone(): "Happy Client" }), "{}", r);
    assert!(r["_labels"].get("Secret").is_none(), "the Secret's name has a read list: {}", r);
    assert_eq!(r["_labels"]["Company"][&co], json!("C-1 Happy Co"));
    let (_, r) = t.json(&manager, "GET", "/api/v1/records/Deal?labels=1", Value::Null);
    assert_eq!(r["_labels"]["Secret"][&sec], json!("Project X"));

    // without the flag nothing changes; `labels` is never taken for a filter
    let (_, r) = t.json(&admin, "GET", "/api/v1/records/Deal", Value::Null);
    assert!(r.get("_labels").is_none());
    let (c, r) = t.json(&admin, "GET", "/api/v1/records/Deal?labels=1&title=First%20deal&limit=1", Value::Null);
    assert_eq!(c, 200, "{}", r);
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
    assert!(r["_labels"]["Customer"].get(&theirs).is_none(), "only the page is named: {}", r);

    // one record: the same names under `_labels`
    let (_, r) = t.json(&sales, "GET", &format!("/api/v1/records/Deal/{}?labels=1", d1), Value::Null);
    assert_eq!(r["_labels"]["Customer"][&mine], json!("Happy Client"), "{}", r);
    assert_eq!(r["_labels"]["Deal"][&d1], json!("First deal"));
    assert!(r["_labels"].get("Secret").is_none());
    let (_, r) = t.json(&sales, "GET", &format!("/api/v1/records/Deal/{}", d1), Value::Null);
    assert!(r.get("_labels").is_none());

    // /meta says how each entity is named, to whom it may say so
    let (_, m) = t.json(&admin, "GET", "/api/v1/meta", Value::Null);
    assert_eq!(m["entities"]["Company"]["label"], json!("{code} {company_name}"));
    assert_eq!(m["entities"]["Customer"]["label"], json!("{company_name}"));
    assert_eq!(m["entities"]["Deal"]["label"], json!("{title}"));
    let (_, m) = t.json(&sales, "GET", "/api/v1/meta", Value::Null);
    assert_eq!(m["entities"]["Secret"]["label"], Value::Null, "made from a field sales may not read");

    // MCP: the same names, for the page returned
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "list_records", "arguments": {"entity": "Deal", "labels": true, "limit": 1, "filter": {"title": "First deal"}}}});
    let actor = crate::test_support::root();
    let out = keelson_core::mcp::handle(&mut t.s.app, &actor, &msg).unwrap();
    let body: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["_labels"]["Customer"], json!({ mine.clone(): "Happy Client" }), "{}", body);
    assert_eq!(body["_labels"]["Company"][&co], json!("C-1 Happy Co"));
    let msg = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "get_record", "arguments": {"entity": "Deal", "id": d1, "labels": true}}});
    let out = keelson_core::mcp::handle(&mut t.s.app, &actor, &msg).unwrap();
    let body: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["_labels"]["Secret"][&sec], json!("Project X"), "{}", body);
}

#[test]
fn a_page_reads_only_the_records_it_points_at() {
    let mut t = workspace(CRM);
    let admin = t.admin.clone();
    let cos: Vec<String> = (0..60).map(|i| post(&mut t, "Company", json!({"code": format!("C-{}", i), "company_name": format!("Co {}", i)}))).collect();
    for i in 0..40 {
        post(&mut t, "Deal", json!({"title": format!("Deal {}", i), "company": cos[i % 3]}));
    }
    let rows = |t: &mut T, q: &str| {
        let before = t.s.app.db.reads().rows;
        let (c, r) = t.json(&admin, "GET", &format!("/api/v1/records/Deal?limit=10{}", q), Value::Null);
        assert_eq!(c, 200, "{}", r);
        (t.s.app.db.reads().rows - before, r)
    };
    let (plain, _) = rows(&mut t, "");
    let (named, r) = rows(&mut t, "&labels=1");
    assert_eq!(r["_labels"]["Company"].as_object().unwrap().len(), 3);
    assert!(named - plain <= 3, "naming a page of deals read {} more rows, not just the 3 companies it points at", named - plain);
}

#[test]
fn labels_is_a_word_of_the_api_even_beside_a_field_called_labels() {
    let mut t = workspace(&CRM.replace("      amount: { type: money }\n", "      amount: { type: money }\n      labels: { type: text }\n"));
    let admin = t.admin.clone();
    let d = post(&mut t, "Deal", json!({"title": "Tagged", "labels": "urgent"}));
    let (c, r) = t.json(&admin, "GET", "/api/v1/records/Deal?labels=1", Value::Null);
    assert_eq!(c, 200, "{}", r);
    assert_eq!(r["total"], json!(1), "not a filter on the field: {}", r);
    assert_eq!(r["_labels"]["Deal"][&d], json!("Tagged"));
    let (_, r) = t.json(&admin, "GET", &format!("/api/v1/records/Deal/{}?labels=1", d), Value::Null);
    assert_eq!(r["labels"], json!("urgent"));
    assert_eq!(r["_labels"]["Deal"][&d], json!("Tagged"));
}

#[test]
fn the_contract_check_refuses_a_label_it_cannot_make() {
    let bad = |from: &str, to: &str, want: &str| {
        let e = changes::parse_and_check(&CRM.replace(from, to)).err().unwrap_or_default().join("\n");
        assert!(e.contains(want), "expected `{}` in:\n{}", want, e);
    };
    bad("label: \"{code} {company_name}\"", "label: \"{code} {nme}\"", "Company.label: `nme` is not a field of Company");
    bad("label: \"{code} {company_name}\"", "label: up\n    computed:\n      up: { type: text, expr: \"upper(company_name)\" }", "`up` is worked out");
    bad("  Deal:\n    fields:\n", "  Deal:\n    label: customer\n    fields:\n", "Deal.label: `customer` is a link");
    bad("label: \"{code} {company_name}\"", "label: \"{code|fancy}\"", "unknown format");
    bad("label: \"{code} {company_name}\"", "label: \"{{just text}}\"", "names no field");
}

#[test]
fn a_list_sorted_on_a_link_goes_by_the_name_it_points_at() {
    let mut t = workspace(CRM);
    let (admin, sales) = (t.admin.clone(), t.sales.clone());
    // made in an order that is neither by name nor by id
    let zeta = post(&mut t, "Customer", json!({"owner": "sales", "company_name": "Zeta Trading"}));
    let alpha = post(&mut t, "Customer", json!({"owner": "someone", "company_name": "alpha works"}));
    let mid = post(&mut t, "Customer", json!({"owner": "sales", "company_name": "Mid Co"}));
    for (title, c) in [("to mid", Some(&mid)), ("to zeta", Some(&zeta)), ("to nobody", None), ("to alpha", Some(&alpha))] {
        post(&mut t, "Deal", json!({"title": title, "customer": c}));
    }
    let titles = |t: &mut T, who: &String, q: &str| -> Vec<String> {
        let (c, r) = t.json(who, "GET", &format!("/api/v1/records/Deal?{q}"), Value::Null);
        assert_eq!(c, 200, "{}", r);
        r["items"].as_array().unwrap().iter().map(|d| d["title"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(titles(&mut t, &admin, "sort=customer"), ["to alpha", "to mid", "to zeta", "to nobody"], "by name, ignoring case; no link last");
    assert_eq!(titles(&mut t, &admin, "sort=-customer"), ["to zeta", "to mid", "to alpha", "to nobody"]);
    assert_eq!(titles(&mut t, &admin, "sort=customer&limit=2&offset=1"), ["to mid", "to zeta"]);
    // a name the person may not read gives nothing away: it sorts as no name
    for (q, first) in [("sort=customer", ["to mid", "to zeta"]), ("sort=-customer", ["to zeta", "to mid"])] {
        let mut got = titles(&mut t, &sales, q);
        assert_eq!(got[..2], first, "{q}");
        got[2..].sort();
        assert_eq!(got[2..], ["to alpha", "to nobody"], "{q}: both sort as no name");
    }
}
