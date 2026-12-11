use super::*;

const LOGO: &[u8] = include_bytes!("../../../keelson/tests-fixtures/logo.png");
const SIGNATURE: &[u8] = include_bytes!("../../../keelson/tests-fixtures/stamp.png");
const PARAGRAPH: &str = "The example studio will prepare a draft, review it with the customer, and deliver a final copy after approval. The team will agree on milestones before work begins and will confirm each delivery by email. Short last line.";

fn sample_contract() -> Value {
    serde_yaml::from_str(r#"
assets:
  logo: { title: Example logo }
  signature: { title: Example signature }
  wrong_kind: { title: Font, kind: font }
entities:
  Company:
    fields:
      logo: { type: file }
      private_logo: { type: file, read: [manager] }
  Paper:
    fields:
      reference: { type: text }
      prepared_on: { type: date }
      company: { type: ref, entity: Company }
      signature: { type: file }
      private_signature: { type: file, read: [manager] }
      private_note: { type: text, read: [manager] }
      balance: { type: money }
      terms: { type: text }
      paragraph: { type: text }
      missing: { type: text }
  Line:
    fields:
      parent: { type: ref, entity: Paper }
      description: { type: text }
      amount: { type: money }
      batch: { type: text }
"#).unwrap()
}

fn data() -> Value {
    json!({
        "record": {
            "reference": "EX-0101",
            "prepared_on": "2026-12-12",
            "balance": -1250.5,
            "terms": "Delivery: By appointment\n\nPayment: Within 30 days",
            "paragraph": PARAGRAPH,
            "signature": {"id": "signed", "name": "signature.png", "mime": "image/png", "size": SIGNATURE.len()},
        },
        "doc": { "title": "Example Studio", "final": true },
        "lines": [
            { "description": "Setup credit", "batch": "Setup", "amount": -2000 },
            { "description": "Support credit", "batch": "Support", "amount": -1250.5 },
            { "description": "Setup correction", "batch": "Setup", "amount": 150 },
            { "description": "Other charge", "amount": 50 },
        ]
    })
}

fn embeds() -> Embeds {
    let mut embeds = Embeds::default();
    for (asset, bytes) in [("logo", LOGO), ("signature", SIGNATURE)] {
        embeds.assets.insert(asset.into(), ("image/png".into(), Arc::new(bytes.to_vec())));
    }
    embeds.images.insert("signed".into(), ("image/png".into(), Arc::new(SIGNATURE.to_vec())));
    embeds
}

fn layout(yaml: &str) -> Value {
    let mut def: Value = serde_yaml::from_str(yaml).unwrap();
    def["audience"] = json!("customer");
    def["lines"] = json!({"entity": "Line", "via": "parent"});
    def
}

fn render_example(name: &str, def: &Value, data: &Value) -> Rendered {
    let errors = check_layout(&sample_contract(), "Paper", name, def);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let output = render_with(embeds(), name, def, data, false, true).unwrap();
    assert!(output.warnings.is_empty(), "{:?}", output.warnings);
    output
}

const CHROME: &str = r##"
page:
  size: A5
  margin: 10mm
  header:
    logo: { field: company.logo, asset: logo, height: 8mm }
    text: ["**EXAMPLE STUDIO**", "Paper {reference} · {prepared_on|DD/MM/YYYY}"]
    rule: true
    skip_first: true
  footer: { text: "{reference} · Page {page} of {pages}", align: center, rule: true }
style: { gap: 2mm }
layout:
  - text: { text: "**Example paper**", size: 22 }
  - text: "A cover page for {reference}."
  - page_break
  - text: { text: "**Schedule of work**", size: 16, keep_with_next: true }
  - table:
      rows: lines
      header_align: right
      columns:
        - { title: Work item, value: description }
        - { title: Amount, value: amount, money: accounting, width: 30mm }
"##;

#[test]
fn running_header_and_footer_with_a_cover_and_a_long_table() {
    let def = layout(CHROME);
    let mut sample = data();
    sample["lines"] = json!((1..=96).map(|i| json!({
        "description": format!("Sample work item {i:03}"),
        "amount": if i % 2 == 0 { -125.5 } else { 350.0 },
    })).collect::<Vec<_>>());
    assert_eq!(crate::blocks::asset_names(&def), ["logo"]);
    assert_eq!(crate::blocks::image_paths(&def), [vec!["company".to_string(), "logo".into()]]);
    let out = render_example("page-header-footer", &def, &sample);
    for part in ["@top-center", "@page :first", "content: none", "@bottom-center", "text-align: center", "border-top: 0.75pt solid",
        "<b>EXAMPLE STUDIO</b>", "Paper EX-0101 · 12/12/2026", "Sample work item 096", "counter(page)", "counter(pages)"] {
        assert!(out.html.contains(part), "{part}");
    }
    let doc = crate::blocks::resolve(&def, &sample, &embeds(), false).unwrap();
    assert!(crate::pdf::render(&doc).unwrap().pages >= 5);
    assert!(render_with(Embeds::default(), "paper", &def, &sample, false, true).is_err());

    let mut every_page = def;
    every_page["page"]["header"]["skip_first"] = json!(false);
    let html = render_example("page-header-every-page", &every_page, &sample).html;
    assert!(!html.contains("@page :first"));
    assert_eq!(html.matches("<b>EXAMPLE STUDIO</b>").count(), 2);
}

#[test]
fn inline_rows_styled_columns_and_accounting_group_totals() {
    let def = layout(r##"
style: { grid: true, fill: "#dde4ee" }
layout:
  - text: { text: "**Paper details**", size: 18, keep_with_next: true }
  - table:
      header: false
      grid_color: "#64829a"
      padding_y: 3mm
      columns:
        - { width: 1, fill: "#e8f3f5", alternate_fill: "#d7e9ed", color: "#174e65", valign: middle }
        - { width: 2, align: justify }
        - { width: 1, fill: "#e8f3f5", valign: middle }
        - { width: 1, align: right, valign: middle }
      rows:
        - ["**Reference**", ["{reference}", {text: "Customer record", size: 7, color: "#456789"}], "**Credit**", {value: balance, money: accounting}]
        - ["**Date**", "{prepared_on|DD/MM/YYYY}", "Currency", "MYR"]
  - table:
      rows: lines
      header_align: right
      grid_color: "#64829a"
      padding_y: 2mm
      columns:
        - { title: Work, text: ["{description}", {text: "{batch}", size: 8, color: "#174e65"}] }
        - { title: Amount, value: amount, money: accounting, width: 32mm }
      total:
        - { label: "{batch} subtotal", group: batch, placement: after_group, sums: {amount: sum}, fill: "#d7e9ed", color: "#174e65" }
        - { label: Balance, sums: {amount: balance}, fill: "#174e65", color: "#fff", money: accounting }
"##);
    let out = render_example("tables-and-totals", &def, &data());
    assert_eq!(out.html.matches("<thead>").count(), 1);
    for part in ["border-color:#64829a", "padding-block:8.5pt", "text-align:right", "background-color:#e8f3f5",
        "background-color:#d7e9ed", "color:#174e65", "vertical-align:middle", "font-size:7.0pt;color:#456789",
        "(1,250.50)", "(2,000.00)", "(1,850.00)", "150.00", "color:#ffffff;background-color:#174e65"] {
        assert!(out.html.contains(part), "{part}");
    }
    let positions: Vec<_> = ["Setup credit", "Support credit", "Support subtotal", "Setup correction", "Setup subtotal", "Other charge", "Balance"]
        .map(|word| out.html.find(word).unwrap()).into();
    assert!(positions.windows(2).all(|w| w[0] < w[1]), "{positions:?}");
}

#[test]
fn title_bullets_italic_justify_and_empty_text() {
    let def = layout(r##"
page: { size: A5 }
layout:
  - header:
      title: { text: "Example project", size: 32, bold: false }
      text: ["**EXAMPLE STUDIO**", "{reference}"]
      rule: true
  - text: { text: "Delivery and payment", size: 15, keep_with_next: true }
  - text: { text: "{terms|labels}", list: bullet, italic: true, color: "#174e65" }
  - text: { text: ["{paragraph}", "This line ends a separate paragraph."], align: justify }
  - text: { text: ["{missing|labels}", "", "  "], list: bullet, align: justify, italic: true, keep_with_next: true }
  - table:
      header: false
      columns: [{ width: 1, fill: "#e8f3f5" }, { width: 3, align: justify }]
      rows:
        - ["**Work plan**", "{paragraph}"]
"##);
    let out = render_example("type-and-lists", &def, &data());
    for part in ["font-size:32.0pt", "font-style:italic", "break-after:avoid", "<li><b>Delivery:</b>",
        "<li><b>Payment:</b>", "text-align:justify;text-align-last:left", "<div>This line ends a separate paragraph.</div>"] {
        assert!(out.html.contains(part), "{part}");
    }
    assert_eq!(out.html.matches("<li>").count(), 2);
    let doc = crate::blocks::resolve(&def, &data(), &embeds(), false).unwrap();
    assert_eq!(doc.blocks.len(), 5);
    let pdf = out.pdf.unwrap();
    for name in [b"KeelsonSans-Italic".as_slice(), b"KeelsonSans-BoldItalic"] {
        assert!(pdf.windows(name.len()).any(|w| w == name));
    }
}

#[test]
fn signature_box_sources_and_colours() {
    let def = layout(r##"
style: { fill: "#e9eef2" }
layout:
  - text: { text: "**Approved for delivery**", size: 18, keep_with_next: true }
  - boxes:
      - title: Signed by the customer
        text: ["Avery Example", "{prepared_on|DD/MM/YYYY}"]
        image: {field: signature, asset: signature, height: 14mm}
        fill: "#e8f3f5"
        color: "#174e65"
      - title: Approved by the studio
        align: center
        image: {asset: signature, height: 12mm}
        fill: "#f5efe1"
        color: "#674514"
"##);
    assert_eq!(doc_asset_names(&def), ["signature"]);
    assert_eq!(crate::blocks::image_fields(&def), ["signature"]);
    let out = render_example("signature-boxes", &def, &data());
    assert_eq!(out.html.matches("alt=\"Signature\"").count(), 2);
    for part in ["background-color:#e8f3f5", "color:#174e65", "background-color:#f5efe1", "color:#674514", "height:39.7pt"] {
        assert!(out.html.contains(part), "{part}");
    }
    let mut file_only = def.clone();
    file_only["layout"][1]["boxes"][0]["image"].as_object_mut().unwrap().remove("asset");
    let mut file_embeds = embeds();
    file_embeds.assets.remove("signature");
    assert!(crate::blocks::resolve(&file_only, &data(), &file_embeds, false).unwrap_err().contains("asset `signature`"));
    file_only["layout"][1]["boxes"].as_array_mut().unwrap().pop();
    let file = render_with(file_embeds, "signature", &file_only, &data(), false, true).unwrap();
    assert_eq!(file.html.matches("alt=\"Signature\"").count(), 1);
}

#[test]
fn heading_near_the_end_of_a_page() {
    let def = layout(r#"
page: { size: A5, margin: 12pt, footer: {text: "Page {page} of {pages}"} }
style: { gap: 3mm }
layout:
  - text: "Page one starts here."
  - spacer: 495pt
  - text: { text: "**Project approval**", size: 18, keep_with_next: true }
  - text: { text: "{missing}", list: bullet }
  - text: "Send the signed copy to the example studio."
"#);
    let out = render_example("kept-heading", &def, &data());
    assert!(out.html.contains("break-inside:avoid;break-after:avoid;"));
    let doc = crate::blocks::resolve(&def, &data(), &embeds(), false).unwrap();
    assert_eq!(crate::pdf::render(&doc).unwrap().pages, 2);
}

#[test]
fn layout_options_refuse_invalid_values_and_hidden_fields() {
    let def = layout(r##"
page:
  header: { logo: { asset: logo, height: 8mm }, text: "{reference}", rule: true, skip_first: true }
  footer: { text: "Page {page} of {pages}", align: center, rule: true }
layout:
  - header: {title: {text: Example, size: 30}}
  - text: {text: "{terms|labels}", list: bullet, italic: true, align: justify, keep_with_next: true}
  - boxes:
      - {text: Signature, fill: "#def", color: "#123", image: {asset: signature, field: signature, height: 8mm}}
  - table:
      rows: lines
      grid_color: "#567"
      padding_y: 2mm
      header: true
      header_align: right
      columns:
        - {text: [{text: "{description}", size: 8, color: "#123"}], fill: "#def", alternate_fill: "#fed", color: "#123", valign: middle}
        - {value: amount, money: accounting}
      total:
        - {label: "{batch} subtotal", group: batch, placement: after_group, sums: {amount: sum}, fill: "#456", color: "#fff", money: accounting}
  - table:
      header: false
      columns: [{}]
      rows: [["{reference}"]]
"##);
    let contract = sample_contract();
    assert!(check_layout(&contract, "Paper", "paper", &def).is_empty());
    let cases = [
        ("/page/header", json!("header"), "must be a map"),
        ("/page/header/skip_first", json!("yes"), "must be true or false"),
        ("/page/header/rule", json!(1), "must be true or false"),
        ("/page/header/text", json!("{private_note}"), "is not shown to a customer"),
        ("/page/header/text", json!("{reference|mystery}"), "unknown format"),
        ("/page/header/logo/height", json!("0mm"), "must be a positive length"),
        ("/page/header/logo", json!({"field":"company.private_logo"}), "is not shown to a customer"),
        ("/page/header/logo", json!({"asset":"wrong_kind"}), "it is declared as kind font"),
        ("/page/header/logo", json!({"asset":"unknown"}), "is not declared"),
        ("/page/header/logo", json!({"width":"8mm"}), "unknown option `width`"),
        ("/page/header/logo", json!({}), "needs `asset`"),
        ("/page/footer/align", json!("justify"), "must be left, center or right"),
        ("/page/footer/rule", json!("line"), "must be true or false"),
        ("/page/footer/text", json!("{private_note}"), "is not shown to a customer"),
        ("/page/footer", json!({"align":"right"}), "needs `text` or `rule: true`"),
        ("/page/footer", json!({"text":"Hello","place":"left"}), "unknown option `place`"),
        ("/layout/0/header/title/size", json!(49), "must be a font size in points from 5 to 48"),
        ("/layout/1/text/list", json!("numbered"), "must be bullet"),
        ("/layout/1/text/align", json!("spread"), "must be left, center, right or justify"),
        ("/layout/1/text/italic", json!("true"), "must be true or false"),
        ("/layout/1/text/keep_with_next", json!(1), "must be true or false"),
        ("/layout/2/boxes/0/fill", json!("red"), "must be a colour"),
        ("/layout/2/boxes/0/color", json!("#12345"), "must be a colour"),
        ("/layout/2/boxes/0/image/field", json!("private_signature"), "is not shown to a customer"),
        ("/layout/2/boxes/0/image/field", json!("reference"), "is not a file field"),
        ("/layout/2/boxes/0/image/height", json!(-3), "must be a positive length"),
        ("/layout/2/boxes/0/image/asset", json!("unknown"), "is not declared"),
        ("/layout/3/table/grid_color", json!("red"), "must be a colour"),
        ("/layout/3/table/padding_y", json!(-2), "must be a non-negative length"),
        ("/layout/3/table/header", json!("false"), "must be true or false"),
        ("/layout/3/table/header_align", json!("justify"), "must be left, center or right"),
        ("/layout/3/table/columns/0/fill", json!("red"), "must be a colour"),
        ("/layout/3/table/columns/0/alternate_fill", json!("red"), "must be a colour"),
        ("/layout/3/table/columns/0/color", json!("red"), "must be a colour"),
        ("/layout/3/table/columns/0/valign", json!("bottom"), "must be middle"),
        ("/layout/3/table/columns/0/text/0/size", json!("8pt"), "must be a font size in points"),
        ("/layout/3/table/columns/0/text/0/color", json!("#aé0"), "must be a colour"),
        ("/layout/3/table/columns/1/money", json!("parentheses"), "must be true, false or accounting"),
        ("/layout/3/table/total/0/placement", json!("inline"), "must be after_group"),
        ("/layout/3/table/total/0", json!({"label":"Subtotal","sums":{"amount":"sum"},"placement":"after_group"}), "after_group requires `group`"),
        ("/layout/3/table/total/0/fill", json!("#XYZ"), "must be a colour"),
        ("/layout/3/table/total/0/color", json!("white"), "must be a colour"),
        ("/layout/3/table/total/0/money", json!("currency"), "must be true, false or accounting"),
        ("/layout/4/table/rows", json!("record"), "must be `lines` or a list of rows"),
        ("/layout/4/table/rows/0", json!(["a", "b"]), "one for each column"),
        ("/layout/4/table/rows/0/0", json!("{private_note}"), "is not shown to a customer"),
        ("/layout/4/table/rows/0/0", json!({"value":"private_note"}), "is not shown to a customer"),
        ("/layout/4/table/rows/0/0", json!({"value":"balance","money":"brackets"}), "must be true, false or accounting"),
        ("/layout/4/table/columns/0", json!({"title":"Wrong","value":"description"}), "unknown option `value`"),
        ("/layout/4/table/columns/0", json!("column"), "must be a map"),
    ];
    for (path, value, want) in cases {
        let mut invalid = def.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        let errors = check_layout(&contract, "Paper", "paper", &invalid).join("\n");
        assert!(errors.contains(want), "{path}: wanted {want}, got {errors:?}");
    }
    for key in ["where", "total"] {
        let mut invalid = def.clone();
        invalid["layout"][4]["table"][key] = json!("anything");
        let errors = check_layout(&contract, "Paper", "paper", &invalid).join("\n");
        assert!(errors.contains(&format!(".{key}: requires `rows: lines`")), "{errors}");
    }
}

#[test]
fn page_bands_refuse_to_take_the_whole_page() {
    let mut def = layout(CHROME);
    def["page"]["header"]["logo"]["height"] = json!("600pt");
    // A huge narrow logo could use the whole height. A long header is enough even with a wide logo.
    def["page"]["header"]["text"] = json!(vec!["Example Studio"; 80]);
    let error = render_with(embeds(), "paper", &def, &data(), false, true).err().unwrap();
    assert!(format!("{error:?}").contains("page.header and page.footer leave no room"));
}

#[test]
fn custom_box_entries_use_declared_images_and_normal_field_visibility() {
    let def = layout(r##"
layout:
  - boxes:
      - border: false
        padding: 4mm
        entries:
          - { text: "**Name**", size: 9, color: "#1b4f8a" }
          - { image: { field: signature, height: 12mm }, min_height: 15mm }
          - { text: Caption, size: 8, color: "#888", rule_above: "#222" }
"##);
    assert_eq!(crate::blocks::image_fields(&def), ["signature"]);
    let out = render_example("box-entries", &def, &data());
    for snippet in ["border:0;padding:11.3pt", "font-size:9.0pt", "min-height:42.5pt",
        "height:34.0pt", "border-top:0.75pt solid #222222", "break-inside:avoid"] {
        assert!(out.html.contains(snippet), "{snippet}");
    }
    let mut hidden = def;
    hidden["layout"][0]["boxes"][0]["entries"][1]["image"]["field"] = json!("private_signature");
    let errors = check_layout(&sample_contract(), "Paper", "paper", &hidden);
    assert!(errors.iter().any(|e| e.contains("private_signature") && e.contains("not shown")), "{errors:?}");
}
