//! Barcodes and QR codes in documents (`barcode` blocks and `barcode`
//! columns): the contract check, the HTML (inline SVG) and the PDF, where a
//! code is drawn as black rectangles, read back here bar by bar.
use crate::documents_tests::{workspace, SAMPLE, T};

const LOGO: &[u8] = include_bytes!("../tests-fixtures/logo.png");
use keelson_core::barcode::{encode, Code};
use keelson_core::changes;
use serde_json::json;

fn check(y: &str) -> String {
    changes::parse_and_check(y).err().unwrap_or_default().join("\n")
}

/// The sample quotation with its number as a Code 128 block, the customer
/// as a QR code, and each line's title as a barcode column.
fn coded() -> String {
    SAMPLE
        .replace(
            "          - table:\n",
            "          - barcode: { value: \"{number|or:DRAFT}\", align: right }\n          - barcode: { value: \"{customer_name}\", kind: qr, width: 20mm }\n          - table:\n",
        )
        .replace("- { title: QTY, value: quantity, align: right }", "- { title: CODE, value: title, barcode: code128 }\n                - { title: QTY, value: quantity, align: right }")
}

/// A workspace with the sample's logo uploaded, and a quotation in it.
fn quotation(t: &mut T) -> String {
    let admin = t.admin.clone();
    assert_eq!(t.upload_asset(&admin, "logo", LOGO.to_vec()).0, 201);
    let (_, co) = t.json(&admin, "POST", "/api/v1/records/Company", json!({"name": "Anchor Sprint"}));
    let (_, cu) = t.json(&admin, "POST", "/api/v1/records/Customer", json!({"name": "Sinar Maju", "address": "PJ"}));
    let (c, q) = t.json(&admin, "POST", "/api/v1/records/Quotation", json!({"company": co["id"], "customer": cu["id"], "date": "2026-12-10", "tax_rate": 0}));
    assert_eq!(c, 201, "{}", q);
    let id = q["id"].as_str().unwrap().to_string();
    let (c, l) = t.json(&admin, "POST", "/api/v1/records/QuotationLine", json!({"quotation": id, "title": "SKU-0042", "quantity": 2, "unit_price": 10}));
    assert_eq!(c, 201, "{}", l);
    id
}

/// Each run of black rectangles on page 1, as (x, y, w, h) in points.
fn black_rects(pdf: &[u8]) -> Vec<[f32; 4]> {
    if let Ok(d) = std::env::var("KEELSON_PDF_DUMP") {
        std::fs::write(format!("{}/barcodes.pdf", d), pdf).unwrap();
    }
    let d = lopdf::Document::load_mem(pdf).expect("the PDF parses");
    let pid = d.get_pages()[&1];
    let content = lopdf::content::Content::decode(&d.get_page_content(pid).unwrap()).unwrap();
    let num = |o: &lopdf::Object| o.as_float().or_else(|_| o.as_i64().map(|i| i as f32)).unwrap();
    let (mut black, mut out) = (false, vec![]);
    for op in content.operations {
        match op.operator.as_str() {
            "rg" => black = op.operands.iter().all(|o| num(o) == 0.0),
            "re" if black => out.push([num(&op.operands[0]), num(&op.operands[1]), num(&op.operands[2]), num(&op.operands[3])]),
            _ => {}
        }
    }
    out
}

/// The bars of a 1D code as drawn: rectangles of the same height and baseline,
/// turned back into modules of the narrowest bar's width.
fn bars_drawn(rects: &[[f32; 4]], y: f32, h: f32) -> Vec<bool> {
    let mut row: Vec<&[f32; 4]> = rects.iter().filter(|r| (r[1] - y).abs() < 0.01 && (r[3] - h).abs() < 0.01).collect();
    row.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap());
    let m = row.iter().map(|r| r[2]).fold(f32::INFINITY, f32::min);
    let x0 = row[0][0];
    let mut out = vec![];
    for r in row {
        let start = ((r[0] - x0) / m).round() as usize;
        out.resize(start, false);
        out.extend(std::iter::repeat_n(true, (r[2] / m).round() as usize));
    }
    out
}

fn trimmed(code: Code) -> Vec<bool> {
    let Code::Bars(b) = code else { panic!("a 1D code") };
    let first = b.iter().position(|x| *x).unwrap();
    let last = b.iter().rposition(|x| *x).unwrap();
    b[first..=last].to_vec()
}

