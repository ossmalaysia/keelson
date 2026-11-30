//! Documents described as blocks (`layout:`), end to end through the HTTP
//! core: the contract check, the HTML, and the PDF Keelson draws itself
//! (read back with lopdf: valid, its text, its pages, its page size, fonts).
use crate::documents_tests::{png, workspace, SAMPLE, T};
use keelson_core::changes;
use serde_json::{json, Value};

const LOGO: &[u8] = include_bytes!("../tests-fixtures/logo.png");
const STAMP: &[u8] = include_bytes!("../tests-fixtures/stamp.png");
/// A test-only font with three CJK characters (报价单), drawn as boxes.
const CJK: &[u8] = include_bytes!("../tests-fixtures/test-cjk.ttf");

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

fn pdf_doc(bytes: &[u8]) -> lopdf::Document {
    if let Ok(d) = std::env::var("KEELSON_PDF_DUMP") {
        std::fs::write(format!("{}/{}.pdf", d, bytes.len()), bytes).unwrap();
    }
    assert!(bytes.starts_with(b"%PDF-"), "not a PDF: {:?}", String::from_utf8_lossy(&bytes[..bytes.len().min(200)]));
    lopdf::Document::load_mem(bytes).expect("the PDF parses")
}

/// The text of a page, read back through each font's ToUnicode map: one
/// line per text object (lopdf's own extraction does not read CID fonts).
fn page_text(d: &lopdf::Document, n: u32) -> String {
    let pid = d.get_pages()[&n];
    let mut maps: std::collections::HashMap<Vec<u8>, std::collections::HashMap<u16, String>> = Default::default();
    for (name, font) in d.get_page_fonts(pid).unwrap() {
        let mut m = std::collections::HashMap::new();
        if let Ok(r) = font.get(b"ToUnicode").and_then(|o| o.as_reference()) {
            let cmap = d.get_object(r).unwrap().as_stream().unwrap().decompressed_content().unwrap_or_else(|_| d.get_object(r).unwrap().as_stream().unwrap().content.clone());
            let text = String::from_utf8_lossy(&cmap).to_string();
            for sec in text.split("beginbfchar").skip(1) {
                let body = sec.split("endbfchar").next().unwrap_or("");
                let hexes: Vec<&str> = body.split(['<', '>']).map(|x| x.trim()).filter(|x| !x.is_empty()).collect();
                for pair in hexes.chunks(2) {
                    if let [g, u] = pair {
                        let g = u16::from_str_radix(g, 16).unwrap();
                        let units: Vec<u16> = (0..u.len() / 4).map(|i| u16::from_str_radix(&u[i * 4..i * 4 + 4], 16).unwrap()).collect();
                        m.insert(g, String::from_utf16_lossy(&units));
                    }
                }
            }
        }
        maps.insert(name, m);
    }
    let content = lopdf::content::Content::decode(&d.get_page_content(pid).unwrap()).unwrap();
    let (mut out, mut font) = (String::new(), vec![]);
    for op in content.operations {
        match op.operator.as_str() {
            "Tf" => font = op.operands[0].as_name().unwrap().to_vec(),
            "Tj" => {
                let bytes = op.operands[0].as_str().unwrap();
                for g in bytes.chunks(2) {
                    let g = u16::from_be_bytes([g[0], g[1]]);
                    out.push_str(maps.get(&font).and_then(|m| m.get(&g)).map(|s| s.as_str()).unwrap_or("\u{fffd}"));
                }
            }
            "ET" => out.push('\n'),
            _ => {}
        }
    }
    out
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

#[test]
fn a_layout_is_drawn_as_a_pdf_by_keelson_itself() {
    let mut t = ready(SAMPLE);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    let path = format!("/api/v1/documents/Quotation/{}/quotation", id);
    // a draft PDF, made now
    let r = get(&mut t, &admin, &format!("{}?format=pdf", path));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.content_type, "application/pdf");
    assert!(T::header(&r, "Content-Disposition").starts_with("inline") && T::header(&r, "Content-Disposition").contains(".pdf"));
    assert_eq!(T::header(&r, "X-Content-Type-Options"), "nosniff");
    assert!(T::header(&r, "Cache-Control").contains("no-store"));
    assert!(T::header(&r, "Content-Security-Policy").contains("frame-ancestors 'self'"));
    assert_eq!(T::header(&r, "Keelson-Warnings"), "", "Latin text and PNG images draw cleanly");
    let d = pdf_doc(&r.body);
    assert_eq!(d.get_pages().len(), 1);
    let text = page_text(&d, 1);
    for want in ["DRAFT", "QUOTATION", "Sinar Maju Sdn Bhd", "Keelson platform setup", "Training for 10 users", "28,500.00", "38,982.60", "Page 1 of 1", "30/11/2026", "Reg. No. 202101012345 (1234567-X)"] {
        assert!(text.contains(want), "`{}` not in the PDF text:\n{}", want, text);
    }
    assert!(!text.contains("(("), "brackets once: {}", text);
    assert!(r.body.len() < 120_000, "a one-page quotation with two small images is {} bytes", r.body.len());
    // issue: the PDF is kept beside the HTML, with the number, and never drawn again
    let (c, rec) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", rec);
    assert_eq!(rec["number"], json!("Q-2026-0001"));
    let kept = get(&mut t, &admin, &format!("{}?format=pdf", path));
    assert_eq!(kept.status, 200);
    assert!(T::header(&kept, "Content-Disposition").contains("Q-2026-0001.pdf"));
    let d = pdf_doc(&kept.body);
    let text = page_text(&d, 1);
    assert!(text.contains("Q-2026-0001") && text.contains("38,982.60") && !text.contains("DRAFT"), "{}", text);
    let (_, list) = t.json(&admin, "GET", &format!("/api/v1/documents/Quotation/{}", id), Value::Null);
    let q = list["items"].as_array().unwrap().iter().find(|d| d["name"] == json!("quotation")).unwrap().clone();
    assert_eq!(q["pdf"], json!(true));
    assert_eq!(q["versions"][0]["pdf_size"], json!(kept.body.len()));
    let cust = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null).1["customer"].as_str().unwrap().to_string();
    t.json(&admin, "PATCH", &format!("/api/v1/records/Customer/{}", cust), json!({"name": "Renamed Bhd"}));
    let again = get(&mut t, &admin, &format!("{}?format=pdf&version=1", path));
    assert_eq!(again.body, kept.body, "a kept PDF is never drawn again");
    let html = get(&mut t, &admin, &path);
    assert!(String::from_utf8_lossy(&html.body).contains("Sinar Maju") && T::header(&html, "Content-Disposition").contains("Q-2026-0001.html"));
    // a template document has no PDF from Keelson; the data object is the same as ever
    let (c, e) = t.json(&admin, "GET", &format!("/api/v1/documents/Quotation/{}/costing?format=pdf", id), Value::Null);
    assert_eq!(c, 415, "{}", e);
    assert_eq!(e["error"]["code"], json!("pdf_not_available"));
    assert_eq!(t.json(&admin, "GET", &format!("{}?format=xml", path), Value::Null).0, 400);
    // someone with no access gets nothing, PDF or not
    let nobody = t.nobody.clone();
    assert_eq!(get(&mut t, &nobody, &format!("{}?format=pdf", path)).status, 404);
    // the sample, for people to look at: KEELSON_SAMPLE_PDF=/path/Q-2026-0001.pdf
    if let Ok(p) = std::env::var("KEELSON_SAMPLE_PDF") {
        std::fs::write(&p, &kept.body).unwrap();
        std::fs::write(p.replace(".pdf", ".html"), &html.body).unwrap();
    }
}

