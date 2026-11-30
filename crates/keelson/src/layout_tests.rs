//! Documents described as blocks (`layout:`), end to end through the HTTP
//! core: the contract check and the HTML.
use crate::documents_tests::{workspace, SAMPLE, T};
use keelson_core::changes;
use serde_json::{json, Value};

const LOGO: &[u8] = include_bytes!("../tests-fixtures/logo.png");
const STAMP: &[u8] = include_bytes!("../tests-fixtures/stamp.png");

fn check(y: &str) -> String {
    changes::parse_and_check(y).err().unwrap_or_default().join("\n")
}

/// The Anchor Sprint quotation: subtotal 36,095.00 and 8% tax, 38,982.60 in
/// all, with `extra` more lines of 0.00 to make it long.
fn anchor(t: &mut T, extra: usize) -> String {
    let admin = t.admin.clone();
    let (_, co) = t.json(&admin, "POST", "/api/v1/records/Company", json!({"name": "Anchor Sprint Sdn Bhd", "registration": "202101012345 (1234567-X)", "address": "Level 5, Menara A\nJalan Ampang\n50450 Kuala Lumpur", "contact": "+60 3-1234 5678 · sales@anchorsprint.example", "about": "Anchor Sprint builds business apps on Keelson: contracts, roles, documents and the workflows around them, for teams across Malaysia."}));
    let (_, cu) = t.json(&admin, "POST", "/api/v1/records/Customer", json!({"name": "Sinar Maju Sdn Bhd", "address": "12 Jalan Besar\n46200 Petaling Jaya\nSelangor"}));
    let (c, q) = t.json(&admin, "POST", "/api/v1/records/Quotation", json!({"company": co["id"], "customer": cu["id"], "attention": "Puan Aisyah", "date": "2026-11-30", "tax_rate": 8, "delivery": "Within 2 weeks of the purchase order"}));
    assert_eq!(c, 201, "{}", q);
    let id = q["id"].as_str().unwrap().to_string();
    let line = |t: &mut T, body: Value| {
        let (c, l) = t.json(&admin, "POST", "/api/v1/records/QuotationLine", body);
        assert_eq!(c, 201, "{}", l);
    };
    line(t, json!({"quotation": id, "position": 1, "title": "Keelson platform setup", "detail": "Contract, roles and access rules for the sales team", "bullets": "Discovery workshop\nContract and roles\nDocument layouts\nTraining for 10 users", "quantity": 1, "unit_price": 28500, "cost": 9000}));
    line(t, json!({"quotation": id, "position": 2, "title": "Support (per month)", "detail": "Email and phone, next business day", "quantity": 5, "unit_price": 1519, "cost": 400}));
    for i in 0..extra {
        line(t, json!({"quotation": id, "position": 3 + i, "title": format!("Optional item {}", i + 1), "detail": "Not included unless asked for", "bullets": "First point\nSecond point", "quantity": 0, "unit_price": 100}));
    }
    id
}

fn get(t: &mut T, key: &str, path: &str) -> keelson_core::http::Response {
    t.call(key, "GET", path, vec![], &[])
}

fn ready(yaml: &str) -> T {
    let mut t = workspace(yaml);
    let admin = t.admin.clone();
    assert_eq!(t.upload_asset(&admin, "logo", LOGO.to_vec()).0, 201);
    assert_eq!(t.upload_asset(&admin, "stamp", STAMP.to_vec()).0, 201);
    t
}

