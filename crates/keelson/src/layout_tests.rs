//! Documents described as blocks (`layout:`), end to end through the HTTP
//! core: the contract check, the HTML, and the PDF Keelson draws itself
//! (read back with lopdf: valid, its text, its pages, its page size, fonts).
use crate::documents_tests::{png, workspace, SAMPLE, T};
use keelson_core::changes;
use serde_json::{json, Value};

const LOGO: &[u8] = include_bytes!("../tests-fixtures/logo.png");
const STAMP: &[u8] = include_bytes!("../tests-fixtures/stamp.png");
/// A 4 x 3 PNG, told apart from the logo (340 x 80) and stamp (220 x 220) by its size.
const TINY: &[u8] = include_bytes!("../tests-fixtures/pal.png");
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
pub(crate) fn page_text(d: &lopdf::Document, n: u32) -> String {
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
        (SAMPLE.replace("{date|DD/MM/YYYY}", "{date|lines:3-2}"), "unknown format"),
        (SAMPLE.replace("title: QUOTATION\n", "title: { text: QUOTATION, bold: yes }\n"), "title.bold: must be true or false"),
        (SAMPLE.replace("title: QUOTATION\n", "title: { bold: false }\n"), "title: needs `text`"),
        (SAMPLE.replace("                then: { title: DATE", "                note: 42\n                then: { title: DATE"), "note: must be text"),
        (SAMPLE.replace("              total: ", "              notes: wrong\n              total: "), "notes: must be a list"),
        (SAMPLE.replace("              total: ", "              notes: [{ when: delivery }]\n              total: "), "notes[0]: needs `text` or `bullets`"),
        (SAMPLE.replace("              total: ", "              notes: [{ bullets: cost }]\n              total: "), "`cost` is not a field of Quotation"),
        (SAMPLE.replace("              total: ", "              notes: [{ text: \"{internal_note}\" }]\n              total: "), "`internal_note` is not shown to a customer"),
        (SAMPLE.replace("total: { label:", "total: { bold: sometimes, label:"), "total.bold: must be true or false"),
        (SAMPLE.replace("value: \"{delivery}\"", "value: \"{delivery}\", when: doc.first_line"), "doc.first_line"),
        (SAMPLE.replace("size: A4,", "size: A3,"), "page.size: must be one of"),
        (SAMPLE.replace("sums: { amount: subtotal", "sums: { amout: subtotal"), "`amout` is not the `value` of a column"),
        (SAMPLE.replace("        layout:\n", "        template: \"<p>x</p>\"\n        layout:\n"), "has both `layout` and `template`"),
        (SAMPLE.replace("        lines: { entity: QuotationLine, via: quotation, sort: position }\n        filename: \"{number}.pdf\"", "        filename: \"{number}.pdf\""), "the document has no `lines`"),
        (SAMPLE.replace("logo:  { kind: image, title: Company logo, required: true }", "logo:  { kind: font, title: Company logo, required: true }"), "asset `logo` is not a image"),
        (SAMPLE.replace("style: { color: \"#1d3557\" }", "style: { color: navy }"), "style.color"),
        (SAMPLE.replace("style: { color: \"#1d3557\" }", "style: { fill: lavender }"), "style.fill"),
        (SAMPLE.replace("style: { color: \"#1d3557\" }", "style: { grid: yes }"), "style.grid: must be true or false"),
        (SAMPLE.replace("style: { color: \"#1d3557\" }", "style: { leading: 3 }"), "style.leading: must be a line height from 1 to 2"),
        (SAMPLE.replace("style: { color: \"#1d3557\" }", "style: { gap: -2 }"), "style.gap: must be a non-negative length"),
        (SAMPLE.replace("              title: QUOTATION\n", "              title: QUOTATION\n              rule: 1\n"), "rule: must be true or false"),
        (SAMPLE.replace("                text: [\"{number|or:DRAFT}\"]\n", "                text: [\"{number|or:DRAFT}\"]\n                align: middle\n"), "align: must be left, center or right"),
        (SAMPLE.replace("                text: [\"{number|or:DRAFT}\"]\n", "                text: [\"{number|or:DRAFT}\"]\n                joined: please\n"), "joined: must be true or false"),
        (SAMPLE.replace("text: [\"{company_about}\"], at: bottom }", "text: [\"{company_about}\"], panel: tinted, at: bottom }"), "panel: must be true or false"),
        // a lone box has no box before it to join
        (SAMPLE.replace("text: [\"{company_about}\"], at: bottom }", "text: [\"{company_about}\"], joined: true, at: bottom }"), "unknown option `joined`"),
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
    assert_eq!(T::header(&r, "Cache-Control"), "private, no-store, no-transform");
    // no tax: the tax columns and the tax line go
    t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"tax_rate": 0, "attention": null}));
    let (_, html) = (0, String::from_utf8_lossy(&get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation", id)).body).to_string());
    assert!(!html.contains("NET PRICE") && !html.contains("Tax at") && !html.contains("Attn:"), "{}", html);
}

#[test]
fn table_column_titles_break_at_newlines_in_html_and_pdf() {
    let yaml = SAMPLE
        .replace("style: { color: \"#1d3557\" }", "style: { color: \"#1d3557\", size: 9 }")
        .replace("title: UNIT PRICE, value: unit_price, money: true", r#"title: "UNIT PRICE\n(RM)", value: unit_price, money: true, width: 58pt"#)
        .replace("title: TAX, value: tax", r#"title: "TAX\n(RM & <)", value: tax, width: 50pt"#);
    let mut t = ready(&yaml);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    let (status, line) = t.json(&admin, "POST", "/api/v1/records/QuotationLine",
        json!({"quotation": id, "position": 3, "title": "Six-digit price", "quantity": 2, "unit_price": 210000, "cost": 0}));
    assert_eq!(status, 201, "{}", line);

    let path = format!("/api/v1/documents/Quotation/{}/quotation", id);
    let r = get(&mut t, &admin, &path);
    assert_eq!(r.status, 200);
    let html = String::from_utf8(r.body).unwrap();
    assert!(html.contains("UNIT PRICE<br>(RM)</th>") && html.contains("TAX<br>(RM &amp; &lt;)</th>"), "{}", html);

    let r = get(&mut t, &admin, &format!("{}?format=pdf", path));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let text = page_text(&pdf_doc(&r.body), 1);
    for want in ["UNIT PRICE\n(RM)\n", "TAX\n(RM & <)\n", "\n210,000.00\n", "\n33,600.00\n", "\n36,487.60\n"] {
        assert!(text.contains(want), "expected {:?} in:\n{}", want, text);
    }
}

/// The ruled paper: a light `fill` with dark text, a `grid`, a tighter
/// `leading`, a rule under the header, the number and date as one joined
/// pair of centred boxes, and the About box as a tinted panel.
#[test]
fn a_ruled_layout_draws_grid_fill_joined_boxes_and_a_panel() {
    let yaml = SAMPLE
        .replace("style: { color: \"#1d3557\" }", "style: { color: \"#1d3557\", fill: \"#d6dbec\", grid: true, leading: 1.28 }")
        .replace("              title: QUOTATION\n", "              title: QUOTATION\n              rule: true\n")
        .replace(
            "              - title: \"QUOTATION #\"\n                text: [\"{number|or:DRAFT}\"]\n                then: { title: DATE, text: [\"{date|DD/MM/YYYY}\"] }\n",
            "              - title: \"QUOTATION #\"\n                align: center\n                text: [\"{number|or:DRAFT}\"]\n              - title: DATE\n                joined: true\n                align: center\n                text: [\"{date|DD/MM/YYYY}\"]\n",
        )
        .replace("text: [\"{company_about}\"], at: bottom }", "text: [\"{company_about}\"], panel: true, at: bottom }");
    assert!(changes::parse_and_check(&yaml).is_ok(), "{}", check(&yaml));
    let mut t = ready(&yaml);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    let path = format!("/api/v1/documents/Quotation/{}/quotation", id);
    let html = String::from_utf8_lossy(&get(&mut t, &admin, &path).body).to_string();
    assert!(html.contains("9.5pt/1.28") && html.contains("background: #d6dbec") && html.contains(".lines th, .lines td { border: 1px solid #222; }"), "{}", html);
    assert!(html.contains("blk top rule") && html.contains("class=\"box panel\""), "{}", html);
    // the number and the date in one group, centred; the label of the total beside its sums
    assert!(html.contains("<div class=\"group\" style=\"flex:2\"><div class=\"box\" style=\"flex:1;text-align:center;\"><h2>QUOTATION #</h2>"), "{}", html);
    assert!(html.contains("<td></td><td class=\"lab\" colspan=\"2\">TOTAL (MYR)</td>"), "{}", html);
    let r = get(&mut t, &admin, &format!("{}?format=pdf", path));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let d = pdf_doc(&r.body);
    assert_eq!(d.get_pages().len(), 1);
    let text = page_text(&d, 1);
    for want in ["QUOTATION #", "DATE", "30/11/2026", "TOTAL (MYR)", "38,982.60", "ABOUT ANCHOR SPRINT"] {
        assert!(text.contains(want), "`{}` not in:\n{}", want, text);
    }
}

#[test]
fn a_layout_draws_record_notes_in_the_table_and_below_joined_boxes() {
    let yaml = SAMPLE
        .replace("style: { color: \"#1d3557\" }", "style: { color: \"#1d3557\", grid: true, gap: 2.5mm }")
        .replace("title: QUOTATION\n", "title: { text: QUOTATION, bold: false }\n")
        .replace(
            "                then: { title: DATE, text: [\"{date|DD/MM/YYYY}\"] }",
            "                note: [\"PO Number: 42\"]\n              - { title: DATE, joined: true, text: \"{date|DD/MM/YYYY}\" }",
        )
        .replace("\"{detail}\"], bullets:", "\"{detail}\", { text: \"First line only\", when: doc.first_line }], bullets:")
        .replace("              total: { label:", concat!(
            "              notes:\n",
            "                - { text: \"**Disclaimer:**\", bullets: delivery }\n",
            "                - { text: \"{date|lines:4-}\" }\n",
            "                - { text: Hidden, when: doc.final }\n",
            "              total: { bold: false, label:",
        ))
        .replace("          - terms:", "          - text: [\"{company_address|lines:1-2}\", \"Special term\", \"{company_address|lines:3-}\"]\n          - terms:");
    let errors = check(&yaml);
    assert!(errors.is_empty(), "{errors}");
    let mut t = ready(&yaml);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    let path = format!("/api/v1/documents/Quotation/{id}/quotation");
    let html = String::from_utf8(get(&mut t, &admin, &path).body).unwrap();
    assert!(html.contains("font-size:24pt;font-weight:normal;letter-spacing:normal;"));
    assert!(html.contains(".blk { margin: 0 0 7.1pt; }"));
    assert!(html.contains("</div></div><div class=\"box-note\""));
    assert!(html.contains("<td class=\"\"><b>Disclaimer:</b><ul><li>Within 2 weeks of the purchase order</li></ul></td><td class=\"r fit\"></td>"), "{html}");
    assert!(html.contains("font-weight:normal;\">TOTAL (MYR)</td>"));
    assert!(html.contains("Level 5, Menara A<br>\nJalan Ampang<br>\nSpecial term<br>\n50450 Kuala Lumpur"));
    assert_eq!(html.matches("First line only").count(), 1);
    assert!(!html.contains("Hidden"));

    let pdf = pdf_doc(&get(&mut t, &admin, &format!("{path}?format=pdf")).body);
    let text = page_text(&pdf, 1);
    let positions = ["QUOTATION", "PO Number: 42", "First line only", "Disclaimer:", "TOTAL (MYR)", "Special term"]
        .map(|s| text.find(s).unwrap_or_else(|| panic!("{s} missing from {text}")));
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(text.matches("First line only").count(), 1);

    let bullets = (1..=40).map(|i| format!("Disclaimer item {i}")).collect::<Vec<_>>().join("\n");
    let (status, record) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{id}"), json!({"delivery": bullets}));
    assert_eq!(status, 200, "{record}");
    let pdf = pdf_doc(&get(&mut t, &admin, &format!("{path}?format=pdf")).body);
    assert!(!page_text(&pdf, 1).contains("Disclaimer:"));
    let continued = page_text(&pdf, 2);
    assert!(continued.contains("DESCRIPTION") && continued.contains("Disclaimer item 40") && continued.contains("TOTAL (MYR)"), "{continued}");
}

#[test]
fn a_draft_banner_uses_the_margin_when_it_fits() {
    let yaml = SAMPLE.replace("          - terms:", "          - page_break\n          - terms:");
    for (yaml, in_margin) in [(yaml.clone(), true), (yaml.replace("margin: 14mm 14mm 18mm", "margin: 5mm 14mm 18mm"), false)] {
        let mut t = ready(&yaml);
        let admin = t.admin.clone();
        let id = anchor(&mut t, 0);
        let path = format!("/api/v1/documents/Quotation/{id}/quotation");
        let r = get(&mut t, &admin, &format!("{path}?format=pdf"));
        let pdf = pdf_doc(&r.body);
        assert_eq!(pdf.get_pages().len(), 2);
        let first = page_text(&pdf, 1);
        let second = page_text(&pdf, 2);
        let banner = "DRAFT: this document";
        assert!(first.starts_with("DRAFT\n") && second.starts_with("DRAFT\n"));
        assert_eq!(first.find(banner).unwrap() > first.find("QUOTATION").unwrap(), in_margin);
        assert_eq!(second.contains(banner), in_margin);
        let html = String::from_utf8(get(&mut t, &admin, &path).body).unwrap();
        assert!(html.contains("<body><div class=\"keelson-draft\""));
    }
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
    assert_eq!(T::header(&r, "Cache-Control"), "private, no-store, no-transform");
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
    let draft_data = get(&mut t, &admin, &format!("{}?format=json", path));
    assert_eq!(draft_data.status, 200);
    assert_eq!(T::header(&draft_data, "Cache-Control"), "no-store, no-transform");
    // issue: the PDF is kept beside the HTML, with the number, and never drawn again
    let (c, rec) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", rec);
    assert_eq!(rec["number"], json!("Q-2026-0001"));
    let kept = get(&mut t, &admin, &format!("{}?format=pdf", path));
    assert_eq!(kept.status, 200);
    assert_eq!(T::header(&kept, "Cache-Control"), "private, no-store, no-transform");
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
    assert_eq!(T::header(&again, "Cache-Control"), "private, no-store, no-transform");
    let html = get(&mut t, &admin, &path);
    assert_eq!(T::header(&html, "Cache-Control"), "private, no-store, no-transform");
    assert!(String::from_utf8_lossy(&html.body).contains("Sinar Maju") && T::header(&html, "Content-Disposition").contains("Q-2026-0001.html"));
    let kept_data = get(&mut t, &admin, &format!("{}?format=json&version=1", path));
    assert_eq!(kept_data.status, 200);
    assert_eq!(T::header(&kept_data, "Cache-Control"), "no-store, no-transform");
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
fn tighter_spacing_keeps_a_quotation_on_one_page() {
    // With the default 5mm gap, 136mm leaves enough room for the compact pass.
    let pdf = pagination_pdf(&pagination_layout(136), None);
    assert_eq!(pdf.get_pages().len(), 1);
    let y = page_text_baselines(&pdf, 1);
    let mm = keelson_core::blocks::MM;
    let body_to_terms = 9.5 * 1.4 + (136.0 + 2.0 * 3.0) * mm;
    assert!((y[1] - y[2] - body_to_terms).abs() < 0.01, "expected compact gaps, got baselines {y:?}");

    // With zero gaps and more content height, only the tight panel padding saves a page.
    let pdf_tight = pagination_pdf(&pagination_layout(146), Some("0"));
    assert_eq!(pdf_tight.get_pages().len(), 1);
    for pdf in [&pdf, &pdf_tight] {
        let text = page_text(pdf, 1);
        for want in ["TERMS AND CONDITIONS", "Exclusions: Travel", "Disclaimer: Estimates", "ABOUT US", "Page 1 of 1"] {
            assert!(text.contains(want), "{want} missing from {text}");
        }
    }
}

#[test]
fn a_long_layout_keeps_normal_spacing_when_tighter_spacing_saves_no_pages() {
    let pdf = pagination_pdf(
        concat!(
            "          - text: First block\n",
            "          - text: Second block\n",
            "          - spacer: 165mm\n",
            "          - text: Continued\n",
        ),
        Some("4mm"),
    );
    assert_eq!(pdf.get_pages().len(), 2);
    assert!(page_text(&pdf, 2).contains("Continued"));
    let y = page_text_baselines(&pdf, 1);
    let normal = 9.5 * 1.4 + 4.0 * keelson_core::blocks::MM;
    assert!((y[1] - y[2] - normal).abs() < 0.01, "expected the original 4mm gap, got baselines {y:?}");
}

#[test]
fn a_bottom_panel_carries_the_entire_preceding_block_to_page_two() {
    let pdf = pagination_pdf(&pagination_layout(145), None);
    assert_eq!(pdf.get_pages().len(), 2);
    let first = page_text(&pdf, 1);
    let second = page_text(&pdf, 2);
    assert!(first.contains("Quotation details"));
    for want in ["TERMS AND CONDITIONS", "Exclusions: Travel", "Disclaimer: Estimates", "ABOUT US"] {
        assert!(!first.contains(want) && second.contains(want), "{want} should appear on page 2 only");
    }
}

fn pagination_layout(spacer_mm: u32) -> String {
    format!(concat!(
        "          - text: Quotation details\n",
        "          - spacer: {}mm\n",
        "          - text: ['TERMS AND CONDITIONS', 'Exclusions: Travel', 'Disclaimer: Estimates']\n",
        "          - box: {{ title: ABOUT US, text: About the company, at: bottom, panel: true }}\n",
    ), spacer_mm)
}

fn pagination_pdf(layout: &str, gap: Option<&str>) -> lopdf::Document {
    let (start, blocks) = SAMPLE.split_once("        layout:\n").unwrap();
    let (_, costing) = blocks.split_once("      costing:\n").unwrap();
    let gap = gap.map(|gap| format!(", gap: {gap}")).unwrap_or_default();
    let yaml = format!("{start}        layout:\n{layout}      costing:\n{costing}")
        .replace("size: A4,", "size: A5,")
        // The two-line draft banner fits above this top margin.
        .replace("margin: 14mm 14mm 18mm,", "margin: 15mm 14mm 17mm,")
        .replace(r##"style: { color: "#1d3557" }"##, &format!(r##"style: {{ color: "#1d3557"{gap} }}"##));
    let mut t = ready(&yaml);
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    let r = get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{id}/quotation?format=pdf"));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    pdf_doc(&r.body)
}

fn page_text_baselines(pdf: &lopdf::Document, page: u32) -> Vec<f32> {
    let content = pdf.get_page_content(pdf.get_pages()[&page]).unwrap();
    lopdf::content::Content::decode(&content).unwrap().operations.iter()
        .filter(|op| op.operator == "Tm")
        .map(|op| op.operands[5].as_float().unwrap())
        .collect()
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

/// The sample, with each company's own logo (a file field) in the header,
/// falling back to the `logo` asset.
fn company_logo_sample() -> String {
    let y = SAMPLE
        .replace("      contact: { type: text }\n      about: { type: text }\n", "      contact: { type: text }\n      about: { type: text }\n      logo: { type: file, accept: [image/*] }\n")
        .replace("              logo: logo\n", "              logo: { field: company.logo, asset: logo }\n");
    assert!(y.contains("field: company.logo") && y.contains("logo: { type: file"));
    y
}

/// The sizes (width, height) of the images a PDF draws.
fn image_sizes(d: &lopdf::Document) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = d
        .objects
        .values()
        .filter_map(|o| o.as_stream().ok())
        .filter(|st| st.dict.get(b"Subtype").ok().and_then(|s| s.as_name().ok()) == Some(b"Image"))
        .map(|st| (st.dict.get(b"Width").unwrap().as_i64().unwrap(), st.dict.get(b"Height").unwrap().as_i64().unwrap()))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn upload_file(t: &mut T, bytes: &[u8]) -> String {
    let admin = t.admin.clone();
    let r = t.call(&admin, "POST", "/api/v1/files", bytes.to_vec(), &[("X-Filename", "logo.png"), ("Content-Type", "image/png")]);
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(r.status, 201, "{}", v);
    v["id"].as_str().unwrap().to_string()
}

#[test]
fn a_header_logo_comes_from_the_linked_company_and_a_kept_copy_keeps_its_bytes() {
    let mut t = ready(&company_logo_sample());
    let admin = t.admin.clone();
    let id = anchor(&mut t, 0);
    let path = format!("/api/v1/documents/Quotation/{}/quotation", id);
    let pdf = |t: &mut T, key: &str, q: &str| {
        let r = get(t, key, &format!("{}?format=pdf{}", path, q));
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        r.body
    };
    // no company logo yet: the asset
    assert_eq!(image_sizes(&pdf_doc(&pdf(&mut t, &admin, ""))), vec![(340, 80)]);
    // the company's own logo wins over the asset
    let (_, q) = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null);
    let co = q["company"].as_str().unwrap().to_string();
    let f1 = upload_file(&mut t, STAMP);
    let (c, r) = t.json(&admin, "PATCH", &format!("/api/v1/records/Company/{}", co), json!({"logo": f1}));
    assert_eq!(c, 200, "{}", r);
    assert_eq!(image_sizes(&pdf_doc(&pdf(&mut t, &admin, ""))), vec![(220, 220)], "the company logo, not the asset");
    let (_, data) = t.json(&admin, "GET", &format!("{}?format=json", path), Value::Null);
    assert_eq!(data["record"]["company.logo"]["id"], json!(f1), "the data object says which file: {}", data);
    // issue: the kept copy holds the bytes used then, whatever the company uploads later
    let (c, r) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", r);
    let v1 = pdf(&mut t, &admin, "");
    let f2 = upload_file(&mut t, TINY);
    t.json(&admin, "PATCH", &format!("/api/v1/records/Company/{}", co), json!({"logo": f2}));
    assert_eq!(pdf(&mut t, &admin, "&version=1"), v1, "a kept PDF is never drawn again");
    assert!(!image_sizes(&pdf_doc(&v1)).contains(&(4, 3)));
    assert!(image_sizes(&pdf_doc(&pdf(&mut t, &admin, "&preview=1"))).contains(&(4, 3)), "a draft shows the new logo");
    // revise and issue again: version 2 has the new logo, version 1 still the old
    t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Revised"}));
    let (c, r) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", r);
    assert!(image_sizes(&pdf_doc(&pdf(&mut t, &admin, "&version=2"))).contains(&(4, 3)));
    assert_eq!(pdf(&mut t, &admin, "&version=1"), v1);
}

#[test]
fn a_logo_through_a_link_follows_the_read_rules() {
    // only managers read companies: a sales person's draft falls back to the asset
    let yaml = company_logo_sample().replace("      about: { type: text }\n      logo:", "      about: { type: text }\n      logo:").replace(
        "  Customer:\n    fields:",
        "  Customer:\n    fields:",
    );
    let yaml = yaml.replacen("      logo: { type: file, accept: [image/*] }\n", "      logo: { type: file, accept: [image/*] }\n    access:\n      - { roles: [manager], allow: [all] }\n", 1);
    let mut t = ready(&yaml);
    let (admin, sales, manager) = (t.admin.clone(), t.sales.clone(), t.manager.clone());
    let id = anchor(&mut t, 0);
    let (_, q) = t.json(&admin, "GET", &format!("/api/v1/records/Quotation/{}", id), Value::Null);
    let f = upload_file(&mut t, STAMP);
    t.json(&admin, "PATCH", &format!("/api/v1/records/Company/{}", q["company"].as_str().unwrap()), json!({"logo": f}));
    let sizes = |t: &mut T, key: &str| {
        let r = get(t, key, &format!("/api/v1/documents/Quotation/{}/quotation?format=pdf", id));
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        image_sizes(&pdf_doc(&r.body))
    };
    assert_eq!(sizes(&mut t, &manager), vec![(220, 220)]);
    assert_eq!(sizes(&mut t, &sales), vec![(340, 80)], "sales may not read companies: the asset instead");
    let (_, data) = t.json(&sales, "GET", &format!("/api/v1/documents/Quotation/{}/quotation?format=json", id), Value::Null);
    assert!(data["record"].get("company.logo").is_none(), "{}", data);

    // a customer document cannot name a file a customer may not see
    let e = check(&company_logo_sample().replace("logo: { type: file, accept: [image/*] }", "logo: { type: file, accept: [image/*], read: [manager] }"));
    assert!(e.contains("`company.logo` is not shown to a customer"), "{}", e);
    for (from, to, want) in [
        ("field: company.logo, asset: logo", "field: company.nope, asset: logo", "`nope` is not a field of Company"),
        ("field: company.logo, asset: logo", "field: company.name", "`company.name` is not a file field of Company"),
        ("field: company.logo, asset: logo", "asset: logo", "logo: needs `field`"),
        ("field: company.logo, asset: logo", "field: company.logo, asset: signature", "asset `signature` is not declared"),
        ("field: company.logo, asset: logo", "field: company.logo, size: 3", "unknown option `size`"),
        ("field: company.logo, asset: logo", "field: tax_rate.logo", "is not a link"),
    ] {
        let e = check(&company_logo_sample().replace(from, to));
        assert!(e.contains(want), "expected `{}` in:\n{}", want, e);
    }
    // an image block takes the same, falling back to its asset
    let img = company_logo_sample().replace("image: { asset: stamp, height: 28mm }", "image: { field: company.logo, asset: stamp, height: 28mm }");
    assert_eq!(check(&img), "");
    assert!(check(&img.replace("field: company.logo, asset: stamp", "field: company.address")).contains("not a file field"));
}

/// The sample with a tax rate per line, and total rows: the subtotal, one
/// row per tax rate, and the total.
fn per_rate_sample() -> String {
    let y = SAMPLE
        .replace("      unit_price: { type: money, required: true }\n", "      unit_price: { type: money, required: true }\n      rate: { type: number, default: 8 }\n")
        .replace("expr: \"round(amount * coalesce(quotation.tax_rate, 0) / 100, 2)\"", "expr: \"round(amount * rate / 100, 2)\"")
        .replace(
            "              total: { label: \"TOTAL (MYR)\", sums: { amount: subtotal, tax: tax, net: total } }\n",
            "              total:\n                - { label: SUBTOTAL, sums: { amount: subtotal } }\n                - { label: \"SST {rate}%\", group: rate, sums: { tax: sum }, when: \"rate > 0\" }\n                - { label: \"TOTAL (MYR)\", sums: { net: total } }\n",
        );
    assert!(y.contains("group: rate") && y.contains("amount * rate"), "{}", y);
    y
}

#[test]
fn a_total_row_per_tax_rate_sums_its_own_lines() {
    let mut t = ready(&per_rate_sample());
    let admin = t.admin.clone();
    let id = anchor(&mut t, 1);
    // the second line (5 x 1,519.00 = 7,595.00) at 6%, the optional one at 0%
    let (_, lines) = t.json(&admin, "GET", &format!("/api/v1/records/QuotationLine?quotation={}&sort=position", id), Value::Null);
    let ids: Vec<String> = lines["items"].as_array().unwrap().iter().map(|l| l["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/QuotationLine/{}", ids[1]), json!({"rate": 6})).0, 200);
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/QuotationLine/{}", ids[2]), json!({"rate": 0})).0, 200);
    let path = format!("/api/v1/documents/Quotation/{}/quotation", id);
    let r = get(&mut t, &admin, &format!("{}?format=pdf", path));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let text = page_text(&pdf_doc(&r.body), 1);
    // 28,500.00 at 8% = 2,280.00; 7,595.00 at 6% = 455.70; 36,095.00 + 2,735.70 = 38,830.70
    for want in ["SUBTOTAL", "36,095.00", "SST 8%", "2,280.00", "SST 6%", "455.70", "TOTAL (MYR)", "38,830.70"] {
        assert!(text.contains(want), "`{}` not in:\n{}", want, text);
    }
    assert!(!text.contains("SST 0%"), "a row's `when` hides the 0% group: {}", text);
    assert!(text.find("SST 8%").unwrap() < text.find("SST 6%").unwrap(), "in the order the lines first show each rate");
    let html = String::from_utf8_lossy(&get(&mut t, &admin, &path).body).to_string();
    assert!(html.contains("<tr class=\"total more\"><td colspan=") && html.contains("SST 6%") && html.contains("455.70"), "{}", html);
    // a line taken out of a group by having no rate is in no row
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/QuotationLine/{}", ids[1]), json!({"rate": null})).0, 200);
    let text = page_text(&pdf_doc(&get(&mut t, &admin, &format!("{}?format=pdf", path)).body), 1);
    assert!(text.contains("SST 8%") && !text.contains("SST 6%"), "{}", text);
}

#[test]
fn grouped_total_rows_are_checked() {
    let y = per_rate_sample();
    assert_eq!(check(&y), "");
    for (from, to, want) in [
        ("group: rate, sums: { tax: sum }", "group: rte, sums: { tax: sum }", "total[1].group: `rte` is not a field of QuotationLine"),
        ("group: rate, sums: { tax: sum }", "group: rate, sums: { tax: tax }", "a row per `rate` adds up its own lines; write `sum`"),
        ("group: rate, sums: { tax: sum }", "group: rate, sums: { taxes: sum }", "`taxes` is not the `value` of a column"),
        ("label: \"SST {rate}%\"", "label: \"SST {rat}%\"", "`rat` is not a field of Quotation"),
        ("when: \"rate > 0\" }", "when: \"rat > 0\" }", "total[1].when: `rat` is not a field"),
        ("group: rate, sums", "group: cost, sums", "`cost` is not shown to a customer"),
        ("group: rate, sums: { tax: sum }", "group: rate, sums: { tax: sum }, order: desc", "unknown option `order`"),
        ("label: \"SST {rate}%\"", "label: \"SST {rate|fancy}%\"", "`{rate|fancy}`: unknown format"),
    ] {
        let e = check(&y.replace(from, to));
        assert!(e.contains(want), "expected `{}` in:\n{}", want, e);
    }
    let e = check(&SAMPLE.replace("total: { label: \"TOTAL (MYR)\", sums: { amount: subtotal, tax: tax, net: total } }", "total: 3"));
    assert!(e.contains("total: must be a row"), "{}", e);
}

#[test]
fn documents_keep_the_current_copy_after_delivery_and_enforce_its_permissions() {
    // companies are for managers only; a customer letter shows the company's logo
    let yaml = r#"
keelson: 1
app: { name: letters, title: Letters }
roles:
  sales:   { title: Sales }
  manager: { title: Manager, inherits: [sales] }
assets:
  logo: { kind: image, title: Logo }
entities:
  Company:
    fields:
      name: { type: text, required: true }
      logo: { type: file, accept: [image/*] }
    access:
      - { roles: [manager], allow: [all] }
  Letter:
    fields:
      company: { type: ref, entity: Company }
      subject: { type: text }
      status: { type: enum, values: [Draft, Issued, Sent, Accepted, Declined, Withdrawn], default: Draft }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued, Sent, Accepted, Declined, Withdrawn]
      transitions:
        - { name: issue, from: [Draft], to: Issued }
        - { name: send, from: [Draft, Issued], to: Sent }
        - { name: accept, from: [Draft, Sent], to: Accepted }
        - { name: decline, from: [Draft, Accepted], to: Declined }
        - { name: withdraw, from: [Draft, Declined], to: Withdrawn }
        - { name: redo, from: [Withdrawn], to: Draft }
    documents:
      letter:
        title: Letter
        audience: customer
        freeze_on: issue
        layout:
          - header: { logo: { field: company.logo, asset: logo }, title: LETTER }
          - text: "{subject}"
"#;
    let mut t = workspace(yaml);
    let (admin, sales, manager) = (t.admin.clone(), t.sales.clone(), t.manager.clone());
    assert_eq!(t.upload_asset(&admin, "logo", LOGO.to_vec()).0, 201);
    let f = upload_file(&mut t, STAMP);
    let (_, co) = t.json(&admin, "POST", "/api/v1/records/Company", json!({"name": "Example Company", "logo": f}));
    let (c, l) = t.json(&admin, "POST", "/api/v1/records/Letter", json!({"company": co["id"], "subject": "First letter"}));
    assert_eq!(c, 201, "{}", l);
    let id = l["id"].as_str().unwrap().to_string();
    let record = format!("/api/v1/records/Letter/{id}");
    let list = format!("/api/v1/documents/Letter/{id}");
    let html = format!("{list}/letter");
    let pdf = format!("{html}?format=pdf");
    let data = format!("{html}?format=json");
    let args = json!({"entity": "Letter", "id": id, "document": "letter"});
    // Sales may read the letter, but may neither issue nor open a copy with this company's logo.
    let (c, e) = t.json(&sales, "PATCH", &record, json!({"status": "Issued"}));
    assert_eq!(c, 403, "{}", e);
    assert!(e["error"]["message"].as_str().unwrap().contains("would leave out"), "{}", e);
    let (c, e) = t.json(&manager, "PATCH", &record, json!({"status": "Issued"}));
    assert_eq!(c, 200, "{}", e);
    let kept_pdf = get(&mut t, &manager, &format!("{pdf}&version=1")).body;
    let kept_html = get(&mut t, &manager, &format!("{html}?version=1")).body;
    let (_, kept_data) = t.json(&manager, "GET", &format!("{data}&version=1"), Value::Null);
    assert_eq!(image_sizes(&pdf_doc(&kept_pdf)), vec![(220, 220)]);
    assert!(!page_text(&pdf_doc(&kept_pdf), 1).contains("DRAFT"));
    assert_eq!(kept_data["doc"]["final"], true);
    for status in ["Issued", "Sent", "Accepted", "Declined", "Withdrawn"] {
        assert_eq!(t.json(&manager, "PATCH", &record, json!({"status": status, "subject": "Edited letter"})).0, 200);
        assert_eq!(get(&mut t, &manager, &pdf).body, kept_pdf, "{status}");
        assert_eq!(get(&mut t, &manager, &html).body, kept_html, "{status}");
        assert_eq!(t.json(&manager, "GET", &data, Value::Null), (200, kept_data.clone()), "{status}");
        for path in [&pdf, &html, &data] {
            assert_eq!(get(&mut t, &sales, path).status, 403, "{status}");
        }
        let (_, listed) = t.json(&sales, "GET", &list, Value::Null);
        assert!(listed["items"][0].get("draft_current").is_none(), "{listed}");
        assert_eq!(listed["items"][0]["versions"][0]["may_open"], false, "{listed}");
    }
    let (error, content) = mcp(&mut t, &manager, "get_document", args.clone());
    assert!(!error, "{content:?}");
    assert_eq!(keelson_core::assets::unbase64(content[1]["resource"]["blob"].as_str().unwrap()).unwrap(), kept_pdf);
    assert!(mcp(&mut t, &sales, "get_document", args).0);

    // Revising makes the live draft current, with the fallback logo for sales.
    assert_eq!(t.json(&manager, "PATCH", &record, json!({"status": "Draft"})).0, 200);
    let r = get(&mut t, &sales, &pdf);
    assert_eq!(r.status, 200);
    assert_eq!(image_sizes(&pdf_doc(&r.body)), vec![(340, 80)]);
    assert!(page_text(&pdf_doc(&r.body), 1).contains("DRAFT"));
    assert_eq!(t.json(&sales, "GET", &list, Value::Null).1["items"][0]["draft_current"], true);
    assert_eq!(t.json(&manager, "PATCH", &record, json!({"status": "Issued"})).0, 200);
    let (code, reissued) = t.json(&manager, "GET", &data, Value::Null);
    assert_eq!(code, 200);
    assert_eq!(reissued["doc"]["version"], 2);
    assert_eq!(reissued["record"]["subject"], "Edited letter");
    assert_eq!(get(&mut t, &manager, &format!("{pdf}&version=1")).body, kept_pdf);

    let (code, historical) = t.json(&admin, "POST", "/api/v1/records/Letter", json!({"subject": "Already sent"}));
    assert_eq!(code, 201);
    let other = historical["id"].as_str().unwrap();
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/Letter/{other}"), json!({"status": "Sent"})).0, 200);
    let r = get(&mut t, &admin, &format!("/api/v1/documents/Letter/{other}/letter?format=pdf"));
    assert_eq!(r.status, 200);
    assert!(page_text(&pdf_doc(&r.body), 1).contains("DRAFT"));
}

#[test]
fn documents_show_the_revised_quotation_submitted_for_approval_as_a_draft() {
    let mut t = workspace(r#"
keelson: 1
app: { name: quotations, title: Quotations }
entities:
  Quotation:
    fields:
      subject: { type: text }
      status: { type: enum, values: [DRAFT, PENDING_APPROVAL, APPROVED, ISSUED], default: DRAFT }
    lifecycle:
      field: status
      initial: DRAFT
      states: [DRAFT, PENDING_APPROVAL, APPROVED, ISSUED]
      transitions:
        - { name: submit, from: [DRAFT], to: PENDING_APPROVAL }
        - { name: approve, from: [PENDING_APPROVAL], to: APPROVED }
        - { name: issue, from: [APPROVED], to: ISSUED }
        - { name: revise, from: [ISSUED], to: DRAFT }
    documents:
      quotation:
        freeze_on: issue
        layout:
          - text: "{subject}"
"#);
    let admin = t.admin.clone();
    let (code, q) = t.json(&admin, "POST", "/api/v1/records/Quotation", json!({"subject": "Original quotation"}));
    assert_eq!(code, 201, "{q}");
    let id = q["id"].as_str().unwrap();
    let record = format!("/api/v1/records/Quotation/{id}");
    let list = format!("/api/v1/documents/Quotation/{id}");
    let html = format!("{list}/quotation");
    for status in ["PENDING_APPROVAL", "APPROVED", "ISSUED"] {
        let (code, r) = t.json(&admin, "PATCH", &record, json!({"status": status}));
        assert_eq!(code, 200, "{r}");
    }
    let (code, r) = t.json(&admin, "PATCH", &record, json!({"status": "DRAFT", "subject": "Revised quotation"}));
    assert_eq!(code, 200, "{r}");
    let (code, r) = t.json(&admin, "PATCH", &record, json!({"status": "PENDING_APPROVAL"}));
    assert_eq!(code, 200, "{r}");

    let r = get(&mut t, &admin, &html);
    assert_eq!(r.status, 200);
    let text = String::from_utf8(r.body).unwrap();
    assert!(text.contains("keelson-draft") && text.contains("Revised quotation"), "{text}");
    let r = get(&mut t, &admin, &format!("{html}?format=pdf"));
    assert_eq!(r.status, 200);
    let text = page_text(&pdf_doc(&r.body), 1);
    assert!(text.contains("DRAFT") && text.contains("Revised quotation"), "{text}");
    let (code, data) = t.json(&admin, "GET", &format!("{html}?format=json"), Value::Null);
    assert_eq!(code, 200, "{data}");
    assert_eq!(data["doc"]["final"], false);
    assert_eq!(data["record"]["status"], "PENDING_APPROVAL");
    assert_eq!(data["record"]["subject"], "Revised quotation");
    let (code, listed) = t.json(&admin, "GET", &list, Value::Null);
    assert_eq!(code, 200, "{listed}");
    assert_eq!(listed["items"][0]["draft_current"], true);
    assert_eq!(listed["items"][0]["versions"][0]["version"], 1);
}

/// One MCP tool call over `POST /mcp`: (isError, content).
fn mcp(t: &mut T, key: &str, name: &str, args: Value) -> (bool, Vec<Value>) {
    let (c, r) = t.json(key, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}));
    assert_eq!(c, 200, "{r}");
    (r["result"]["isError"] == json!(true), r["result"]["content"].as_array().cloned().unwrap_or_default())
}

/// `get_document`: the PDF over MCP, the same file and the same checks as `?format=pdf`.
#[test]
fn get_document_returns_the_pdf_over_mcp_with_the_same_checks() {
    let mut t = ready(SAMPLE);
    let (admin, sales, nobody) = (t.admin.clone(), t.sales.clone(), t.nobody.clone());
    let id = anchor(&mut t, 0);
    let args = |extra: Value| {
        let mut a = json!({"entity": "Quotation", "id": id, "document": "quotation"});
        a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        a
    };
    let pdf_of = |content: &[Value]| -> Vec<u8> {
        assert_eq!(content[1]["type"], json!("resource"), "{content:?}");
        assert_eq!(content[1]["resource"]["mimeType"], json!("application/pdf"));
        keelson_core::assets::unbase64(content[1]["resource"]["blob"].as_str().unwrap()).unwrap()
    };
    // a draft, drawn now and marked DRAFT
    let (err, content) = mcp(&mut t, &sales, "get_document", args(json!({})));
    assert!(!err, "{content:?}");
    let meta: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!((meta["draft"].clone(), meta["version"].clone()), (json!(true), Value::Null), "{meta}");
    let bytes = pdf_of(&content);
    assert_eq!(meta["size"], json!(bytes.len()));
    assert!(page_text(&pdf_doc(&bytes), 1).contains("DRAFT"));
    // issued: the kept PDF, byte for byte what REST serves
    let (c, _) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 200);
    let rest = get(&mut t, &admin, &format!("/api/v1/documents/Quotation/{}/quotation?format=pdf", id)).body;
    for a in [json!({}), json!({"version": 1})] {
        let (err, content) = mcp(&mut t, &sales, "get_document", args(a));
        assert!(!err, "{content:?}");
        let meta: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!((meta["draft"].clone(), meta["version"].clone()), (json!(false), json!(1)), "{meta}");
        assert_eq!(pdf_of(&content), rest);
    }
    // preview: a draft again, from the record as it is now
    let (_, content) = mcp(&mut t, &sales, "get_document", args(json!({"preview": true})));
    assert!(page_text(&pdf_doc(&pdf_of(&content)), 1).contains("DRAFT"));
    // refusals, each as REST answers them
    let refused = |t: &mut T, key: &str, a: Value| -> Value {
        let (err, content) = mcp(t, key, "get_document", a);
        assert!(err, "should be refused: {content:?}");
        assert_eq!(content.len(), 1, "no file with a refusal");
        serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap_or_else(|_| json!({"code": content[0]["text"]}))
    };
    // someone who may not read the quotation gets what a missing one gets
    let hidden = refused(&mut t, &nobody, args(json!({})));
    let mut ghost = args(json!({}));
    ghost["id"] = json!("no-such-quotation");
    let missing = refused(&mut t, &nobody, ghost);
    assert_eq!(hidden["code"], missing["code"]);
    assert_eq!(hidden["code"], json!("not_found"));
    assert_eq!(refused(&mut t, &admin, args(json!({"version": 9})))["code"], json!("not_found"));
    assert_eq!(refused(&mut t, &admin, args(json!({"document": "costing"})))["code"], json!("pdf_not_available"));
    assert_eq!(refused(&mut t, &admin, args(json!({"document": "nothing"})))["code"], json!("not_found"));
    assert_eq!(refused(&mut t, &admin, args(json!({"version": 0})))["code"], json!("bad_request"));
    assert_eq!(refused(&mut t, &admin, json!({"entity": "Quotation", "id": id}))["code"], json!("required"));
    assert!(refused(&mut t, &admin, args(json!({"format": "html"})))["code"].as_str().unwrap().contains("unknown argument"));
}

/// The Files page lists a kept version only to those who may open it, the
/// same as the record's own document list, under its document's title.
#[test]
fn the_files_page_lists_kept_versions_only_to_who_may_open_them() {
    let mut t = ready(SAMPLE);
    let (admin, sales, nobody) = (t.admin.clone(), t.sales.clone(), t.nobody.clone());
    let id = anchor(&mut t, 0);
    let (c, _) = t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"}));
    assert_eq!(c, 200);
    let kept = |t: &mut T, key: &str| -> Vec<Value> {
        let (c, r) = t.json(key, "GET", "/api/v1/files?entity=Quotation", Value::Null);
        assert_eq!(c, 200, "{r}");
        r["items"].as_array().unwrap().iter().filter(|i| i["source"] == json!("document")).cloned().collect()
    };
    let docs = |t: &mut T, key: &str| -> Vec<(String, bool)> {
        let (_, r) = t.json(key, "GET", &format!("/api/v1/documents/Quotation/{}", id), Value::Null);
        r["items"].as_array().map(|a| a.iter().flat_map(|d| d["versions"].as_array().cloned().unwrap_or_default().into_iter().map(|v| (d["name"].as_str().unwrap().to_string(), v["may_open"] == json!(true)))).collect()).unwrap_or_default()
    };
    for key in [&admin, &sales] {
        let listed: Vec<String> = kept(&mut t, key).iter().map(|i| i["doc"].as_str().unwrap().to_string()).collect();
        let opens: Vec<String> = docs(&mut t, key).into_iter().filter(|(_, o)| *o).map(|(d, _)| d).collect();
        let mut a = listed.clone();
        a.sort();
        let mut b = opens.clone();
        b.sort();
        assert_eq!(a, b, "the page lists exactly the versions this person may open");
    }
    let mine = kept(&mut t, &admin);
    let q = mine.iter().find(|i| i["doc"] == json!("quotation")).expect("the issued quotation is listed");
    assert_eq!((q["version"].clone(), q["type"].clone(), q["mime"].clone()), (json!(1), json!("pdf"), json!("application/pdf")));
    assert!(q["kind"].as_str().is_some_and(|k| !k.is_empty()));
    let body = get(&mut t, &admin, q["url"].as_str().unwrap()).body;
    assert_eq!(&body[..4], b"%PDF");
    assert!(kept(&mut t, &nobody).is_empty(), "someone who cannot read the quotation sees none of it");
    // the same over MCP
    let (err, content) = mcp(&mut t, &admin, "list_files", json!({"entity": "Quotation", "type": "pdf"}));
    assert!(!err, "{content:?}");
    let r: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert!(r["items"].as_array().unwrap().iter().any(|i| i["doc"] == json!("quotation")));
    let (err, _) = mcp(&mut t, &admin, "list_files", json!({"folder": "x"}));
    assert!(err, "an unknown argument is refused");
}
