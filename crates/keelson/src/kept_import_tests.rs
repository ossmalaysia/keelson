//! Documents already issued in the old system, brought in by `keelson import`
//! as kept versions: from a JSON Lines file (an archived PDF named by path or
//! by a file field, or drawn at import), through a map (`documents:` with
//! `final_when`), checked by `--verify`, and carried through an export and an
//! import again, on SQLite and (with KEELSON_TEST_POSTGRES) PostgreSQL.
use crate::migrate_tests::{skip_note, sqlite_file, Dir, PgDb, Ws};
use crate::test_support::{root, who};
use keelson_core::auth::Actor;
use keelson_core::documents::{self, Served};
use keelson_core::{handle, params, App};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { name: docs, timezone: "+08:00" }
roles:
  sales: { title: Sales }
  manager: { title: Manager, inherits: [sales] }
entities:
  Customer:
    fields:
      name: { type: text, required: true }
  Quotation:
    fields:
      number: { type: text }
      customer: { type: ref, entity: Customer }
      status: { type: enum, values: [DRAFT, ISSUED, REVISING], default: DRAFT }
      internal_note: { type: text, read: [manager] }
      legacy_pdf: { type: file, accept: [pdf] }
    computed:
      total: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: amount } }
    lifecycle:
      field: status
      initial: DRAFT
      states: [DRAFT, ISSUED, REVISING]
      transitions:
        - { name: issue, from: [DRAFT, REVISING], to: ISSUED }
        - { name: revise, from: [ISSUED], to: REVISING }
    documents:
      quotation:
        title: Quotation
        audience: customer
        lines: { entity: QuotationLine, via: quotation }
        filename: "{number}.html"
        freeze_on: issue
        layout:
          - header: { title: QUOTATION, text: ["{number}"] }
          - table:
              rows: lines
              columns:
                - { title: ITEM, text: ["{description}"] }
                - { title: AMOUNT, value: amount, money: true }
      note:
        title: Cover note
        lines: { entity: QuotationLine, via: quotation }
        freeze_on: issue
        template: "<p>Note {{ record.number }}: {% for l in lines %}{{ l.description }};{% endfor %}</p>"
      preview:
        title: Preview
        template: "<p>{{ record.number }}</p>"
  QuotationLine:
    fields:
      quotation: { type: ref, entity: Quotation, required: true }
      description: { type: text }
      amount: { type: money }
"#;

const PDF1: &[u8] = b"%PDF-1.4 the issued quotation Q-1 from the old system";
const PDF3: &[u8] = b"%PDF-1.4 the issued cover note of Q-3";

/// A workspace with the documents contract and the old system's files.
fn ws(tag: &str, map: &str) -> Ws {
    let w = Ws::new(tag, map);
    std::fs::write(w.dir.path("contract.yaml"), CONTRACT).unwrap();
    std::fs::create_dir_all(w.dir.path("legacy-files/q")).unwrap();
    std::fs::write(w.dir.path("legacy-files/q/q1.pdf"), PDF1).unwrap();
    std::fs::write(w.dir.path("legacy-files/q/q3.pdf"), PDF3).unwrap();
    std::fs::write(w.dir.path("legacy-files/q/not-a-pdf.txt"), b"hello").unwrap();
    w
}

/// The old system's records: Q-1 issued with its archived PDF in a file
/// field, Q-2 issued with no archive (drawn at import), Q-3 issued with an
/// archived cover note, Q-4 still a draft.
fn records() -> Vec<Value> {
    vec![
        json!({"entity": "Customer", "id": "c1", "data": {"name": "Acme"}}),
        json!({"entity": "Quotation", "id": "q1", "updated_at": "2025-01-12T15:30:00+08:00", "data": {"number": "Q-1", "customer": "c1", "status": "ISSUED", "internal_note": "margin 30%",
            "legacy_pdf": {"file": "q/q1.pdf", "name": "Q-1.pdf"}},
            "documents": {"quotation": {"final": true, "field": "legacy_pdf"}}}),
        json!({"entity": "Quotation", "id": "q2", "data": {"number": "Q-2", "customer": "c1", "status": "ISSUED"}, "documents": {"quotation": {"final": true}, "note": {"final": true}}}),
        json!({"entity": "Quotation", "id": "q3", "data": {"number": "Q-3", "customer": "c1", "status": "ISSUED"}, "documents": {"note": {"file": "q/q3.pdf", "kept_by": "old system", "kept_at": "2024-12-01T09:00:00Z"}}}),
        json!({"entity": "Quotation", "id": "q4", "data": {"number": "Q-4", "customer": "c1", "status": "DRAFT"}, "documents": {"quotation": {"final": false}}}),
        // lines come after their quotations: documents drawn at import still list them
        json!({"entity": "QuotationLine", "id": "l1", "data": {"quotation": "q2", "description": "Laptops", "amount": 1200}}),
        json!({"entity": "QuotationLine", "id": "l2", "data": {"quotation": "q2", "description": "Bags", "amount": 80}}),
    ]
}