#[test]
fn the_sample_is_a_layout_and_its_check_names_what_is_wrong() {
    assert!(changes::parse_and_check(SAMPLE).is_ok());
    let cases: Vec<(String, &str)> = vec![
        (SAMPLE.replace("          - terms:", "          - banner: { text: hi }\n          - terms:"), "unknown block `banner`"),
        (SAMPLE.replace("logo: logo\n", "logo: logo\n              colour: red\n"), "unknown option `colour`"),
        (SAMPLE.replace("\"**{customer_name}**\"", "\"**{customer_nam}**\""), "`customer_nam` is not a field of Quotation"),
        (SAMPLE.replace("\"**{customer_name}**\"", "\"**{internal_note}**\""), "`internal_note` is not shown to a customer"),
        (SAMPLE.replace("value: unit_price, money: true", "value: cost, money: true"), "`cost` is not shown to a customer"),
        (SAMPLE.replace("value: unit_price, money: true", "value: cost_amount, money: true"), "`cost_amount` is not shown to a customer"),
        (SAMPLE.replace("when: \"tax_rate > 0\" }\n                - { title: NET", "when: \"cost_total > 0\" }\n                - { title: NET"), "`cost_total` is not shown to a customer"),
        (SAMPLE.replace("when: \"tax_rate > 0\" }\n                - { title: NET", "when: \"tax_rate >\" }\n                - { title: NET"), "columns[4].when"),
        (SAMPLE.replace("when: \"tax_rate > 0\" }\n                - { title: NET", "when: \"company.name == 'x'\" }\n                - { title: NET"), "reads through a link"),
        (SAMPLE.replace("asset: stamp, height", "asset: signature, height"), "asset `signature` is not declared"),
        (SAMPLE.replace("{date|DD/MM/YYYY}", "{date|fancy}"), "unknown format"),
        (SAMPLE.replace("size: A4,", "size: A3,"), "page.size: must be one of"),
        (SAMPLE.replace("sums: { amount: subtotal", "sums: { amout: subtotal"), "`amout` is not the `value` of a column"),
        (SAMPLE.replace("        layout:\n", "        template: \"<p>x</p>\"\n        layout:\n"), "has both `layout` and `template`"),
        (SAMPLE.replace("        lines: { entity: QuotationLine, via: quotation, sort: position }\n        filename: \"{number}.pdf\"", "        filename: \"{number}.pdf\""), "the document has no `lines`"),
        (SAMPLE.replace("logo:  { kind: image, title: Company logo, required: true }", "logo:  { kind: font, title: Company logo, required: true }"), "asset `logo` is not a image"),
        (SAMPLE.replace("style: { color: \"#1d3557\" }", "style: { color: navy }"), "style.color"),
    ];
    for (yaml, want) in cases {
        let e = check(&yaml);
        assert!(e.contains(want), "expected `{}` in:\n{}", want, e);
    }
}

#[test]
fn a_layout_draft_is_html_with_the_record_escaped() {
    let mut t = ready(SAMPLE);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    let (_, rec) = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null);
    t.json(&admin, "PATCH", &format!("/api/v1/records/Customer/{}", rec["customer"].as_str().unwrap()), json!({"name": "<script>alert(1)</script> & Co"}));
    let r = get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation", id));
    let html = String::from_utf8_lossy(&r.body).to_string();
    assert_eq!(r.status, 200, "{}", html);
    assert!(r.content_type.starts_with("text/html"));
    assert!(html.contains("keelson-draft") && html.contains("QUOTATION") && html.contains("DRAFT</div>"), "number|or:DRAFT: {}", html);
    assert!(html.contains("&lt;script&gt;alert(1)&lt;&#x2f;script&gt;") || html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"), "{}", html);
    assert!(!html.contains("<script>"));
    assert!(html.contains("<li>Training for 10 users</li>") && html.contains("28,500.00") && html.contains("38,982.60") && html.contains("30/11/2026"));
    assert!(html.contains("Attn: Puan Aisyah") && html.contains("Tax at 8% shown per line"));
    assert!(!html.contains("alt=\"stamp\""), "the stamp only once issued");
    assert!(T::header(&r, "Content-Disposition").contains(".html"));
    // no tax: the tax columns and the tax line go
    t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"tax_rate": 0, "attention": null}));
    let (_, html) = (0, String::from_utf8_lossy(&get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation", id)).body).to_string());
    assert!(!html.contains("NET PRICE") && !html.contains("Tax at") && !html.contains("Attn:"), "{}", html);
}