#[test]
fn a_customer_pdf_never_shows_internal_values() {
    let mut t = ready(SAMPLE);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"internal_note": "SECRET MARGIN"}));
    let r = get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation?format=pdf", id));
    let text = page_text(&pdf_doc(&r.body), 1);
    // 9,000 + 5 x 400 = 11,000.00 of cost
    assert!(!text.contains("SECRET") && !text.contains("11,000.00") && !text.contains("9,000.00"), "{}", text);
}

#[test]
fn a_long_quotation_repeats_its_table_header_on_every_page() {
    let mut t = ready(SAMPLE);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 60);
    let r = get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation?format=pdf", id));
    assert_eq!(r.status, 200);
    let d = pdf_doc(&r.body);
    let pages = d.get_pages().len() as u32;
    assert!(pages >= 3, "{} pages", pages);
    for p in 1..=pages {
        let text = page_text(&d, p);
        assert!(text.contains(&format!("Page {} of {}", p, pages)), "page {}: {}", p, text);
        if p < pages {
            assert!(text.contains("DESCRIPTION") && text.contains("UNIT PRICE"), "the header on page {}: {}", p, text);
        }
    }
    // the total and the About box end the last page
    let last = page_text(&d, pages);
    assert!(last.contains("38,982.60") || page_text(&d, pages - 1).contains("38,982.60"));
    assert!(last.contains("ABOUT ANCHOR SPRINT SDN BHD"), "{}", last);
    // each row whole on one page: every optional item's title and its bullets are on the same page
    for i in 1..=60 {
        let title = format!("Optional item {}\n", i);
        let on: Vec<u32> = (1..=pages).filter(|p| page_text(&d, *p).contains(&title)).collect();
        assert_eq!(on.len(), 1, "{} on pages {:?}", title, on);
    }
    // fonts are subset: the file stays small
    assert!(r.body.len() < 250_000, "{} bytes for {} pages", r.body.len(), pages);
}

