//! Documents end to end through the HTTP core, on a real SQLite database and
//! a real `files/` folder: drafts, freezing on a move, re-issue, audience,
//! access, and what the contract check refuses.
use crate::{backends, filestore};
use keelson_core::auth::{self, Scope};
use keelson_core::http::{Request, Response, Server};
use keelson_core::{changes, oauth, users, App};
use serde_json::{json, Value};
use std::rc::Rc;

pub const SAMPLE: &str = include_str!("quotation_sample.yaml");
/// The same quotation as a free HTML template (the advanced option).
pub const TEMPLATE_SAMPLE: &str = include_str!("quotation_template_sample.yaml");

/// A tiny PNG header and some bytes: what the asset check reads. `tag` makes each one different.
pub fn png(tag: &str) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    b.extend_from_slice(tag.as_bytes());
    b
}

pub struct T {
    pub s: Server,
    pub admin: String,
    pub builder: String,
    pub sales: String,
    pub manager: String,
    pub nobody: String,
    /// The workspace's folder; its files are in `files/`.
    pub dir: std::path::PathBuf,
}

/// A workspace with the sample contract (or another), its own files folder,
/// and API keys: an admin, a builder, a sales person, a manager and someone
/// with no role.
pub fn workspace(yaml: &str) -> T {
    workspace_with(yaml, |d| Rc::new(filestore::LocalDir { dir: d.join("files") }))
}

/// `workspace`, with the file store `store` makes from the workspace's folder.
pub fn workspace_with(yaml: &str, store: impl FnOnce(&std::path::Path) -> Rc<dyn keelson_core::files::FileStore>) -> T {
    workspace_on(yaml, store, false)
}

/// `workspace_with`; `no_undo` gives it a database that cannot undo a write,
/// as on the Cloudflare Worker.
pub fn workspace_on(yaml: &str, store: impl FnOnce(&std::path::Path) -> Rc<dyn keelson_core::files::FileStore>, no_undo: bool) -> T {
    let dir = std::env::temp_dir().join(format!("keelson-docs-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("k.db");
    let db = if no_undo { backends::open_without_transactions(path.to_str().unwrap()) } else { backends::open(path.to_str().unwrap()) }.unwrap();
    auth::ensure(&db).unwrap();
    oauth::ensure(&db).unwrap();
    users::ensure(&db).unwrap();
    changes::ensure(&db).unwrap();
    let contract = changes::parse_and_check(yaml).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &contract).unwrap();
    changes::record_version(&db, yaml, "test", None, "test").unwrap();
    let key = |name: &str, scope: Scope, roles: &[&str]| auth::create(&db, name, scope, &roles.iter().map(|r| r.to_string()).collect::<Vec<_>>()).unwrap();
    let (admin, builder, sales, manager, nobody) =
        (key("admin", Scope::Owner, &[]), key("builder", Scope::Build, &["manager"]), key("sales", Scope::Use, &["sales"]), key("manager", Scope::Use, &["manager"]), key("nobody", Scope::Use, &[]));
    let files: Option<Rc<dyn keelson_core::files::FileStore>> = Some(store(&dir));
    let app = App { db, contract, contract_path: dir.join("contract.yaml").to_string_lossy().to_string(), throttle: users::Throttle::default(), files };
    T { s: Server::new(app, "", false, false), admin, builder, sales, manager, nobody, dir }
}

impl T {
    pub fn call(&mut self, key: &str, method: &str, path: &str, body: Vec<u8>, extra: &[(&str, &str)]) -> Response {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let mut headers = vec![("Host".to_string(), "localhost".to_string()), ("Authorization".to_string(), format!("Bearer {}", key))];
        headers.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        self.s.handle(&Request { method: method.into(), path: path.into(), query: query.into(), body, headers, peer_loopback: true, peer_ip: Some("127.0.0.1".into()) })
    }
    pub fn json(&mut self, key: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
        let b = if body.is_null() { vec![] } else { body.to_string().into_bytes() };
        let r = self.call(key, method, path, b, &[("Content-Type", "application/json")]);
        (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
    }
    pub fn upload_asset(&mut self, key: &str, name: &str, bytes: Vec<u8>) -> (u16, Value) {
        let r = self.call(key, "PUT", &format!("/api/v1/assets/{}", name), bytes, &[("X-Filename", "logo.png"), ("Content-Type", "image/png")]);
        (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
    }
    pub fn header(r: &Response, name: &str) -> String {
        r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).unwrap_or_default()
    }
    /// A quotation with two lines (one with a cost only managers may see).
    fn quotation(&mut self) -> String {
        let admin = self.admin.clone();
        let (_, co) = self.json(&admin, "POST", "/api/v1/records/Company", json!({"name": "Anchor Sprint Sdn Bhd", "registration": "202101012345 (1234567-X)", "address": "Level 5, Menara A\nKuala Lumpur", "about": "We build business apps."}));
        let (_, cu) = self.json(&admin, "POST", "/api/v1/records/Customer", json!({"name": "Sinar Maju Sdn Bhd", "address": "12 Jalan Besar\nPetaling Jaya"}));
        let (c, q) = self.json(&admin, "POST", "/api/v1/records/Quotation", json!({"company": co["id"], "customer": cu["id"], "date": "2026-11-30", "tax_rate": 8, "internal_note": "Discount approved by Jazz"}));
        assert_eq!(c, 201, "{}", q);
        let id = q["id"].as_str().unwrap().to_string();
        let (c, l) = self.json(&admin, "POST", "/api/v1/records/QuotationLine", json!({"quotation": id, "position": 2, "title": "Support", "quantity": 12, "unit_price": 150, "cost": 90}));
        assert_eq!(c, 201, "{}", l);
        self.json(&admin, "POST", "/api/v1/records/QuotationLine", json!({"quotation": id, "position": 1, "title": "Keelson setup", "detail": "Contract & roles", "bullets": "Workshop\nTraining", "quantity": 1, "unit_price": 4500.5, "cost": 1200}));
        id
    }
    fn doc(&mut self, key: &str, path: &str) -> (u16, String) {
        let r = self.call(key, "GET", path, vec![], &[]);
        (r.status, String::from_utf8_lossy(&r.body).to_string())
    }
}

#[test]
fn a_draft_is_rendered_now_with_a_banner_and_safe_headers() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    assert_eq!(t.upload_asset(&admin, "logo", png("logo-1")).0, 201);
    let id = t.quotation();
    let r = t.call(&admin, "GET", &format!("/api/v1/documents/Quotation/{}/quotation", id), vec![], &[]);
    let html = String::from_utf8_lossy(&r.body).to_string();
    assert_eq!(r.status, 200, "{}", html);
    assert!(r.content_type.starts_with("text/html"));
    assert!(html.contains("keelson-draft") && html.contains("DRAFT"), "{}", html);
    assert!(html.contains("QUOTATION") && html.contains("Sinar Maju Sdn Bhd") && html.contains("Petaling Jaya"));
    assert!(html.contains("data:image/png;base64,"), "the logo is inside the document");
    assert!(html.contains("4,500.50") && html.contains("1,800.00") && html.contains("Contract &amp; roles") && html.contains("<li>Training</li>"));
    assert!(html.contains("30/11/2026"));
    assert!(html.find("Keelson setup").unwrap() < html.find("Support").unwrap(), "lines sorted by position");
    // no stamp before it is issued: the template only asks for it on a final document
    let csp = T::header(&r, "Content-Security-Policy");
    assert!(csp.contains("default-src 'none'") && !csp.contains("script"), "{}", csp);
    assert_eq!(T::header(&r, "X-Content-Type-Options"), "nosniff");
    assert!(T::header(&r, "Content-Disposition").starts_with("inline"));
    // the data object for front-ends and AI
    let (c, data) = t.json(&admin, "GET", &format!("/api/v1/documents/Quotation/{}/quotation?format=json", id), Value::Null);
    assert_eq!(c, 200);
    assert_eq!(data["doc"]["final"], json!(false));
    assert_eq!(data["lines"].as_array().unwrap().len(), 2);
    // 4,500.50 + 12 x 150 = 6,300.50, plus 8% tax per line (360.04 + 144.00)
    assert!((data["record"]["total"].as_f64().unwrap() - 6804.54).abs() < 0.001, "{}", data["record"]);
}

#[test]
fn issuing_freezes_version_1_and_it_never_changes() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("logo-1"));
    t.upload_asset(&admin, "stamp", png("stamp-1"));
    let id = t.quotation();
    let q = format!("/api/v1/records/Quotation/{}", id);
    let (c, r) = t.json(&admin, "PATCH", &q, json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", r);
    let number = r["number"].as_str().unwrap().to_string();
    let path = format!("/api/v1/documents/Quotation/{}/quotation", id);
    let first = t.call(&admin, "GET", &path, vec![], &[]);
    let v1 = String::from_utf8_lossy(&first.body).to_string();
    assert_eq!(first.status, 200);
    assert!(!v1.contains("keelson-draft") && v1.contains(&number) && v1.contains("alt=\"stamp\""), "{}", v1);
    assert!(T::header(&first, "Content-Disposition").contains(&format!("{}.html", number)));
    let (_, list) = t.json(&admin, "GET", &format!("/api/v1/documents/Quotation/{}", id), Value::Null);
    let versions = list["items"][0]["versions"].as_array().unwrap().clone();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0]["version"], json!(1));
    assert_eq!(versions[0]["assets"], json!({"logo": 1, "stamp": 1}));
    // change the customer, a line and the logo: version 1 stays exactly as issued
    let (_, data) = t.json(&admin, "GET", &format!("{}?format=json", path), Value::Null);
    let cust = data["record"]["customer_name"].clone();
    assert_eq!(cust, json!("Sinar Maju Sdn Bhd"));
    let cid = t.json(&admin, "GET", &q, Value::Null).1["customer"].as_str().unwrap().to_string();
    t.json(&admin, "PATCH", &format!("/api/v1/records/Customer/{}", cid), json!({"name": "Renamed Bhd"}));
    t.upload_asset(&admin, "logo", png("logo-2"));
    let again = t.call(&admin, "GET", &path, vec![], &[]);
    assert_eq!(again.body, first.body, "a kept document is never rendered again");
    // the draft view shows the record as it is now
    let (_, now) = t.doc(&admin, &format!("{}?preview=1", path));
    assert!(now.contains("Renamed Bhd") && now.contains("keelson-draft"));
    // revise and issue again: version 2, and version 1 is still there
    assert_eq!(t.json(&admin, "PATCH", &q, json!({"status": "Revised"})).0, 200);
    assert_eq!(t.json(&admin, "PATCH", &q, json!({"status": "Issued"})).0, 200);
    let (_, v2) = t.doc(&admin, &path);
    assert!(v2.contains("Renamed Bhd") && v2.contains(&number), "same number on a re-issue");
    let (_, old) = t.doc(&admin, &format!("{}?version=1", path));
    assert_eq!(old, v1);
    let (_, list) = t.json(&admin, "GET", &format!("/api/v1/documents/Quotation/{}", id), Value::Null);
    let versions = list["items"][0]["versions"].as_array().unwrap().clone();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[1]["assets"]["logo"], json!(2));
    assert_eq!(t.doc(&admin, &format!("{}?version=9", path)).0, 404);
}

