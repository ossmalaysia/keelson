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
}

/// A workspace with the sample contract (or another), its own files folder,
/// and API keys: an admin, a builder, a sales person, a manager and someone
/// with no role.
pub fn workspace(yaml: &str) -> T {
    let dir = std::env::temp_dir().join(format!("keelson-docs-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = backends::open(dir.join("k.db").to_str().unwrap()).unwrap();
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
    let files: Option<Rc<dyn keelson_core::files::FileStore>> = Some(Rc::new(filestore::LocalDir { dir: dir.join("files") }));
    let app = App { db, contract, contract_path: dir.join("contract.yaml").to_string_lossy().to_string(), throttle: users::Throttle::default(), files };
    T { s: Server::new(app, "", false, false), admin, builder, sales, manager, nobody }
}

impl T {
    pub fn call(&mut self, key: &str, method: &str, path: &str, body: Vec<u8>, extra: &[(&str, &str)]) -> Response {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let mut headers = vec![("Host".to_string(), "localhost".to_string()), ("Authorization".to_string(), format!("Bearer {}", key))];
        headers.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        self.s.handle(&Request { method: method.into(), path: path.into(), query: query.into(), body, headers, peer_loopback: true })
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
    assert!(!v1.contains("keelson-draft") && v1.contains(&number) && v1.contains("Company stamp"), "{}", v1);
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

#[test]
fn the_skill_shows_the_same_sample() {
    assert!(include_str!("../../../skills/keelson/SKILL.md").contains(SAMPLE), "skills/keelson/SKILL.md must carry quotation_sample.yaml unchanged");
}