fn jsonl(w: &Ws, name: &str, lines: &[Value]) -> std::path::PathBuf {
    let p = w.dir.path(name);
    std::fs::write(&p, lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n")).unwrap();
    p
}

fn serve(app: &App, who: &Actor, ent: &str, id: &str, doc: &str, query: &str) -> Result<Served, keelson_core::ApiErr> {
    documents::serve(&app.db, &app.contract, app.files.as_deref(), who, ent, id, doc, query, false)
}

/// The bytes a served document holds (read from the file store when it names a file).
fn body(app: &App, s: &Served) -> (String, Vec<u8>) {
    let (kind, b, f) = match s {
        Served::Html { body, file_id, .. } => ("html", body.clone(), file_id.clone()),
        Served::Pdf { body, file_id, .. } => ("pdf", body.clone(), file_id.clone()),
        Served::Json(v) => ("json", Some(v.to_string().into_bytes()), None),
    };
    let bytes = b.unwrap_or_else(|| app.files.as_deref().unwrap().read(&f.unwrap()).unwrap());
    (kind.to_string(), bytes)
}

fn data(app: &App, ent: &str, id: &str, doc: &str, query: &str) -> Value {
    match serve(app, &root(), ent, id, doc, &format!("format=json{}", query)).unwrap() {
        Served::Json(v) => v,
        _ => panic!("expected json"),
    }
}

fn versions(app: &App, ent: &str, id: &str, doc: &str) -> Vec<Value> {
    let l = documents::list(&app.db, &app.contract, &root(), ent, id).unwrap();
    l["items"].as_array().unwrap().iter().find(|d| d["name"] == doc).unwrap()["versions"].as_array().unwrap().clone()
}

/// Every kept version, as comparable rows (no ids: file ids are new after an import).
fn kept_rows(app: &App) -> Vec<Value> {
    let mut st = app.db.prepare("SELECT entity, record_id, doc, version, sha256, size, pdf_size, rendered_at, rendered_by, filename, data, hidden FROM _documents ORDER BY entity, record_id, doc, version").unwrap();
    st.query_map(params![], |r| {
        Ok(json!([r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?, r.get::<_, Option<i64>>(6)?,
            r.get::<_, String>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, Option<String>>(9)?, r.get::<_, Option<String>>(10)?, r.get::<_, Option<String>>(11)?]))
    })
    .unwrap()
    .map(|r| r.unwrap())
    .collect()
}

fn move_to(app: &App, id: &str, status: &str) {
    documents::set_store(app.files.clone());
    handle(&app.db, &app.contract, &root(), "PATCH", &format!("/api/v1/records/Quotation/{}", id), &json!({"status": status}).to_string()).unwrap_or_else(|e| panic!("{:?}", e));
}

/// The JSON Lines import and what it keeps, on any database.
fn import_keeps_issued_documents(w: &Ws) {
    let file = jsonl(w, "records.jsonl", &records());
    assert_eq!(w.import_jsonl(&file, &w.dir.path("legacy-files")), 0);
    let app = w.app();

    // Q-1: the archived PDF is kept version 1 and is what the document serves, as HTML or as PDF
    let v = versions(&app, "Quotation", "q1", "quotation");
    assert_eq!(v.len(), 1, "{:?}", v);
    assert_eq!((v[0]["version"].as_i64(), v[0]["imported"].as_bool(), v[0]["formats"].clone()), (Some(1), Some(true), json!(["pdf"])));
    assert_eq!(v[0]["rendered_at"], "2025-01-12T07:30:00.000Z", "kept when the record was last changed");
    for q in ["", "format=pdf", "format=html"] {
        let s = serve(&app, &root(), "Quotation", "q1", "quotation", q).unwrap();
        assert_eq!(body(&app, &s), ("pdf".to_string(), PDF1.to_vec()), "{}", q);
    }
    let d = data(&app, "Quotation", "q1", "quotation", "");
    assert_eq!((d["doc"]["final"].as_bool(), d["doc"]["version"].as_i64(), d["record"]["number"].as_str()), (Some(true), Some(1), Some("Q-1")));
    assert!(d["record"].get("internal_note").is_none(), "a customer document leaves out what its audience may not see");
    // a sales person (no `read` on internal_note) may open it, as one of a document Keelson issued
    let sales = who("sam", &["sales"]);
    assert!(serve(&app, &sales, "Quotation", "q1", "quotation", "").is_ok());
    assert_eq!(versions(&app, "Quotation", "q1", "quotation")[0]["may_open"], true);

    // Q-2: no archive: drawn at import from the record and its lines (which came later in the file), and kept
    let (kind, html) = body(&app, &serve(&app, &root(), "Quotation", "q2", "quotation", "").unwrap());
    let html = String::from_utf8(html).unwrap();
    assert_eq!(kind, "html");
    assert!(!html.contains("keelson-draft"), "a kept document has no DRAFT banner");
    assert!(html.contains("Laptops") && html.contains("Bags") && html.contains("Q-2"), "{}", html);
    assert_eq!(body(&app, &serve(&app, &root(), "Quotation", "q2", "quotation", "format=pdf").unwrap()).0, "pdf", "a layout kept at import keeps its PDF too");
    assert_eq!(data(&app, "Quotation", "q2", "quotation", "")["lines"].as_array().unwrap().len(), 2);
    let (_, note) = body(&app, &serve(&app, &root(), "Quotation", "q2", "note", "").unwrap());
    assert_eq!(String::from_utf8(note).unwrap(), "<p>Note Q-2: Laptops;Bags;</p>");

    // Q-3: an HTML template document served as its archived PDF (no 415), with who and when from the line
    let s = serve(&app, &root(), "Quotation", "q3", "note", "format=pdf").unwrap();
    assert_eq!(body(&app, &s).1, PDF3.to_vec());
    let v = versions(&app, "Quotation", "q3", "note");
    assert_eq!((v[0]["rendered_by"].as_str(), v[0]["rendered_at"].as_str()), (Some("old system"), Some("2024-12-01T09:00:00.000Z")));
    // its quotation document was not issued: a draft
    let (_, draft) = body(&app, &serve(&app, &root(), "Quotation", "q3", "quotation", "").unwrap());
    assert!(String::from_utf8(draft).unwrap().contains("keelson-draft"));

    // Q-4 (`final: false`): nothing kept
    assert!(versions(&app, "Quotation", "q4", "quotation").is_empty());
    assert_eq!(data(&app, "Quotation", "q4", "quotation", "")["doc"]["final"], false);

    // one audit row per kept document
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM _audit WHERE action LIKE 'import document %'", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 4);

    // a later re-issue keeps version 2, drawn by Keelson; version 1 stays the archived PDF
    move_to(&app, "q1", "REVISING");
    move_to(&app, "q1", "ISSUED");
    let v = versions(&app, "Quotation", "q1", "quotation");
    assert_eq!(v.iter().map(|x| (x["version"].as_i64().unwrap(), x["imported"].as_bool().unwrap())).collect::<Vec<_>>(), vec![(1, true), (2, false)]);
    assert_eq!(body(&app, &serve(&app, &root(), "Quotation", "q1", "quotation", "").unwrap()).0, "html");
    assert_eq!(body(&app, &serve(&app, &root(), "Quotation", "q1", "quotation", "version=1").unwrap()).1, PDF1.to_vec());
    assert_eq!(data(&app, "Quotation", "q1", "quotation", "")["doc"]["version"], 2);
    drop(app);

    // the same file again with --replace adds no version
    let before = kept_rows(&w.app());
    let rest = w.args(&[file.to_string_lossy().to_string(), "--files-dir".into(), w.dir.s("legacy-files"), "--replace".into()]);
    assert_eq!(crate::import_cli::main(&rest), 0);
    assert_eq!(kept_rows(&w.app()), before);
}

/// Export, then import into `b`: the same kept versions, byte for byte.
fn round_trip(a: &Ws, b: &Ws) {
    let out = a.dir.path("export");
    let e = a.export(&out);
    assert_eq!(e["documents"], 6, "{}", e);
    let text = std::fs::read_to_string(out.join("records.jsonl")).unwrap();
    let q1: Value = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|l| l["id"] == "q1").unwrap();
    assert_eq!(q1["documents"]["quotation"].as_array().unwrap().len(), 2, "every kept version, oldest first: {}", q1);
    assert_eq!(b.import_jsonl(&out.join("records.jsonl"), &out.join("files")), 0);
    let (ra, rb) = (kept_rows(&a.app()), kept_rows(&b.app()));
    assert_eq!(ra.len(), 6);
    assert_eq!(ra, rb, "the same versions, checksums, sizes, dates, issuers, names and data");
    let app = b.app();
    assert_eq!(body(&app, &serve(&app, &root(), "Quotation", "q1", "quotation", "version=1").unwrap()).1, PDF1.to_vec());
    assert!(serve(&app, &who("sam", &["sales"]), "Quotation", "q2", "quotation", "").is_ok(), "who may open a version is kept too");
}