#[test]
fn a_document_that_cannot_be_made_refuses_the_move() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    // no logo uploaded: the quotation cannot be issued
    let id = t.quotation();
    let q = format!("/api/v1/records/Quotation/{}", id);
    let (c, e) = t.json(&admin, "PATCH", &q, json!({"status": "Issued"}));
    assert_eq!(c, 422, "{}", e);
    assert_eq!(e["error"]["code"], json!("render_failed"));
    assert!(e["error"]["message"].as_str().unwrap().contains("logo"));
    let (_, rec) = t.json(&admin, "GET", &q, Value::Null);
    assert_eq!(rec["status"], json!("Draft"));
    assert_eq!(rec["number"], Value::Null, "a refused move uses no number");
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let (c, rec) = t.json(&admin, "PATCH", &q, json!({"status": "Issued"}));
    assert_eq!(c, 200);
    assert!(rec["number"].as_str().unwrap().ends_with("-0001"), "{}", rec["number"]);
}

#[test]
fn a_customer_document_never_shows_internal_fields_even_to_an_admin() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    let id = t.quotation();
    let (_, data) = t.json(&admin, "GET", &format!("/api/v1/documents/Quotation/{}/quotation?format=json", id), Value::Null);
    let rec = data["record"].as_object().unwrap();
    assert!(!rec.contains_key("internal_note") && !rec.contains_key("cost_total"), "{:?}", rec.keys());
    assert!(rec.contains_key("subtotal") && rec.contains_key("customer_name"));
    for l in data["lines"].as_array().unwrap() {
        assert!(l.get("cost").is_none() && l.get("cost_amount").is_none() && l.get("amount").is_some(), "{}", l);
    }
    let (_, html) = t.doc(&admin, &format!("/api/v1/documents/Quotation/{}/quotation", id));
    assert!(!html.contains("Discount approved"));
    // an internal document follows the viewer's own rules
    let (manager, sales) = (t.manager.clone(), t.sales.clone());
    let (_, m) = t.json(&manager, "GET", &format!("/api/v1/documents/Quotation/{}/costing?format=json", id), Value::Null);
    assert_eq!(m["record"]["internal_note"], json!("Discount approved by Jazz"));
    assert!(m["lines"][0].get("cost_amount").is_some());
    let (c, s) = t.json(&sales, "GET", &format!("/api/v1/documents/Quotation/{}/costing?format=json", id), Value::Null);
    assert_eq!(c, 200);
    assert!(s["record"].get("internal_note").is_none() && s["record"].get("cost_total").is_none());
    assert!(s["lines"][0].get("cost_amount").is_none());
    let (_, html) = t.doc(&sales, &format!("/api/v1/documents/Quotation/{}/costing", id));
    assert!(!html.contains("Discount approved") && !html.contains("1,200.00"), "{}", html);
}

#[test]
fn only_people_who_can_read_the_record_see_its_documents() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    let id = t.quotation();
    let nobody = t.nobody.clone();
    for p in ["", "/quotation", "/quotation?format=json"] {
        let (c, _) = t.doc(&nobody, &format!("/api/v1/documents/Quotation/{}{}", id, p));
        assert_eq!(c, 404, "{}", p);
    }
    let (c, _) = t.doc(&admin, &format!("/api/v1/documents/Quotation/{}/nope", id));
    assert_eq!(c, 404);
    // the template is not handed out in /meta
    let (_, meta) = t.json(&admin, "GET", "/api/v1/meta", Value::Null);
    assert_eq!(meta["entities"]["Quotation"]["documents"]["quotation"]["title"], json!("Quotation"));
    assert!(meta["entities"]["Quotation"]["documents"]["quotation"].get("template").is_none());
    assert!(meta["entities"]["Quotation"]["documents"]["quotation"].get("layout").is_none());
    assert_eq!(meta["entities"]["Quotation"]["documents"]["quotation"]["pdf"], json!(true));
}