#[test]
fn a_barcode_block_and_column_are_checked() {
    assert_eq!(check(&coded()), "");
    let cases = [
        (coded().replace("kind: qr", "kind: datamatrix"), "kind: must be one of code128, ean13, qr"),
        (coded().replace("barcode: code128 }", "barcode: upc }"), "barcode: must be one of code128, ean13, qr"),
        (coded().replace("{customer_name}\", kind: qr", "{internal_note}\", kind: qr"), "`internal_note` is not shown to a customer"),
        (coded().replace("value: \"{number|or:DRAFT}\", align: right", "align: right"), "needs `value`"),
        (coded().replace("align: right }", "align: right, text: maybe }"), "text: must be true or false"),
        (coded().replace("align: right }", "align: right, colour: red }"), "unknown option `colour`"),
        (coded().replace("width: 20mm", "width: wide"), "width"),
    ];
    for (yaml, want) in cases {
        let e = check(&yaml);
        assert!(e.contains(want), "expected `{}` in:\n{}", want, e);
    }
    // the short form: just the value, as Code 128
    assert_eq!(check(&SAMPLE.replace("          - table:\n", "          - barcode: \"{number|or:DRAFT}\"\n          - table:\n")), "");
}

#[test]
fn a_document_draws_codes_as_svg_and_as_pdf_bars_that_read_back() {
    let mut t = workspace(&coded());
    let admin = t.admin.clone();
    let id = quotation(&mut t);
    let path = format!("/api/v1/documents/Quotation/{}/quotation", id);

    let r = t.call(&admin, "GET", &path, vec![], &[]);
    let html = String::from_utf8_lossy(&r.body).to_string();
    assert_eq!(r.status, 200, "{}", html);
    if let Ok(d) = std::env::var("KEELSON_PDF_DUMP") {
        std::fs::write(format!("{}/barcodes.html", d), &html).unwrap();
    }
    // two blocks and one cell, each an inline SVG; a 1D code prints its value under it
    assert_eq!(html.matches("<svg").count(), 3, "{}", html);
    assert!(html.contains("<div class=\"code-text\"") && html.contains(">DRAFT</div>"), "{}", html);

    let r = t.call(&admin, "GET", &format!("{}?format=pdf", path), vec![], &[]);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let rects = black_rects(&r.body);
    // the number block: 15 mm tall, its bars exactly the Code 128 of DRAFT
    let mm = 72.0 / 25.4;
    let tall: Vec<[f32; 4]> = rects.iter().copied().filter(|r| (r[3] - 15.0 * mm).abs() < 0.01).collect();
    assert!(!tall.is_empty(), "no 15 mm bars in {:?}", rects);
    assert_eq!(bars_drawn(&tall, tall[0][1], tall[0][3]), trimmed(encode("code128", "DRAFT").unwrap()));
    // the line's code: 9 mm tall, the Code 128 of its title
    let cell: Vec<[f32; 4]> = rects.iter().copied().filter(|r| (r[3] - 9.0 * mm).abs() < 0.01).collect();
    assert!(!cell.is_empty(), "no 9 mm bars in {:?}", rects);
    assert_eq!(bars_drawn(&cell, cell[0][1], cell[0][3]), trimmed(encode("code128", "SKU-0042").unwrap()));
    // the QR code: square modules within 20 mm
    let Code::Matrix { size, .. } = encode("qr", "Sinar Maju").unwrap() else { panic!() };
    let module = 20.0 * mm / size as f32;
    assert!(rects.iter().any(|r| (r[3] - module).abs() < 0.01), "no QR modules of {} pt", module);
}

#[test]
fn an_empty_value_draws_nothing_and_a_bad_one_prints_why() {
    let yaml = SAMPLE.replace(
        "          - table:\n",
        "          - barcode: { value: \"{attention}\" }\n          - barcode: { value: \"{customer_name}\", kind: ean13 }\n          - table:\n",
    );
    let mut t = workspace(&yaml);
    let admin = t.admin.clone();
    let id = quotation(&mut t);
    let r = t.call(&admin, "GET", &format!("/api/v1/documents/Quotation/{}/quotation", id), vec![], &[]);
    let html = String::from_utf8_lossy(&r.body).to_string();
    assert_eq!(r.status, 200, "{}", html);
    assert!(!html.contains("<svg"), "{}", html);
    assert!(html.contains("Sinar Maju (ean13 cannot be drawn: ean13 takes 12 digits"), "{}", html);
}