#[test]
fn an_import_keeps_issued_documents_and_an_export_carries_them() {
    let a = ws("kept-a", "entities: {}\n");
    import_keeps_issued_documents(&a);
    let b = ws("kept-b", "entities: {}\n");
    round_trip(&a, &b);
}

#[test]
fn kept_documents_on_postgres() {
    let Some(pa) = PgDb::new("kepta") else { return skip_note("kept_documents_on_postgres") };
    let Some(pb) = PgDb::new("keptb") else { return };
    let a = ws("kept-pg-a", "entities: {}\n").with_db(&pa.url);
    import_keeps_issued_documents(&a);
    let b = ws("kept-pg-b", "entities: {}\n").with_db(&pb.url);
    round_trip(&a, &b);
    // and back to SQLite
    let c = ws("kept-pg-c", "entities: {}\n");
    round_trip(&b, &c);
}

#[test]
fn a_documents_entry_that_does_not_fit_is_refused_with_nothing_written() {
    let w = ws("kept-bad", "entities: {}\n");
    let q = |docs: Value, data: Value| {
        let mut d = json!({"number": "Q-9", "status": "ISSUED"});
        d.as_object_mut().unwrap().extend(data.as_object().unwrap().clone());
        json!({"entity": "Quotation", "id": "q9", "data": d, "documents": docs})
    };
    let cases = [
        (q(json!({"invoice": {"final": true}}), json!({})), "Quotation has no document `invoice`"),
        (q(json!({"preview": {"final": true}}), json!({})), "`preview` has no `freeze_on`"),
        (q(json!({"quotation": {"field": "legacy_pdf"}}), json!({})), "this line gives no file in legacy_pdf"),
        (q(json!({"quotation": {"field": "number"}}), json!({})), "`number` is not a file field"),
        (q(json!({"quotation": {"file": "q/q1.pdf", "field": "legacy_pdf"}}), json!({"legacy_pdf": {"file": "q/q1.pdf"}})), "give one of `file`, `field`"),
        (q(json!({"quotation": {"file": "../q1.pdf"}}), json!({})), "must be a path inside the files folder"),
        (q(json!({"quotation": {"file": "q/not-a-pdf.txt"}}), json!({})), "neither a PDF nor an .html file"),
        (q(json!({"quotation": {"file": "q/missing.pdf"}}), json!({})), "cannot read `q/missing.pdf`"),
        (q(json!({"quotation": {"final": "yes"}}), json!({})), "final: must be true or false"),
        (q(json!({"quotation": {"stamp": 1}}), json!({})), "`stamp` is not part of a kept document"),
        (q(json!({"quotation": {"hidden": {"record": []}}}), json!({})), "hidden: goes with `data`"),
    ];
    let files = w.dir.path("legacy-files");
    for (line, want) in cases {
        let app = w.app();
        let errs = keelson_core::import::run(&app.db, &app.contract, app.files.as_deref(), &|p| crate::import_cli::read_under(Some(&files), p), &line.to_string(), &Default::default());
        let errs = errs.expect_err(&format!("refused: {}", line));
        assert!(errs.iter().any(|e| e.contains(want)), "{} -> {:?}", want, errs);
        assert_eq!(w.count("Quotation"), 0, "nothing written");
    }
    let app = w.app();
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM _documents", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    // a dry run checks (and draws) everything, keeps nothing
    let file = jsonl(&w, "ok.jsonl", &records());
    let rest = w.args(&[file.to_string_lossy().to_string(), "--files-dir".into(), w.dir.s("legacy-files"), "--dry-run".into()]);
    assert_eq!(crate::import_cli::main(&rest), 0);
    let n: i64 = app.db.query_row("SELECT COUNT(*) FROM _documents", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

const LEGACY: &str = r#"
CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE quotations (id INTEGER PRIMARY KEY, customer_id INTEGER, number TEXT, status TEXT NOT NULL, pdf_path TEXT, note_path TEXT);
CREATE TABLE lines (id INTEGER PRIMARY KEY, quotation_id INTEGER NOT NULL, description TEXT, amount NUMERIC);
INSERT INTO customers VALUES (1, 'Acme');
INSERT INTO quotations VALUES (1, 1, 'Q-1', 'issued', 'q/q1.pdf', NULL);
INSERT INTO quotations VALUES (2, 1, 'Q-2', 'issued', NULL, 'q/q3.pdf');
INSERT INTO quotations VALUES (3, 1, NULL, 'draft', NULL, NULL);
INSERT INTO lines VALUES (1, 2, 'Laptops', 1200);
"#;

const MAP: &str = r#"
entities:
  Customer:
    from: customers
    id_prefix: "c"
    fields: { name: name }
  Quotation:
    from: quotations
    id_prefix: "q"
    fields:
      number: number
      customer: { ref: Customer, column: customer_id }
      status: { column: status, map: { draft: DRAFT, issued: ISSUED } }
      legacy_pdf: { file: pdf_path, content_type: application/pdf, missing: "null" }
    drop: [note_path]
    documents:
      quotation: { final_when: "status != 'DRAFT'", field: legacy_pdf }
      note: { final_when: "status == 'ISSUED'", file: note_path }
  QuotationLine:
    from: lines
    id_prefix: "l"
    fields:
      quotation: { ref: Quotation, column: quotation_id }
      description: description
      amount: amount
"#;

#[test]
fn a_map_marks_issued_documents_and_verify_checks_them() {
    let d = Dir::new("kept-map");
    let src = sqlite_file(&d, "legacy.db", LEGACY);
    let w = ws("kept-map", MAP);
    let r = w.import(&src, &[]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!(r["documents"], json!({"Quotation": 4}), "{}", r);
    let warn = r["warnings"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>().join("\n");
    assert!(warn.contains("Quotation from quotations `2`: document quotation is final but legacy_pdf holds no file; it is drawn from the record at import"), "{}", warn);
    assert!(warn.contains("Quotation from quotations `1`: document note is final but `note_path` is empty"), "{}", warn);
    let app = w.app();
    assert_eq!(body(&app, &serve(&app, &root(), "Quotation", "q1", "quotation", "").unwrap()).1, PDF1.to_vec());
    assert_eq!(body(&app, &serve(&app, &root(), "Quotation", "q2", "note", "format=pdf").unwrap()).1, PDF3.to_vec());
    assert!(String::from_utf8(body(&app, &serve(&app, &root(), "Quotation", "q2", "quotation", "").unwrap()).1).unwrap().contains("Laptops"));
    assert!(versions(&app, "Quotation", "q3", "quotation").is_empty(), "a draft is not final");
    let v = w.verify(&src, &["--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    // a kept version that is not the source's file, or one missing, fails verify
    app.db.execute("UPDATE _documents SET sha256 = 'x' WHERE record_id = 'q1'", params![]).unwrap();
    app.db.execute("DELETE FROM _documents WHERE record_id = 'q2' AND doc = 'note'", params![]).unwrap();
    let v = w.verify(&src, &["--all"]).unwrap();
    assert_eq!(v["result"], "FAIL");
    let listed = v["entities"]["Quotation"]["listed"].to_string();
    assert!(listed.contains("Quotation `q1`: document quotation: the kept version is not the source's file `q/q1.pdf`"), "{}", listed);
    assert!(listed.contains("Quotation `q2`: document note: issued in the source, but Keelson keeps no imported version"), "{}", listed);
}

#[test]
fn a_merge_line_marks_a_mapped_record_s_document_as_issued() {
    let d = Dir::new("kept-merge");
    let src = sqlite_file(&d, "legacy.db", LEGACY);
    let map = MAP.replace("      quotation: { final_when: \"status != 'DRAFT'\", field: legacy_pdf }\n", "");
    let w = ws("kept-merge", &map);
    let extra = w.dir.s("extra.jsonl");
    // the file is one the map fills; the merge line only says the document was issued with it
    std::fs::write(&extra, r#"{"entity":"Quotation","id":"q1","merge":true,"documents":{"quotation":{"final":true,"field":"legacy_pdf"}}}"#).unwrap();
    let r = w.import(&src, &["--also", &extra]).unwrap_or_else(|e| panic!("{:#?}", e));
    assert_eq!((r["documents"]["Quotation"].as_i64(), r["merged_records"].as_i64()), (Some(3), Some(1)), "{}", r);
    let app = w.app();
    assert_eq!(body(&app, &serve(&app, &root(), "Quotation", "q1", "quotation", "").unwrap()).1, PDF1.to_vec());
    let v = w.verify(&src, &["--also", &extra, "--all"]).unwrap();
    assert_eq!(v["result"], "PASS", "{}", crate::verify::markdown(&v));
    // a document the map already keeps, given differently, needs override
    let w2 = ws("kept-merge-2", MAP);
    std::fs::write(&extra, r#"{"entity":"Quotation","id":"q2","merge":true,"documents":{"note":{"final":true}}}"#).unwrap();
    let e = w2.import(&src, &["--also", &extra]).unwrap_err().join("\n");
    assert!(e.contains("the map already keeps document note, differently; to replace it, list it: \"override\": [\"documents\"]"), "{}", e);
}

#[test]
fn a_map_documents_section_is_checked_before_any_row_is_read() {
    let d = Dir::new("kept-map-bad");
    let src = sqlite_file(&d, "legacy.db", LEGACY);
    let bad = MAP
        .replace("quotation: { final_when: \"status != 'DRAFT'\", field: legacy_pdf }", "quotation: { final_when: \"stage != 'DRAFT'\", field: number }\n      invoice: { file: nope }\n      preview: { final_when: \"status ==\" }");
    let w = ws("kept-map-bad", &bad);
    let errs = w.import(&src, &[]).unwrap_err().join("\n");
    for want in [
        "entities.Quotation.documents.quotation.final_when: `stage` is not a stored field of Quotation",
        "entities.Quotation.documents.quotation.field: `number` is not a file field of Quotation",
        "entities.Quotation.documents.invoice: Quotation has no document `invoice`",
        "entities.Quotation.documents.invoice.file: the source has no column `nope`",
        "entities.Quotation.documents.preview: `preview` has no `freeze_on`",
        "entities.Quotation.documents.preview.final_when: `status ==` does not parse",
    ] {
        assert!(errs.contains(want), "{}\n--- in ---\n{}", want, errs);
    }
    // the shape first: one source of the file, known keys
    let shape = crate::map::parse(&MAP.replace("note: { final_when", "note: { field: legacy_pdf, stamp: x, final_when")).unwrap_err().join("\n");
    assert!(shape.contains("entities.Quotation.documents.note: give `field` (a file field of the record) or `file` (a column with a path), not both"), "{}", shape);
    assert!(shape.contains("stamp"), "{}", shape);
}