#[test]
fn a_kept_internal_document_is_not_shown_to_someone_who_sees_less() {
    let yaml = SAMPLE.replace("      costing:\n        title: Costing sheet\n        audience: internal\n", "      costing:\n        title: Costing sheet\n        audience: internal\n        freeze_on: issue\n");
    let mut t = workspace(&yaml);
    let (admin, manager, sales) = (t.admin.clone(), t.manager.clone(), t.sales.clone());
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let id = t.quotation();
    assert_eq!(t.json(&manager, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"})).0, 200);
    let p = format!("/api/v1/documents/Quotation/{}/costing", id);
    let (c, html) = t.doc(&manager, &p);
    assert_eq!(c, 200);
    assert!(html.contains("Discount approved"));
    assert_eq!(t.doc(&sales, &p).0, 403, "made with a manager's rights");
}

#[test]
fn the_contract_check_refuses_bad_templates() {
    let check = |y: String| changes::parse_and_check(&y).err().unwrap_or_default().join("\n");
    const SAMPLE: &str = TEMPLATE_SAMPLE;
    // an asset the contract does not declare
    let e = check(SAMPLE.replace("asset('stamp')", "asset('signature')"));
    assert!(e.contains("asset('signature') is not declared"), "{}", e);
    // a field a customer may not see
    let e = check(SAMPLE.replace("<b>{{ record.customer_name }}</b>", "<b>{{ record.internal_note }}</b>"));
    assert!(e.contains("record.internal_note is not shown to a customer"), "{}", e);
    let e = check(SAMPLE.replace("{{ money(line.unit_price) }}", "{{ money(line.cost) }}"));
    assert!(e.contains("line.cost is not shown to a customer"), "{}", e);
    // worked out from a hidden value
    let e = check(SAMPLE.replace("{{ money(line.unit_price) }}", "{{ money(line.cost_amount) }}"));
    assert!(e.contains("line.cost_amount is not shown"), "{}", e);
    // a misspelt field, a broken template, a move that does not exist
    assert!(check(SAMPLE.replace("record.customer_address|nl2br", "record.cust_address|nl2br")).contains("record.cust_address is not a field"));
    assert!(check(SAMPLE.replace("{% endfor %}</ul>", "</ul>")).contains("documents.quotation.template"));
    assert!(check(SAMPLE.replace("freeze_on: issue", "freeze_on: send")).contains("freeze_on: must name a move"));
    assert!(check(SAMPLE.replace("audience: customer", "audience: public")).contains("audience: must be internal, customer or supplier"));
    // an internal document may show everything
    assert!(changes::parse_and_check(&SAMPLE.replace("<p>{{ record.internal_note }}</p>", "<p>{{ record.internal_note }} {{ record.cost_total }}</p>")).is_ok());
}

#[test]
fn a_runaway_template_runs_out_of_fuel() {
    let yaml = SAMPLE.replace("<h1>Costing {{ record.number }}</h1>", "{% for i in range(100000) %}{% for j in range(100000) %}x{% endfor %}{% endfor %}");
    let mut t = workspace(&yaml);
    let admin = t.admin.clone();
    let id = t.quotation();
    let started = std::time::Instant::now();
    let r = t.call(&admin, "GET", &format!("/api/v1/documents/Quotation/{}/costing", id), vec![], &[]);
    let body: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(r.status, 422, "{}", body);
    assert_eq!(body["error"]["code"], json!("render_failed"));
    assert!(body["error"]["message"].as_str().unwrap().to_lowercase().contains("fuel"), "{}", body);
    assert!(started.elapsed().as_secs() < 10);
}

/// The review's case: a customer document over a record with a rollup of
/// records sales can never read, a lookup into an entity sales cannot read,
/// and a line sales may not read (a `where` rule). Managers read everything.
const LEAKY: &str = r#"keelson: 1
app: { name: t, title: T }
roles:
  sales: { title: Sales }
  manager: { title: Manager }
entities:
  Supplier:
    fields:
      name: { type: text, required: true }
      secret_terms: { type: text }
    access:
      - { roles: [manager], allow: [all] }
  Quotation:
    fields:
      number: { type: text }
      supplier: { type: ref, entity: Supplier }
      note: { type: text }
      margin_note: { type: text, read: [manager] }
      status: { type: enum, values: [Draft, Issued, Revised], default: Draft }
    computed:
      supplier_terms: { type: text, expr: "supplier.secret_terms" }
      hidden_total: { type: money, rollup: { entity: PurchaseOrder, via: quotation, op: sum, field: cost } }
    access:
      - { roles: [sales, manager], allow: [all] }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued, Revised]
      transitions:
        - { name: issue, from: [Draft, Revised], to: Issued }
        - { name: revise, from: [Issued], to: Revised }
    documents:
      quote:
        title: Quote
        audience: customer
        lines: { entity: Line, via: quotation, sort: position }
        freeze_on: issue
        template: |
          <html><body><h1>{{ record.number }}</h1>{{ record.note }}
          {% for l in lines %}<p>{{ l.title }}</p>{% endfor %}
          {% for k, v in record|items %}<i>{{k}}={{v}}</i>{% endfor %}
          </body></html>
      internal:
        title: Internal
        lines: { entity: Line, via: quotation, sort: position }
        freeze_on: issue
        template: |
          <p>{{ record.note }}</p>{% for l in lines %}<p>{{ l.title }}</p>{% endfor %}
  PurchaseOrder:
    fields:
      quotation: { type: ref, entity: Quotation }
      cost: { type: money }
    access:
      - { roles: [manager], allow: [all] }
  Line:
    fields:
      quotation: { type: ref, entity: Quotation, required: true }
      position: { type: number, default: 1 }
      title: { type: text, required: true }
      internal: { type: bool, default: false }
    access:
      - { roles: [manager], allow: [all] }
      - { roles: [sales], allow: [all], where: "internal == false" }
"#;

/// A quotation of LEAKY with a supplier's secret terms, a purchase order
/// costing 777.25 and two lines (one internal). Returns (quotation, public line, internal line).
fn leaky_quotation(t: &mut T) -> (String, String, String) {
    let (admin, sales) = (t.admin.clone(), t.sales.clone());
    let (_, sup) = t.json(&admin, "POST", "/api/v1/records/Supplier", json!({"name": "SupCo", "secret_terms": "REBATE 40%"}));
    let (c, q) = t.json(&sales, "POST", "/api/v1/records/Quotation", json!({"number": "Q1", "note": "hello", "supplier": sup["id"]}));
    assert_eq!(c, 201, "{}", q);
    let id = q["id"].as_str().unwrap().to_string();
    t.json(&admin, "POST", "/api/v1/records/PurchaseOrder", json!({"quotation": id, "cost": 777.25}));
    let (_, l1) = t.json(&sales, "POST", "/api/v1/records/Line", json!({"quotation": id, "title": "public line"}));
    let (_, l2) = t.json(&admin, "POST", "/api/v1/records/Line", json!({"quotation": id, "title": "INTERNAL LINE", "internal": true, "position": 2}));
    (id, l1["id"].as_str().unwrap().to_string(), l2["id"].as_str().unwrap().to_string())
}

fn mcp_data(t: &mut T, key: &str, id: &str, doc: &str, extra: Value) -> (bool, String) {
    let mut args = json!({"entity": "Quotation", "id": id, "document": doc});
    for (k, v) in extra.as_object().into_iter().flatten() {
        args[k] = v.clone();
    }
    let (_, out) = t.json(key, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "get_document_data", "arguments": args}}));
    (out["result"]["isError"] == json!(true), out["result"]["content"][0]["text"].as_str().unwrap_or("").to_string())
}