#[test]
fn an_80mm_receipt_is_one_page_as_long_as_its_content() {
    let yaml = SAMPLE.replace("page: { size: A4, margin: 14mm 14mm 18mm,", "page: { size: 80mm, margin: 4mm,");
    let mut t = ready(&yaml);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 5);
    // a receipt has room for few columns: no tax columns
    t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"tax_rate": 0}));
    let r = get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation?format=pdf", id));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let d = pdf_doc(&r.body);
    assert_eq!(d.get_pages().len(), 1);
    let (_, page) = d.get_pages().into_iter().next().unwrap();
    let mb = d.get_dictionary(page).unwrap().get(b"MediaBox").unwrap().as_array().unwrap().clone();
    let num = |o: &lopdf::Object| o.as_float().or_else(|_| o.as_i64().map(|i| i as f32)).unwrap();
    assert!((num(&mb[2]) - 226.77).abs() < 0.1, "80mm wide: {:?}", mb);
    assert!(num(&mb[3]) > 500.0, "as long as the quotation: {:?}", mb);
    let text = page_text(&d, 1);
    assert!(text.contains("36,095.00") && text.contains("28,500.00"), "{}", text);
}

#[test]
fn a_font_asset_draws_text_the_built_in_font_lacks() {
    // without a font: drawn as empty boxes, never '?', and reported
    let mut t = ready(SAMPLE);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    let (_, rec) = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null);
    let cust = rec["customer"].as_str().unwrap().to_string();
    t.json(&admin, "PATCH", &format!("/api/v1/records/Customer/{}", cust), json!({"name": "报价单 Sdn Bhd"}));
    let r = get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation?format=pdf", id));
    assert_eq!(r.status, 200);
    let w = T::header(&r, "Keelson-Warnings");
    assert!(w.contains("U+62A5") && w.contains("font"), "{}", w);
    let text = page_text(&pdf_doc(&r.body), 1);
    assert!(!text.contains("??? Sdn"));
    // the empty box reads (and copies) as U+FFFD, not as the first missing letter (报报报)
    assert!(text.contains("\u{fffd}\u{fffd}\u{fffd} Sdn") && !text.contains("报"), "{}", text);
    // with a font asset named in the style: drawn in it, nothing to report
    let yaml = SAMPLE
        .replace("  stamp: { kind: image, title: Company stamp, use: documents }\n", "  stamp: { kind: image, title: Company stamp, use: documents }\n  cjk:   { kind: font, title: Chinese font }\n")
        .replace("style: { color: \"#1d3557\" }", "style: { color: \"#1d3557\", font: cjk }");
    let mut t = ready(&yaml);
    let admin = t.admin.clone();
    // a font asset must be a font
    assert_eq!(t.upload_asset(&admin, "cjk", png("not a font")).0, 422);
    assert_eq!(t.upload_asset(&admin, "cjk", CJK.to_vec()).0, 201);
    let id = anchor(&mut t, 0);
    let (_, rec) = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null);
    t.json(&admin, "PATCH", &format!("/api/v1/records/Customer/{}", rec["customer"].as_str().unwrap()), json!({"name": "报价单 Sdn Bhd"}));
    let r = get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation?format=pdf", id));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(T::header(&r, "Keelson-Warnings"), "");
    let d = pdf_doc(&r.body);
    let text = page_text(&d, 1);
    assert!(text.contains("报价单") && text.contains("38,982.60"), "{}", text);
    // the test font and the built-in one (for the Latin text it lacks) are both embedded
    let fonts: Vec<String> = d.objects.values().filter_map(|o| o.as_dict().ok()).filter(|o| o.get(b"Subtype").ok().and_then(|s| s.as_name().ok()) == Some(b"Type0")).map(|o| String::from_utf8_lossy(o.get(b"BaseFont").unwrap().as_name().unwrap()).to_string()).collect();
    assert!(fonts.iter().any(|f| f.contains("KeelsonTestCJK") || f.contains("Keelson-Test") || !f.contains("KeelsonSans")), "{:?}", fonts);
    assert!(fonts.iter().any(|f| f.contains("KeelsonSans")), "{:?}", fonts);
    let (_, assets) = t.json(&admin, "GET", "/api/v1/assets", Value::Null);
    let cjk = assets["items"].as_array().unwrap().iter().find(|a| a["name"] == json!("cjk")).unwrap().clone();
    assert_eq!(cjk["kind"], json!("font"));
    assert_eq!(cjk["used_by"], json!(["Quotation.quotation"]));
}

#[test]
fn a_document_without_its_stamp_is_not_issued_and_leaves_no_pdf() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    assert_eq!(t.upload_asset(&admin, "logo", LOGO.to_vec()).0, 201);
    let id = anchor(&mut t, 0);
    // the draft needs no stamp
    assert_eq!(get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation?format=pdf", id)).status, 200);
    let (c, e) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 422, "{}", e);
    assert!(e["error"]["message"].as_str().unwrap().contains("stamp"), "{}", e);
    let n: i64 = t.s.app.db.query_row("SELECT COUNT(*) FROM _documents", keelson_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}