fn leaks(s: &str) -> Vec<&'static str> {
    ["777.25", "REBATE", "INTERNAL LINE", "hidden_total", "supplier_terms"].into_iter().filter(|x| s.contains(x)).collect()
}

#[test]
fn a_customer_document_shows_a_viewer_only_what_they_may_read() {
    let mut t = workspace(LEAKY);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let (id, _, _) = leaky_quotation(&mut t);
    let p = format!("/api/v1/documents/Quotation/{}/quote", id);
    // the draft: HTML, JSON and MCP all leave out the rollup, the lookup and the line
    let (c, html) = t.doc(&sales, &p);
    assert_eq!(c, 200, "{}", html);
    assert!(html.contains("public line") && html.contains("note=hello"), "{}", html);
    assert!(leaks(&html).is_empty(), "{:?} in {}", leaks(&html), html);
    let (c, data) = t.json(&sales, "GET", &format!("{}?format=json", p), Value::Null);
    assert_eq!(c, 200);
    assert!(leaks(&data.to_string()).is_empty(), "{}", data);
    assert_eq!(data["lines"].as_array().unwrap().len(), 1);
    let (err, text) = mcp_data(&mut t, &sales, &id, "quote", json!({}));
    assert!(!err, "{}", text);
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), data, "MCP gives exactly the JSON");
    // a manager may read all of it, and a customer document has no `read` list in the way
    let (_, m) = t.json(&manager, "GET", &format!("{}?format=json", p), Value::Null);
    assert_eq!(m["record"]["hidden_total"], json!(777.25));
    assert_eq!(m["record"]["supplier_terms"], json!("REBATE 40%"));
    assert_eq!(m["lines"].as_array().unwrap().len(), 2);
    assert!(m["record"].get("margin_note").is_none(), "a `read` list is never shown to a customer");

    // sales may not issue it: the customer would get a copy without the total,
    // the lookup and the line they cannot see. Refused, and nothing changes.
    let q = format!("/api/v1/records/Quotation/{}", id);
    let (c, e) = t.json(&sales, "PATCH", &q, json!({"status": "Issued"}));
    assert_eq!(c, 403, "{}", e);
    assert_eq!(e["error"]["message"], json!("you cannot issue this Quotation: the customer document `Quote` would leave out things you may not see; ask someone who can"));
    assert!(leaks(&e.to_string()).is_empty());
    assert_eq!(t.json(&manager, "GET", &q, Value::Null).1["status"], json!("Draft"));
    let n: i64 = t.s.app.db.query_row("SELECT COUNT(*) FROM _documents", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);

    // issued by a manager: it shows what sales may not read, so sales cannot open it
    assert_eq!(t.json(&manager, "PATCH", &q, json!({"status": "Issued"})).0, 200);
    let (c, html) = t.doc(&manager, &p);
    assert_eq!(c, 200);
    assert!(!html.contains("keelson-draft") && html.contains("INTERNAL LINE") && html.contains("777.25"), "{}", html);
    assert_eq!(t.doc(&sales, &p).0, 403);
    assert_eq!(t.json(&sales, "GET", &format!("{}?format=json", p), Value::Null).0, 403);
    let (err, text) = mcp_data(&mut t, &sales, &id, "quote", json!({}));
    assert!(err && leaks(&text).is_empty(), "{}", text);
}

/// A sales person who sees everything a customer document shows issues it,
/// and opens what they issued.
#[test]
fn someone_who_sees_all_a_customer_document_shows_may_issue_it() {
    let mut t = workspace(SAMPLE);
    let (admin, sales) = (t.admin.clone(), t.sales.clone());
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let id = t.quotation();
    let (c, r) = t.json(&sales, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", r);
    let (c, html) = t.doc(&sales, &format!("/api/v1/documents/Quotation/{}/quotation", id));
    assert_eq!(c, 200);
    assert!(html.contains("Keelson setup") && html.contains("Support") && !html.contains("keelson-draft"));
}

#[test]
fn an_admin_issuing_a_customer_document_still_leaves_read_lists_out() {
    // the cost and internal note of the sample quotation (kept from v1: see also the test above)
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let id = t.quotation();
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"})).0, 200);
    let p = format!("/api/v1/documents/Quotation/{}/quotation", id);
    let (_, data) = t.json(&admin, "GET", &format!("{}?format=json", p), Value::Null);
    assert!(data["record"].get("internal_note").is_none() && data["record"].get("cost_total").is_none(), "{}", data["record"]);
    assert!(data["lines"].as_array().unwrap().iter().all(|l| l.get("cost").is_none() && l.get("cost_amount").is_none()));
    // and sales, who reads every field it shows, can open it
    let sales = t.sales.clone();
    assert_eq!(t.doc(&sales, &p).0, 200);
}

#[test]
fn deleting_a_line_does_not_lock_anyone_out_of_a_kept_document() {
    let mut t = workspace(LEAKY);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let (id, public, internal) = leaky_quotation(&mut t);
    assert_eq!(t.json(&manager, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"})).0, 200);
    let p = format!("/api/v1/documents/Quotation/{}/internal", id);
    assert_eq!(t.doc(&manager, &p).0, 200);
    assert_eq!(t.doc(&sales, &p).0, 403, "it lists a line sales may not read");
    assert_eq!(t.json(&manager, "DELETE", &format!("/api/v1/records/Line/{}", internal), Value::Null).0, 200);
    assert_eq!(t.json(&manager, "DELETE", &format!("/api/v1/records/Line/{}", public), Value::Null).0, 200);
    let (c, html) = t.doc(&manager, &p);
    assert_eq!(c, 200, "the issuer still opens it");
    assert!(html.contains("INTERNAL LINE"));
    assert_eq!(t.doc(&sales, &p).0, 403, "a deleted line is judged by its kept copy: still internal");
}

#[test]
fn a_deleted_record_takes_its_documents_out_of_reach() {
    let mut t = workspace(LEAKY);
    let manager = t.manager.clone();
    let (id, public, internal) = leaky_quotation(&mut t);
    assert_eq!(t.json(&manager, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"})).0, 200);
    let (_, pos) = t.json(&manager, "GET", "/api/v1/records/PurchaseOrder", Value::Null);
    for x in pos["items"].as_array().unwrap() {
        t.json(&manager, "DELETE", &format!("/api/v1/records/PurchaseOrder/{}", x["id"].as_str().unwrap()), Value::Null);
    }
    for l in [public, internal] {
        t.json(&manager, "DELETE", &format!("/api/v1/records/Line/{}", l), Value::Null);
    }
    assert_eq!(t.json(&manager, "DELETE", &format!("/api/v1/records/Quotation/{}", id), Value::Null).0, 200);
    for p in ["", "/quote", "/quote?version=1", "/internal?format=json"] {
        assert_eq!(t.doc(&manager, &format!("/api/v1/documents/Quotation/{}{}", id, p)).0, 404, "{}", p);
    }
    // kept as the record of what was sent
    let n: i64 = t.s.app.db.query_row("SELECT COUNT(*) FROM _documents WHERE record_id = ?1", keelson_core::params![id], |r| r.get(0)).unwrap();
    assert_eq!(n, 2);
}

fn files_in(t: &T) -> usize {
    std::fs::read_dir(t.dir.join("files")).map(|d| d.count()).unwrap_or(0)
}

#[test]
fn a_move_refused_by_its_second_document_leaves_no_file_behind() {
    // `costing` also kept on issue, and placed so it renders first; the quotation needs the stamp
    let yaml = SAMPLE.replace("      costing:\n        title: Costing sheet\n        audience: internal\n", "      costing:\n        title: Costing sheet\n        audience: internal\n        freeze_on: issue\n");
    let mut t = workspace(&yaml);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    let id = t.quotation();
    let before = files_in(&t);
    let (c, e) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 422, "{}", e);
    assert!(e["error"]["message"].as_str().unwrap().contains("stamp"), "{}", e);
    assert_eq!(files_in(&t), before, "nothing written to the file store");
    let n: i64 = t.s.app.db.query_row("SELECT COUNT(*) FROM _documents", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    t.upload_asset(&admin, "stamp", png("s"));
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"})).0, 200);
    assert_eq!(files_in(&t), before + 4, "the stamp, the quotation's HTML and PDF, and the costing sheet");
}

/// A store like the Worker's: bytes it is "fetching" cannot be read yet.
pub struct Fetching {
    pub inner: filestore::LocalDir,
    pub pending: Rc<std::cell::RefCell<std::collections::HashSet<String>>>,
}

impl keelson_core::files::FileStore for Fetching {
    fn put(&self, id: &str, bytes: &[u8]) -> Result<(), String> {
        self.inner.put(id, bytes)
    }
    fn get(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        self.inner.get(id)
    }
    fn delete(&self, id: &str) -> Result<(), String> {
        self.inner.delete(id)
    }
    fn read(&self, id: &str) -> Result<Vec<u8>, String> {
        if self.pending.borrow().contains(id) {
            return Err("being fetched".into());
        }
        self.inner.read(id)
    }
    fn fetching(&self, id: &str) -> bool {
        self.pending.borrow().contains(id)
    }
}

#[test]
fn bytes_still_being_fetched_refuse_a_write_before_it_writes() {
    let pending: Rc<std::cell::RefCell<std::collections::HashSet<String>>> = Default::default();
    let p2 = pending.clone();
    let mut t = workspace_with(SAMPLE, move |d| Rc::new(Fetching { inner: filestore::LocalDir { dir: d.join("files") }, pending: p2 }));
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let stamp: String = t.s.app.db.query_row("SELECT file_id FROM _asset_versions WHERE name = 'stamp'", keelson_core::params![], |r| r.get(0)).unwrap();
    let id = t.quotation();
    // the stamp is named by the template but a draft does not use it: still refused, nothing run past it
    let logo: String = t.s.app.db.query_row("SELECT file_id FROM _asset_versions WHERE name = 'logo'", keelson_core::params![], |r| r.get(0)).unwrap();
    pending.borrow_mut().insert(stamp.clone());
    pending.borrow_mut().insert(logo);
    let _ = keelson_core::files::take_fetch_refused();
    let (c, e) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 503, "{}", e);
    assert_eq!(e["error"]["code"], json!("fetch_needed"));
    let msg = e["error"]["message"].as_str().unwrap();
    assert!(msg.contains("logo") && msg.contains("stamp"), "every pending asset asked for at once: {}", msg);
    assert!(keelson_core::files::take_fetch_refused(), "the host is told running it again is safe");
    let (_, rec) = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null);
    assert_eq!(rec["status"], json!("Draft"));
    assert_eq!(rec["number"], Value::Null);
    // fetched: the same request now runs once and is not refused
    pending.borrow_mut().clear();
    let (c, _) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 200);
    assert!(!keelson_core::files::take_fetch_refused(), "a write that went through is never flagged to run again");
}

#[test]
fn bytes_the_host_could_not_store_leave_no_row_pointing_at_them() {
    use keelson_core::files::{forget_unstored, Unstored};
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l1"));
    t.upload_asset(&admin, "logo", png("l2"));
    t.upload_asset(&admin, "stamp", png("s"));
    let db = |t: &T, sql: &str| -> String { t.s.app.db.query_row(sql, keelson_core::params![], |r| r.get::<_, String>(0)).unwrap() };
    // an asset version: removed, and the asset goes back to version 1
    let v2 = db(&t, "SELECT file_id FROM _asset_versions WHERE name = 'logo' AND version = 2");
    assert_eq!(forget_unstored(&t.s.app.db, &v2, b""), Unstored::Asset);
    let (_, list) = t.json(&admin, "GET", "/api/v1/assets", Value::Null);
    let logo = list["items"].as_array().unwrap().iter().find(|a| a["name"] == json!("logo")).unwrap().clone();
    assert_eq!(logo["current_version"], json!(1), "{}", logo);
    // a kept document: its HTML moves into the database and it still opens
    let id = t.quotation();
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"})).0, 200);
    let p = format!("/api/v1/documents/Quotation/{}/quotation", id);
    let (_, before) = t.doc(&admin, &p);
    let fid = db(&t, "SELECT file_id FROM _documents");
    assert_eq!(forget_unstored(&t.s.app.db, &fid, before.as_bytes()), Unstored::Document);
    std::fs::remove_file(t.dir.join("files").join(&fid)).unwrap();
    assert_eq!(t.doc(&admin, &p), (200, before));
    assert_eq!(forget_unstored(&t.s.app.db, "nothing", b""), Unstored::Unknown);
}

#[test]
fn a_quotation_of_a_thousand_lines_renders_within_its_fuel() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    let id = t.quotation();
    // stored directly: a thousand writes through the API would test the API, not the render
    for i in 0..998 {
        let data = json!({"quotation": id, "position": 3 + i, "title": format!("Item {}", i), "detail": "a\nb", "bullets": "one\ntwo", "quantity": 2, "unit_price": 10});
        t.s.app
            .db
            .execute("INSERT INTO \"QuotationLine\" (id, data, version, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)", keelson_core::params![keelson_core::new_id(), data.to_string(), "2026-11-30T00:00:00Z"])
            .unwrap();
    }
    let started = std::time::Instant::now();
    let (c, html) = t.doc(&admin, &format!("/api/v1/documents/Quotation/{}/quotation", id));
    assert_eq!(c, 200, "{}", &html[..html.len().min(500)]);
    assert!(html.contains("Item 997") && html.contains("20.00"));
    assert!(started.elapsed().as_secs() < 30);
}

#[test]
fn the_skill_shows_the_same_sample() {
    assert!(include_str!("../../../skills/keelson/SKILL.md").contains(SAMPLE), "skills/keelson/SKILL.md must carry quotation_sample.yaml unchanged");
}

/// LEAKY with an internal document whose file name is made of values sales
/// may not read: a lookup into Supplier and a rollup over PurchaseOrder.
fn leaky_named() -> String {
    LEAKY.replace("      internal:\n        title: Internal\n", "      internal:\n        title: Internal\n        filename: \"{supplier_terms}-{hidden_total}.html\"\n")
}

#[test]
fn the_list_names_a_kept_version_only_to_someone_who_may_open_it() {
    let mut t = workspace(&leaky_named());
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let (id, _, _) = leaky_quotation(&mut t);
    assert_eq!(t.json(&manager, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"})).0, 200);
    let list = format!("/api/v1/documents/Quotation/{}", id);
    let internal = |l: &Value| l["items"].as_array().unwrap().iter().find(|d| d["name"] == json!("internal")).unwrap()["versions"][0].clone();
    let (_, m) = t.json(&manager, "GET", &list, Value::Null);
    let mv = internal(&m);
    assert_eq!(mv["filename"], json!("REBATE 40%-777.25.html"));
    assert_eq!(mv["may_open"], json!(true));
    assert!(mv["sha256"].is_string() && mv["size"].is_number());
    let (c, s) = t.json(&sales, "GET", &list, Value::Null);
    assert_eq!(c, 200);
    assert!(leaks(&s.to_string()).is_empty(), "{}", s);
    let sv = internal(&s);
    assert_eq!(sv["version"], json!(1));
    assert!(sv["rendered_at"].is_string());
    assert_eq!(sv["may_open"], json!(false));
    assert!(sv.get("filename").is_none() && sv.get("sha256").is_none() && sv.get("size").is_none(), "{}", sv);
    assert_eq!(t.doc(&sales, &format!("{}/internal", list)).0, 403);
    // a draft's file name is made from what the viewer may read
    let r = t.call(&sales, "GET", &format!("{}/internal?preview=1", list), vec![], &[]);
    assert_eq!(r.status, 200);
    let d = T::header(&r, "Content-Disposition");
    assert!(!d.contains("REBATE") && !d.contains("777.25"), "{}", d);
}

#[test]
fn a_customer_document_cannot_be_named_after_what_a_customer_may_not_see() {
    let check = |y: String| changes::parse_and_check(&y).err().unwrap_or_default().join("\n");
    let e = check(SAMPLE.replace("filename: \"{number}.pdf\"", "filename: \"{number}-{internal_note}.pdf\""));
    assert!(e.contains("filename: `{internal_note}` is not shown to a customer"), "{}", e);
    let e = check(SAMPLE.replace("filename: \"{number}.pdf\"", "filename: \"{cost_total}.pdf\""));
    assert!(e.contains("filename: `{cost_total}` is not shown to a customer"), "{}", e);
    assert!(changes::parse_and_check(&SAMPLE.replace("filename: \"{number}.pdf\"", "filename: \"{number}-{customer_name}.pdf\"")).is_ok());
}

#[test]
fn an_issued_document_shows_the_record_as_the_move_writes_it() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let id = t.quotation();
    // the move and a new tax rate in one write: each line's tax reads the rate through its link
    let (c, r) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued", "tax_rate": 10}));
    assert_eq!(c, 200, "{}", r);
    let p = format!("/api/v1/documents/Quotation/{}/quotation", id);
    let (_, kept) = t.json(&admin, "GET", &format!("{}?format=json", p), Value::Null);
    assert_eq!(kept["doc"]["final"], json!(true));
    let taxes: Vec<f64> = kept["lines"].as_array().unwrap().iter().map(|l| l["tax"].as_f64().unwrap()).collect();
    assert_eq!(taxes, vec![450.05, 180.0], "{}", kept["lines"]);
    assert_eq!(kept["record"]["tax_rate"], json!(10));
    assert!((kept["record"]["tax"].as_f64().unwrap() - 630.05).abs() < 1e-9, "{}", kept["record"]);
    assert!((kept["record"]["total"].as_f64().unwrap() - 6930.55).abs() < 1e-9, "{}", kept["record"]);
    // the same as the record now says
    let (_, rec) = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null);
    assert_eq!(rec["tax"], kept["record"]["tax"]);
    let (_, html) = t.doc(&admin, &p);
    assert!(html.contains("450.05") && html.contains("6,930.55"), "{}", html);
}

/// The sample, with a stand-in for a document that fails for one record only.
fn failing_on_attention() -> String {
    SAMPLE.replace("  stamp: { kind: image, title: Company stamp, use: documents }\n", "  stamp: { kind: image, title: Company stamp, use: documents }\n  never: { kind: image, title: Never uploaded }\n").replace(
        "          - box: { title:",
        "          - image: { asset: never }\n            when: \"attention == 'FAIL'\"\n          - box: { title:",
    )
}

fn count(t: &T, sql: &str) -> i64 {
    t.s.app.db.query_row(sql, keelson_core::params![], |r| r.get(0)).unwrap()
}

#[test]
fn a_batch_that_fails_leaves_no_document_file_behind() {
    let mut t = workspace(&failing_on_attention());
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let (q1, q2) = (t.quotation(), t.quotation());
    t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", q2), json!({"attention": "FAIL"}));
    let before = files_in(&t);
    let op = |q: &str| json!({"method": "PATCH", "path": format!("/api/v1/records/Quotation/{}", q), "body": {"status": "Issued"}});
    // the first quotation's document is made and stored, the second cannot be
    let (c, e) = t.json(&admin, "POST", "/api/v1/batch", json!({"operations": [op(&q1), op(&q2)]}));
    assert_eq!(c, 422, "{}", e);
    assert_eq!(e["error"]["code"], json!("render_failed"));
    assert_eq!(e["error"]["operation"], json!(1));
    assert_eq!(files_in(&t), before, "the first document's file is deleted with the batch");
    assert_eq!(count(&t, "SELECT COUNT(*) FROM _documents"), 0);
    assert_eq!(count(&t, "SELECT COUNT(*) FROM _sequences"), 0, "no number used");
    // a rule that fails at the end: nothing was rendered before it, nothing left
    // (the line is part of the quotation, so adding it re-checks the quotation's rule)
    let yaml = failing_on_attention()
        .replace("    access:\n      - { roles: [sales], allow: [all] }\n    lifecycle:", "    invariants:\n      - { id: small, expr: \"subtotal <= 10000\", message: too large }\n    access:\n      - { roles: [sales], allow: [all] }\n    lifecycle:")
        .replace("quotation: { type: ref, entity: Quotation, required: true }", "quotation: { type: ref, entity: Quotation, required: true, part_of: true }");
    let mut t = workspace(&yaml);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let q = t.quotation();
    let before = files_in(&t);
    let big = json!({"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": q, "title": "Big", "quantity": 1, "unit_price": 50000}});
    let (c, e) = t.json(&admin, "POST", "/api/v1/batch", json!({"operations": [op(&q), big]}));
    assert_eq!(c, 422, "{}", e);
    assert_eq!(e["error"]["code"], json!("invariant_failed"));
    assert_eq!(files_in(&t), before);
    assert_eq!(count(&t, "SELECT COUNT(*) FROM _documents"), 0);
}

#[test]
fn a_batch_issues_the_document_as_the_batch_leaves_the_record() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    t.upload_asset(&admin, "stamp", png("s"));
    let q = t.quotation();
    let ops = json!({"operations": [
        {"method": "PATCH", "path": format!("/api/v1/records/Quotation/{}", q), "body": {"status": "Issued"}},
        {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": q, "position": 3, "title": "Added after the move", "quantity": 1, "unit_price": 99}},
        {"method": "PATCH", "path": format!("/api/v1/records/Quotation/{}", q), "body": {"attention": "Late change"}}
    ]});
    let (c, r) = t.json(&admin, "POST", "/api/v1/batch", ops);
    assert_eq!(c, 200, "{}", r);
    let (_, kept) = t.json(&admin, "GET", &format!("/api/v1/documents/Quotation/{}/quotation?format=json", q), Value::Null);
    assert_eq!(kept["doc"]["final"], json!(true));
    assert_eq!(kept["lines"].as_array().unwrap().len(), 3, "{}", kept["lines"]);
    assert_eq!(kept["record"]["attention"], json!("Late change"));
    assert!(kept["record"].get("created_at").is_none() && kept["record"].get("version").is_none(), "as a single write keeps it: {}", kept["record"]);
    let (_, rec) = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", q), Value::Null);
    assert_eq!(kept["record"]["total"], rec["total"]);
    assert_eq!(kept["record"]["number"], rec["number"]);
    assert_eq!(count(&t, "SELECT COUNT(*) FROM _documents"), 1);
    // a batch refused for the issuer's view is refused whole
    let mut t = workspace(LEAKY);
    let sales = t.sales.clone();
    let (id, _, _) = leaky_quotation(&mut t);
    let (c, e) = t.json(&sales, "POST", "/api/v1/batch", json!({"operations": [{"method": "PATCH", "path": format!("/api/v1/records/Quotation/{}", id), "body": {"status": "Issued", "note": "changed"}}]}));
    assert_eq!(c, 403, "{}", e);
    assert_eq!(e["error"]["operation"], json!(0));
    let manager = t.manager.clone();
    assert_eq!(t.json(&manager, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null).1["note"], json!("hello"));
}

#[test]
fn where_a_write_cannot_be_undone_a_refused_issue_uses_no_number() {
    let pending: Rc<std::cell::RefCell<std::collections::HashSet<String>>> = Default::default();
    let p2 = pending.clone();
    let mut t = workspace_on(SAMPLE, move |d| Rc::new(Fetching { inner: filestore::LocalDir { dir: d.join("files") }, pending: p2 }), true);
    assert!(!t.s.app.db.transactional());
    let admin = t.admin.clone();
    t.upload_asset(&admin, "logo", png("l"));
    let id = t.quotation();
    let q = format!("/api/v1/records/Quotation/{}", id);
    let last = |t: &T| -> i64 { t.s.app.db.query_row("SELECT COALESCE(MAX(last), 0) FROM _sequences WHERE field = 'number'", keelson_core::params![], |r| r.get(0)).unwrap() };
    // a document that cannot be made (no stamp): refused before the number is taken
    let (c, e) = t.json(&admin, "PATCH", &q, json!({"status": "Issued"}));
    assert_eq!(c, 422, "{}", e);
    assert!(e["error"]["message"].as_str().unwrap().contains("stamp"), "{}", e);
    assert_eq!(last(&t), 0);
    // bytes still being fetched: refused before the number is taken too
    t.upload_asset(&admin, "stamp", png("s"));
    let logo: String = t.s.app.db.query_row("SELECT file_id FROM _asset_versions WHERE name = 'logo'", keelson_core::params![], |r| r.get(0)).unwrap();
    pending.borrow_mut().insert(logo);
    let _ = keelson_core::files::take_fetch_refused();
    let (c, e) = t.json(&admin, "PATCH", &q, json!({"status": "Issued"}));
    assert_eq!(c, 503, "{}", e);
    assert!(keelson_core::files::take_fetch_refused());
    assert_eq!(last(&t), 0);
    // fetched: the next try takes the first number
    pending.borrow_mut().clear();
    let (c, r) = t.json(&admin, "PATCH", &q, json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", r);
    assert!(r["number"].as_str().unwrap().ends_with("-0001"), "{}", r["number"]);
    let (_, html) = t.doc(&admin, &format!("/api/v1/documents/Quotation/{}/quotation", id));
    assert!(html.contains(r["number"].as_str().unwrap()));
}

/// An invoice numbered on `issue`, revised back to Draft and issued again.
const REISSUE: &str = r#"keelson: 1
app: { name: t, title: T }
entities:
  Invoice:
    fields:
      number: { type: text, numbering: { pattern: "INV-{seq:4}", on: issue } }
      note: { type: text }
      status: { type: enum, values: [Draft, Pending, Approved, Issued, Withdrawn], default: Draft }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Pending, Approved, Issued, Withdrawn]
      terminal: [Withdrawn]
      transitions:
        - { name: issue, from: [Draft, Approved], to: Issued }
        - { name: approve, from: [Pending], to: Approved }
        - { name: submit, from: [Draft], to: Pending }
        - { name: revise, from: [Issued], to: Draft }
        - { name: withdraw, from: [Draft, Issued], to: Withdrawn }
    documents:
      invoice:
        title: Invoice
        audience: customer
        freeze_on: issue
        layout:
          - text: "INVOICE {number|or:DRAFT} {note}"
"#;

#[test]
fn a_reissue_back_from_draft_keeps_its_number_and_adds_version_2() {
    let mut t = workspace(REISSUE);
    let admin = t.admin.clone();
    let (_, inv) = t.json(&admin, "POST", "/api/v1/records/Invoice", json!({"note": "first"}));
    let (_, other) = t.json(&admin, "POST", "/api/v1/records/Invoice", json!({"note": "other"}));
    let id = inv["id"].as_str().unwrap().to_string();
    let rec = format!("/api/v1/records/Invoice/{}", id);
    let list_path = format!("/api/v1/documents/Invoice/{}", id);
    let path = format!("{}/invoice", list_path);
    let (c, r) = t.json(&admin, "PATCH", &rec, json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", r);
    assert_eq!(r["number"], json!("INV-0001"));
    // the series moves on before the re-issue
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/Invoice/{}", other["id"].as_str().unwrap()), json!({"status": "Issued"})).1["number"], json!("INV-0002"));
    let (c, v1) = t.doc(&admin, &path);
    assert_eq!(c, 200);
    assert!(v1.contains("INVOICE INV-0001 first") && !v1.contains("keelson-draft"), "{}", v1);
    // revise back to Draft and change it: the number stays
    let (c, r) = t.json(&admin, "PATCH", &rec, json!({"status": "Draft", "note": "second"}));
    assert_eq!(c, 200, "{}", r);
    assert_eq!(r["number"], json!("INV-0001"), "a revised record keeps its number");
    let (c, draft) = t.doc(&admin, &path);
    assert_eq!(c, 200);
    assert!(draft.contains("INVOICE INV-0001 second") && draft.contains("keelson-draft"), "{}", draft);
    let (_, list) = t.json(&admin, "GET", &list_path, Value::Null);
    assert_eq!(list["items"][0]["draft_current"], true);
    assert_eq!(t.doc(&admin, &format!("{}?version=1", path)), (200, v1));
    // review still shows the draft until it is issued
    for status in ["Pending", "Approved"] {
        assert_eq!(t.json(&admin, "PATCH", &rec, json!({"status": status})).0, 200);
        let (c, data) = t.json(&admin, "GET", &format!("{}?format=json", path), Value::Null);
        assert_eq!(c, 200);
        assert_eq!(data["doc"]["final"], false);
        assert_eq!(data["record"]["status"], status);
    }
    // issuing again takes no new number and keeps version 2
    let (c, r) = t.json(&admin, "PATCH", &rec, json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", r);
    assert_eq!(r["number"], json!("INV-0001"), "issuing again takes no new number");
    let (_, v2) = t.doc(&admin, &path);
    assert!(v2.contains("INVOICE INV-0001 second") && !v2.contains("keelson-draft"), "{}", v2);
    let (_, data) = t.json(&admin, "GET", &format!("{}?format=json", path), Value::Null);
    assert_eq!(data["doc"]["version"], json!(2));
    let (_, list) = t.json(&admin, "GET", &list_path, Value::Null);
    assert!(list["items"][0].get("draft_current").is_none());
    let versions: Vec<i64> = list["items"][0]["versions"].as_array().unwrap().iter().map(|v| v["version"].as_i64().unwrap()).collect();
    assert_eq!(versions, vec![1, 2]);
    // withdrawal is terminal even though it can be reached from Draft
    assert_eq!(t.json(&admin, "PATCH", &rec, json!({"status": "Withdrawn"})).0, 200);
    assert_eq!(t.doc(&admin, &path), (200, v2));
    // and the series was not touched by the re-issue
    let (_, third) = t.json(&admin, "POST", "/api/v1/records/Invoice", json!({"note": "third"}));
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/Invoice/{}", third["id"].as_str().unwrap()), json!({"status": "Issued"})).1["number"], json!("INV-0003"));
}

const CONDITIONAL_DOCUMENTS: &str = r#"
app: { title: Paper test }
roles:
  sales: { title: Sales }
  manager: { title: Manager }
assets:
  seal: { kind: image, title: Seal }
entities:
  Note:
    fields:
      stage: { type: enum, values: [Draft, Issued], default: Draft }
      published: { type: bool, default: false }
      private_switch: { type: bool, read: [manager], default: false }
      issued: { type: bool, write: [] }
    access:
      - { roles: [sales, manager], allow: [all] }
    lifecycle:
      field: stage
      initial: Draft
      transitions:
        - { name: issue, from: [Draft], to: Issued, set: { issued: published } }
        - { name: revise, from: [Issued], to: Draft }
    documents:
      notice:
        audience: customer
        when: "published && (stage == 'Draft' || (issued && version > 1))"
        freeze_on: issue
        layout_from: { entity: Design, source: source, where: "active", sort: id }
        layout:
          - text: { text: "**First section**", numbered: true }
          - text: { text: "**Skipped section**", numbered: true, when: "false" }
          - text: { text: "{preview_label}", numbered: true }
          - text: { text: "**Next section**", numbered: true }
      extra:
        when: "false"
        freeze_on: issue
        layout: [{ image: { asset: seal } }]
      private:
        when: "published || private_switch"
        layout: [{ text: Private paper }]
    computed:
      preview_label: { type: text, expr: "''" }
  Design:
    fields:
      active: { type: bool, default: false }
      source: { type: text }
"#;

#[test]
fn documents_when_controls_live_requests_and_keeping_without_hiding_history() {
    // The write path checks the pending record even when the host cannot roll it back.
    for no_undo in [false, true] {
        let mut t = workspace_on(CONDITIONAL_DOCUMENTS, |d| Rc::new(filestore::LocalDir { dir: d.join("files") }), no_undo);
        let admin = t.admin.clone();
        let sales = t.sales.clone();
        let (c, note) = t.json(&admin, "POST", "/api/v1/records/Note", json!({}));
        assert_eq!(c, 201, "{note}");
        let id = note["id"].as_str().unwrap();
        let record = format!("/api/v1/records/Note/{id}");
        let list = format!("/api/v1/documents/Note/{id}");
        let notice = format!("{list}/notice");
        let (c, tpl) = t.json(&admin, "POST", "/api/v1/records/Design", json!({"source": "layout: [{ text: 'Template trial' }]"}));
        assert_eq!(c, 201, "{tpl}");
        let template = tpl["id"].as_str().unwrap();
        let mcp = |t: &mut T, key: &str, name, arguments| {
            let (c, r) = t.json(key, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}}));
            assert_eq!(c, 200, "{r}");
            r["result"].clone()
        };
        for query in ["", "?format=pdf", "?format=json", &format!("?template={template}")] {
            assert_eq!(t.doc(&admin, &format!("{notice}{query}")).0, 404);
        }
        assert_eq!(t.json(&admin, "GET", &list, Value::Null).1["items"], json!([]));
        let r = mcp(&mut t, &admin, "list_documents", json!({"entity": "Note", "id": id}));
        assert_eq!(serde_json::from_str::<Value>(r["content"][0]["text"].as_str().unwrap()).unwrap()["items"], json!([]));
        assert_eq!(mcp(&mut t, &admin, "get_document", json!({"entity": "Note", "id": id, "document": "notice"}))["isError"], true);

        let (c, saved) = t.json(&sales, "PATCH", &record, json!({"stage": "Issued"}));
        assert_eq!(c, 200, "{saved}");
        assert_eq!(t.json(&admin, "GET", &list, Value::Null).1["items"], json!([]));
        let (c, saved) = t.json(&sales, "PATCH", &record, json!({"stage": "Draft", "published": true}));
        assert_eq!(c, 200, "{saved}");
        let (_, body) = t.doc(&sales, &notice);
        assert!(body.contains("1. ") && body.contains("2. ") && !body.contains("3. ") && !body.contains("Skipped section"), "{body}");
        assert_eq!(t.doc(&sales, &format!("{list}/private")).0, 404, "the readable part of || cannot bypass a hidden dependency");
        assert_eq!(t.doc(&admin, &format!("{list}/private")).0, 200);
        assert_eq!(t.doc(&admin, &format!("{notice}?template={template}")).0, 200);
        let (c, saved) = t.json(&sales, "PATCH", &record, json!({"stage": "Issued"}));
        assert_eq!(c, 200, "{saved}");
        let first_pdf = t.call(&sales, "GET", &format!("{notice}?format=pdf&version=1"), vec![], &[]);
        assert_eq!(first_pdf.status, 200);
        assert!(first_pdf.body.starts_with(b"%PDF-"));

        let (c, saved) = t.json(&sales, "PATCH", &record, json!({"stage": "Draft", "published": false}));
        assert_eq!(c, 200, "{saved}");
        let (_, listed) = t.json(&sales, "GET", &list, Value::Null);
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        let paper = &listed["items"][0];
        assert_eq!(paper["name"], "notice");
        assert_eq!(paper["preview_available"], false);
        assert!(paper.get("draft_current").is_none());
        assert_eq!(paper["versions"].as_array().unwrap().len(), 1);
        assert_eq!(t.call(&sales, "GET", &format!("{notice}?format=pdf"), vec![], &[]).body, first_pdf.body);
        for query in ["?preview=1", "?preview=1&format=pdf", "?preview=1&format=json", &format!("?template={template}")] {
            assert_eq!(t.doc(&admin, &format!("{notice}{query}")).0, 404);
        }
        let args = json!({"entity": "Note", "id": id, "document": "notice", "version": 1});
        let r = mcp(&mut t, &sales, "get_document", args);
        assert_eq!(keelson_core::assets::unbase64(r["content"][1]["resource"]["blob"].as_str().unwrap()).unwrap(), first_pdf.body);
    }
}

#[test]
fn documents_when_validation_and_issue_access_are_independent_of_hidden_values() {
    let original = "published || private_switch";
    for (condition, message) in [
        ("unknown_switch", "is not a field of Note"),
        ("private_switch(", "does not parse"),
        ("count(Note, id, id)", "reads other records"),
        ("published.bad", "is not a link"),
    ] {
        let yaml = CONDITIONAL_DOCUMENTS.replace(original, condition);
        let errors = changes::parse_and_check(&yaml).unwrap_err().join("\n");
        assert!(errors.contains("Note.documents.private.when") && errors.contains(message), "{errors}");
    }
    let yaml = CONDITIONAL_DOCUMENTS.replace("      private:\n", "      private:\n        audience: customer\n");
    let errors = changes::parse_and_check(&yaml).unwrap_err().join("\n");
    assert!(errors.contains("Note.documents.private.when") && errors.contains("private_switch") && errors.contains("not shown"), "{errors}");
    let yaml = CONDITIONAL_DOCUMENTS.replace("      private:\n", "      private:\n        freeze_on: issue\n");
    let mut t = workspace(&yaml);
    let admin = t.admin.clone();
    let sales = t.sales.clone();
    for private_switch in [false, true] {
        let (_, record) = t.json(&admin, "POST", "/api/v1/records/Note", json!({"private_switch": private_switch}));
        let id = record["id"].as_str().unwrap();
        let (c, refused) = t.json(&sales, "PATCH", &format!("/api/v1/records/Note/{id}"), json!({"stage": "Issued"}));
        assert_eq!(c, 403, "{refused}");
        assert_eq!(refused["error"]["code"], "not_allowed");
        assert!(!refused.to_string().contains("private_switch"));
        assert_eq!(t.json(&sales, "GET", &format!("/api/v1/documents/Note/{id}"), Value::Null).1["items"], json!([]));
    }
}
