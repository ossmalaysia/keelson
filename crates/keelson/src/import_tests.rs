//! `keelson import` end to end, on a real SQLite database: records keep their
//! ids, timestamps, states and numbers, and then behave like any other.
use crate::{backends, filestore, import_cli};
use keelson_core::auth::{self, Actor, Scope};
use keelson_core::import::{self, Options, Report};
use keelson_core::{changes, files, handle, params, users, App};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::rc::Rc;

const CONTRACT: &str = r#"
app: { name: sales, timezone: "+08:00" }
entities:
  Customer:
    fields:
      name: { type: text, required: true }
      code: { type: text, required: true }
      email: { type: email }
    computed:
      quotations: { type: number, rollup: { entity: Quotation, via: customer, op: count } }
  Quotation:
    fields:
      number: { type: text, numbering: { pattern: "{customer.code}-{yyyy}-Q{seq:4}", on: issue } }
      customer: { type: ref, entity: Customer, required: true }
      title: { type: text, required: true }
      status: { type: enum, values: [DRAFT, ISSUED, ACCEPTED], default: DRAFT }
      issued_on: { type: date }
      sent_at: { type: datetime }
      pdf: { type: file, accept: [pdf] }
      attachments: { type: file, multiple: true }
    computed:
      total: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: amount } }
      with_tax: { type: money, expr: "total * 1.1" }
    invariants:
      - { id: has_total, expr: "status == 'DRAFT' || total > 0", message: "An issued quotation needs lines" }
    lifecycle:
      field: status
      initial: DRAFT
      states: [DRAFT, ISSUED, ACCEPTED]
      transitions:
        - { name: issue, from: [DRAFT], to: ISSUED, guard: "title != 'blocked'", set: { issued_on: today } }
        - { name: accept, from: [ISSUED], to: ACCEPTED }
  QuotationLine:
    fields:
      quotation: { type: ref, entity: Quotation, required: true }
      amount: { type: money, required: true }
  Ticket:
    fields:
      ref_no: { type: text, numbering: { pattern: "T{seq:3}" } }
      subject: { type: text }
"#;

struct W {
    app: App,
    dir: PathBuf,
}

impl Drop for W {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn workspace() -> W {
    let dir = std::env::temp_dir().join(format!("keelson-import-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(dir.join("source/q")).unwrap();
    let db = backends::open(dir.join("k.db").to_str().unwrap()).unwrap();
    auth::ensure(&db).unwrap();
    users::ensure(&db).unwrap();
    changes::ensure(&db).unwrap();
    let contract = changes::parse_and_check(CONTRACT).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &contract).unwrap();
    // 2026-11-30 04:00 at +08:00
    keelson_engine::set_clock(Some(keelson_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 }));
    let files: Option<Rc<dyn files::FileStore>> = Some(Rc::new(filestore::LocalDir { dir: dir.join("files") }));
    W { app: App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files }, dir }
}

fn root() -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: Some("root".into()), name: "root".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

impl W {
    fn import(&self, lines: &[Value], opts: Options) -> Result<Report, Vec<String>> {
        let text: String = lines.iter().map(|l| format!("{}\n", l)).collect();
        let source = self.dir.join("source");
        let read = move |rel: &str| import_cli::read_under(Some(&source), rel);
        import::run(&self.app.db, &self.app.contract, self.app.files.as_deref(), &read, &text, &opts)
    }
    fn call(&self, method: &str, path: &str, body: Value) -> Result<Value, (u16, String, String)> {
        handle(&self.app.db, &self.app.contract, &root(), method, &format!("/api/v1/records/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
    }
    fn count(&self, sql: &str) -> i64 {
        self.app.db.query_row(sql, params![], |r| r.get(0)).unwrap()
    }
    fn stored_files(&self) -> usize {
        std::fs::read_dir(self.dir.join("files")).map(|d| d.count()).unwrap_or(0)
    }
}

const ACME: &str = "0b9c6a8e-1111-4c1a-9f00-000000000001";
const Q1: &str = "0b9c6a8e-2222-4c1a-9f00-000000000001";
const Q2: &str = "0b9c6a8e-2222-4c1a-9f00-000000000002";
const Q3: &str = "0b9c6a8e-2222-4c1a-9f00-000000000003";

fn sample() -> Vec<Value> {
    vec![
        json!({"entity": "Customer", "id": ACME, "created_at": "2025-01-05T10:00:00.250+08:00", "updated_at": "2025-06-01T00:00:00Z", "version": 4,
               "data": {"name": "Acme", "code": "ACME", "email": "ops@acme.example"}}),
        // issued long ago, in a series of another year; a title the move's guard refuses
        json!({"entity": "Quotation", "id": Q1, "created_at": "2025-02-01T00:00:00Z", "version": 3,
               "data": {"number": "ACME-2025-Q0041", "customer": ACME, "title": "blocked", "status": "ISSUED", "sent_at": "2025-02-01T09:00:00+08:00",
                        "pdf": {"file": "q/q1.pdf", "name": "Q0041.pdf", "content_type": "application/pdf"}}}),
        // this year's series
        json!({"entity": "Quotation", "id": Q2, "data": {"number": "ACME-2026-Q0007", "customer": ACME, "title": "Laptops", "status": "ISSUED",
               "attachments": [{"file": "q/a.txt"}, {"file": "q/b.txt", "name": "notes.txt"}]}}),
        // a number from the old system's scheme: kept, but no series is touched
        json!({"entity": "Quotation", "id": Q3, "data": {"number": "QT/2019/88", "customer": ACME, "title": "Old", "status": "ACCEPTED"}}),
        json!({"entity": "QuotationLine", "id": "line-1", "data": {"quotation": Q2, "amount": 100}}),
        json!({"entity": "QuotationLine", "id": "line-2", "data": {"quotation": Q2, "amount": 50.5}}),
        json!({"entity": "Ticket", "id": "t-9", "data": {"ref_no": "T009", "subject": "Hello"}}),
    ]
}

fn write_sources(w: &W) {
    std::fs::write(w.dir.join("source/q/q1.pdf"), b"%PDF-1.4 old quotation").unwrap();
    std::fs::write(w.dir.join("source/q/a.txt"), b"aaa").unwrap();
    std::fs::write(w.dir.join("source/q/b.txt"), b"bbbb").unwrap();
}

#[test]
fn imported_records_keep_what_they_had_and_then_behave_normally() {
    let w = workspace();
    write_sources(&w);
    let r = w.import(&sample(), Options::default()).unwrap_or_else(|e| panic!("{:?}", e));
    assert_eq!(r.records(), 7);
    assert_eq!((r.created["Quotation"], r.files), (3, 3));
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);

    // ids, timestamps (in UTC, milliseconds kept), version and state as given; no move's `set` ran
    let c = w.call("GET", &format!("Customer/{}", ACME), json!(null)).unwrap();
    assert_eq!((c["created_at"].as_str(), c["updated_at"].as_str(), c["version"].as_i64()), (Some("2025-01-05T02:00:00.250Z"), Some("2025-06-01T00:00:00.000Z"), Some(4)));
    assert_eq!(c["quotations"], 3, "a rollup over imported children");
    let q1 = w.call("GET", &format!("Quotation/{}", Q1), json!(null)).unwrap();
    assert_eq!((q1["number"].as_str(), q1["status"].as_str(), q1["version"].as_i64()), (Some("ACME-2025-Q0041"), Some("ISSUED"), Some(3)));
    assert!(q1["issued_on"].is_null(), "the move's set: did not run");
    assert_eq!(q1["sent_at"], "2025-02-01T01:00:00Z", "datetimes are kept in UTC");
    assert_eq!((q1["pdf"]["name"].as_str(), q1["pdf"]["mime"].as_str(), q1["pdf"]["size"].as_i64()), (Some("Q0041.pdf"), Some("application/pdf"), Some(22)));
    let q2 = w.call("GET", &format!("Quotation/{}", Q2), json!(null)).unwrap();
    assert_eq!((q2["total"].as_f64(), q2["with_tax"].as_f64().map(|v| (v * 100.0).round())), (Some(150.5), Some(16555.0)), "computed fields evaluate");
    assert_eq!(q2["attachments"].as_array().map(|a| a.len()), Some(2));
    assert_eq!((q2["attachments"][1]["name"].as_str(), q2["attachments"][0]["mime"].as_str()), (Some("notes.txt"), Some("text/plain")));

    // a list and a filter find them
    let list = w.call("GET", "Quotation?status=ISSUED", json!(null)).unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 2);

    // files download like any upload
    let fid = q1["pdf"]["id"].as_str().unwrap();
    let (row, bytes) = files::download(&w.app, &root(), fid).unwrap();
    assert_eq!((row.record_id.as_deref(), row.field.as_deref()), (Some(Q1), Some("pdf")));
    assert_eq!(bytes.unwrap(), b"%PDF-1.4 old quotation");

    // one audit entry per record, action `import`
    assert_eq!(w.count("SELECT COUNT(*) FROM _audit WHERE action = 'import'"), 7);
    assert_eq!(w.count("SELECT COUNT(*) FROM _audit"), 7, "no other audit rows");

    // the imported record broke an invariant (issued with no lines): the import did not check it, a write does
    let e = w.call("PATCH", &format!("Quotation/{}", Q1), json!({"status": "ACCEPTED"})).unwrap_err();
    assert_eq!(e.1, "invariant_failed");
    // further moves work from the imported state
    let accepted = w.call("PATCH", &format!("Quotation/{}", Q2), json!({"status": "ACCEPTED"})).unwrap();
    assert_eq!((accepted["status"].as_str(), accepted["version"].as_i64()), (Some("ACCEPTED"), Some(2)));
    assert_eq!(accepted["number"], "ACME-2026-Q0007");

    // the next number carries on after the imported ones, per series
    let series: Vec<(String, i64)> = r.sequences.iter().map(|(_, _, s, n)| (s.clone(), *n)).collect();
    assert_eq!(series, vec![("ACME-2025-Q{seq}".to_string(), 41), ("ACME-2026-Q{seq}".to_string(), 7), ("T{seq}".to_string(), 9)]);
    let draft = w.call("POST", "Quotation", json!({"customer": ACME, "title": "New"})).unwrap();
    assert_eq!(draft["status"], "DRAFT");
    let line = json!({"quotation": draft["id"], "amount": 10});
    w.call("POST", "QuotationLine", line).unwrap();
    let issued = w.call("PATCH", &format!("Quotation/{}", draft["id"].as_str().unwrap()), json!({"status": "ISSUED"})).unwrap();
    assert_eq!(issued["number"], "ACME-2026-Q0008");
    assert_eq!(issued["issued_on"], "2026-11-30");
    assert_eq!(w.call("POST", "Ticket", json!({"subject": "next"})).unwrap()["ref_no"], "T010");
}

#[test]
fn one_bad_line_writes_nothing() {
    let w = workspace();
    write_sources(&w);
    let mut lines = sample();
    lines.push(json!({"entity": "QuotationLine", "id": "line-3", "data": {"quotation": Q2, "amount": "a lot"}}));
    let e = w.import(&lines, Options::default()).unwrap_err();
    assert_eq!(e.len(), 1, "{:?}", e);
    assert!(e[0].starts_with("line 8: QuotationLine.amount"), "{}", e[0]);
    // a problem only found while writing (a file that is not there) also undoes everything
    std::fs::remove_file(w.dir.join("source/q/b.txt")).unwrap();
    let e = w.import(&sample(), Options::default()).unwrap_err();
    assert!(e[0].contains("cannot read file `q/b.txt`"), "{:?}", e);
    for t in ["Customer", "Quotation", "QuotationLine", "Ticket", "_files", "_audit", "_sequences"] {
        assert_eq!(w.count(&format!("SELECT COUNT(*) FROM \"{}\"", t)), 0, "{} is empty", t);
    }
    assert_eq!(w.stored_files(), 0, "bytes already stored are removed again");
}

#[test]
fn names_and_types_are_checked_and_lenient_drops_unknowns() {
    let w = workspace();
    let lines = vec![
        json!({"entity": "Customer", "id": "c1", "data": {"name": "A", "code": "A", "fax": "123", "quotations": 9}}),
        json!({"entity": "Supplier", "id": "s1", "data": {"name": "S"}}),
        json!({"entity": "Quotation", "id": "q1", "data": {"customer": "c1", "title": "T", "status": "LOST"}}),
        json!({"entity": "Customer", "id": "c2", "created_at": "last week", "data": {"name": "B", "code": "B", "email": "not an email"}}),
        json!({"entity": "Customer", "id": "c3", "data": {"name": "C", "code": "C"}}),
        json!({"entity": "Customer", "id": "c3", "data": {"name": "again", "code": "C2"}}),
        json!("not a record"),
    ];
    let e = w.import(&lines, Options::default()).unwrap_err().join("\n");
    for want in ["line 1: unknown field Customer.fax", "line 2: unknown entity `Supplier`", "line 3: Quotation.status", "line 4: `created_at`", "line 4: Customer.email", "line 6: Customer `c3` appears more than once", "line 7: must be a JSON object"] {
        assert!(e.contains(want), "missing {:?} in:\n{}", want, e);
    }
    assert!(!e.contains("quotations"), "a computed value is ignored, not an error:\n{}", e);

    let ok = vec![lines[0].clone(), lines[1].clone(), json!({"entity": "Quotation", "id": "q1", "data": {"customer": "c1", "title": "T", "secret": 1}})];
    let r = w.import(&ok, Options { lenient: true, ..Default::default() }).unwrap();
    assert_eq!(r.records(), 2);
    let warnings = r.warnings.join("\n");
    assert!(warnings.contains("unknown field Customer.fax; dropped") && warnings.contains("Supplier") && warnings.contains("Quotation.secret"), "{}", warnings);
    let c = w.call("GET", "Customer/c1", json!(null)).unwrap();
    assert!(c.get("fax").is_none());
    assert_eq!(w.call("GET", "Quotation/q1", json!(null)).unwrap()["status"], "DRAFT", "no state given: the lifecycle's initial one");
}

#[test]
fn replace_upserts_by_id_and_a_rerun_without_it_fails() {
    let w = workspace();
    write_sources(&w);
    w.import(&sample(), Options::default()).unwrap();
    let e = w.import(&sample(), Options::default()).unwrap_err();
    assert!(e.iter().any(|m| m.contains(&format!("Customer `{}` already exists (use --replace", ACME))), "{:?}", e);

    let mut again = sample();
    again[0]["data"]["name"] = json!("Acme Sdn Bhd");
    again[0]["version"] = json!(5);
    let r = w.import(&again, Options { replace: true, ..Default::default() }).unwrap();
    assert_eq!((r.replaced["Quotation"], r.created.len()), (3, 0));
    let c = w.call("GET", &format!("Customer/{}", ACME), json!(null)).unwrap();
    assert_eq!((c["name"].as_str(), c["version"].as_i64()), (Some("Acme Sdn Bhd"), Some(5)));
    for (t, n) in [("Customer", 1), ("Quotation", 3), ("QuotationLine", 2)] {
        assert_eq!(w.count(&format!("SELECT COUNT(*) FROM \"{}\"", t)), n, "{}", t);
    }
    // the replaced records' old files are let go; the current ones still download
    assert_eq!(w.count("SELECT COUNT(*) FROM _files WHERE detached_at IS NULL"), 3);
    let q1 = w.call("GET", &format!("Quotation/{}", Q1), json!(null)).unwrap();
    assert!(files::download(&w.app, &root(), q1["pdf"]["id"].as_str().unwrap()).is_ok());
    assert!(r.sequences.is_empty(), "series already there are not touched again");
    assert_eq!(w.count("SELECT last FROM _sequences WHERE series = 'ACME-2026-Q{seq}'"), 7);
}

#[test]
fn a_dry_run_reports_and_writes_nothing() {
    let w = workspace();
    write_sources(&w);
    let r = w.import(&sample(), Options { dry_run: true, check_refs: true, ..Default::default() }).unwrap();
    assert_eq!((r.records(), r.files, r.sequences.len()), (7, 3, 3));
    assert!(r.dangling.is_empty(), "{:?}", r.dangling);
    for t in ["Customer", "Quotation", "_files", "_audit", "_sequences"] {
        assert_eq!(w.count(&format!("SELECT COUNT(*) FROM \"{}\"", t)), 0, "{} is empty", t);
    }
    assert_eq!(w.stored_files(), 0);
}

#[test]
fn refs_are_kept_as_given_and_can_be_checked() {
    let w = workspace();
    let lines = vec![json!({"entity": "QuotationLine", "id": "l1", "data": {"quotation": "gone", "amount": 1}})];
    let r = w.import(&lines, Options { check_refs: true, ..Default::default() }).unwrap();
    assert_eq!(r.dangling.len(), 1);
    assert!(r.dangling[0].contains("quotation = `gone` is not the id of any Quotation"), "{}", r.dangling[0]);
    assert_eq!(w.call("GET", "QuotationLine/l1", json!(null)).unwrap()["quotation"], "gone");
}

#[test]
fn records_imported_incomplete_are_refused_on_their_next_write() {
    // import does not check `required` or refs, but every later write checks the whole record
    let w = workspace();
    let lines = vec![
        json!({"entity": "Customer", "id": "c1", "data": {"name": "Acme"}}),
        json!({"entity": "QuotationLine", "id": "l1", "data": {"quotation": "gone", "amount": 1}}),
    ];
    w.import(&lines, Options::default()).unwrap();
    let e = w.call("PATCH", "Customer/c1", json!({"name": "Acme 2"})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "required"), "{}", e.2);
    let e = w.call("PATCH", "QuotationLine/l1", json!({"amount": 2})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "invalid_reference"), "{}", e.2);
    // fixed by the write itself
    assert_eq!(w.call("PATCH", "Customer/c1", json!({"code": "ACME"})).unwrap()["code"], "ACME");
}

#[test]
fn a_number_held_twice_is_refused() {
    let w = workspace();
    let lines = vec![
        json!({"entity": "Ticket", "id": "a", "data": {"ref_no": "T001"}}),
        json!({"entity": "Ticket", "id": "b", "data": {"ref_no": "T001"}}),
    ];
    let e = w.import(&lines, Options::default()).unwrap_err();
    assert!(e[0].contains("must be unique"), "{:?}", e);
    assert_eq!(w.count("SELECT COUNT(*) FROM \"Ticket\""), 0);
}

#[test]
fn a_series_is_never_lowered() {
    let w = workspace();
    w.call("POST", "Ticket", json!({"subject": "x"})).unwrap();
    let body = json!({"series": "T{seq}", "next": 30}).as_object().unwrap().clone();
    keelson_core::numbering::set_next(&w.app.db, &w.app.contract, &root(), "Ticket", "ref_no", &body).unwrap();
    let r = w.import(&[json!({"entity": "Ticket", "id": "old", "data": {"ref_no": "T005"}})], Options::default()).unwrap();
    assert!(r.sequences.is_empty());
    assert_eq!(w.call("POST", "Ticket", json!({"subject": "y"})).unwrap()["ref_no"], "T030");
}

#[test]
fn an_imported_id_with_url_characters_is_found_by_rest_and_mcp() {
    let mut w = workspace();
    // ids kept from the old system may hold `:`, `/`, `?`, `#` or `%`
    let ids = ["cat_adobe_cc:MYR", "a/b", "q?x#1", "100%", "ünï"];
    let lines: Vec<Value> = ids.iter().map(|id| json!({"entity": "Ticket", "id": id, "data": {"subject": id}})).collect();
    w.import(&lines, Options::default()).unwrap_or_else(|e| panic!("{:?}", e));
    for id in ids {
        let enc = keelson_core::path_encode(id);
        // REST, as the UI sends it: one encoded path segment
        let r = w.call("GET", &format!("Ticket/{}", enc), Value::Null).unwrap_or_else(|e| panic!("GET {}: {:?}", enc, e));
        assert_eq!(r["id"], json!(id));
        let r = w.call("PATCH", &format!("Ticket/{}", enc), json!({"subject": "changed"})).unwrap_or_else(|e| panic!("PATCH {}: {:?}", enc, e));
        assert_eq!(r["subject"], json!("changed"));
        // MCP takes the raw id
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "get_record", "arguments": {"entity": "Ticket", "id": id}}});
        let out = keelson_core::mcp::handle(&mut w.app, &root(), &msg).unwrap();
        let text = out["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap_or_else(|_| panic!("MCP get_record {}: {}", id, text));
        assert_eq!(body["id"], json!(id), "{}", text);
    }
    // a plain id and a `+` are taken as typed
    assert_eq!(keelson_core::path_decode("a+b"), "a+b");
    assert_eq!(keelson_core::path_decode("bad%zz%4"), "bad%zz%4");
    assert_eq!(keelson_core::path_decode("cat_adobe_cc%3AMYR"), "cat_adobe_cc:MYR");
}

#[test]
fn replacing_with_the_same_files_stores_nothing_twice() {
    let w = workspace();
    write_sources(&w);
    w.import(&sample(), Options::default()).unwrap();
    let before = w.call("GET", &format!("Quotation/{}", Q2), json!(null)).unwrap();
    let (rows, stored) = (w.count("SELECT COUNT(*) FROM _files"), w.stored_files());
    // the same export again: every file is the one already kept
    w.import(&sample(), Options { replace: true, ..Default::default() }).unwrap();
    assert_eq!((w.count("SELECT COUNT(*) FROM _files"), w.stored_files()), (rows, stored));
    assert_eq!(w.count("SELECT COUNT(*) FROM _files WHERE detached_at IS NOT NULL"), 0);
    let after = w.call("GET", &format!("Quotation/{}", Q2), json!(null)).unwrap();
    assert_eq!(after["attachments"], before["attachments"], "the same file ids");
    let q1 = w.call("GET", &format!("Quotation/{}", Q1), json!(null)).unwrap();
    assert!(files::download(&w.app, &root(), q1["pdf"]["id"].as_str().unwrap()).is_ok());
    // a file whose content changed is stored anew and the old one let go
    std::fs::write(w.dir.join("source/q/a.txt"), b"changed").unwrap();
    w.import(&sample(), Options { replace: true, ..Default::default() }).unwrap();
    assert_eq!(w.count("SELECT COUNT(*) FROM _files"), rows + 1);
    assert_eq!(w.count("SELECT COUNT(*) FROM _files WHERE detached_at IS NOT NULL"), 1);
}

#[test]
fn a_merge_line_sets_only_the_fields_it_gives() {
    let w = workspace();
    write_sources(&w);
    w.import(&sample(), Options::default()).unwrap();
    // worked on since the import: a field the merge line does not name
    w.call("PATCH", &format!("Customer/{}", ACME), json!({"email": "buyer@acme.example"})).unwrap();
    let before = w.call("GET", &format!("Customer/{}", ACME), json!(null)).unwrap();
    keelson_core::set_ctx("topup", "cli");
    let r = w
        .import(&[json!({"entity": "Customer", "id": ACME, "merge": true, "data": {"name": "Acme Sdn Bhd"}}), json!({"entity": "Quotation", "id": Q2, "merge": true, "data": {"status": "ACCEPTED"}})], Options::default())
        .unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::set_ctx("local", "cli");
    assert_eq!((r.merged["Customer"], r.merged["Quotation"], r.created.len(), r.replaced.len()), (1, 1, 0, 0));
    let c = w.call("GET", &format!("Customer/{}", ACME), json!(null)).unwrap();
    assert_eq!((c["name"].as_str(), c["email"].as_str(), c["code"].as_str()), (Some("Acme Sdn Bhd"), Some("buyer@acme.example"), Some("ACME")));
    assert_eq!(c["version"].as_i64(), before["version"].as_i64().map(|v| v + 1));
    assert_eq!(c["created_at"], before["created_at"], "created_at is kept");
    let q2 = w.call("GET", &format!("Quotation/{}", Q2), json!(null)).unwrap();
    assert_eq!((q2["status"].as_str(), q2["number"].as_str(), q2["attachments"].as_array().map(|a| a.len())), (Some("ACCEPTED"), Some("ACME-2026-Q0007"), Some(2)), "{}", q2);
    assert_eq!(w.count("SELECT COUNT(*) FROM _files WHERE detached_at IS NOT NULL"), 0, "files of fields not given are kept");
    let (action, actor): (String, String) =
        w.app.db.query_row("SELECT action, actor FROM _audit WHERE record_id = ?1 ORDER BY rowid DESC LIMIT 1", params![ACME], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((action.as_str(), actor.as_str()), ("import merge: name", "topup"));
}

#[test]
fn a_merge_line_swaps_the_files_of_a_field_it_gives() {
    let w = workspace();
    write_sources(&w);
    w.import(&sample(), Options::default()).unwrap();
    let before = w.call("GET", &format!("Quotation/{}", Q1), json!(null)).unwrap();
    std::fs::write(w.dir.join("source/q/q1-v2.pdf"), b"%PDF-1.4 revised").unwrap();
    w.import(&[json!({"entity": "Quotation", "id": Q1, "merge": true, "data": {"pdf": {"file": "q/q1-v2.pdf", "name": "Q0041-v2.pdf"}}})], Options::default()).unwrap();
    let after = w.call("GET", &format!("Quotation/{}", Q1), json!(null)).unwrap();
    assert_eq!(after["pdf"]["name"].as_str(), Some("Q0041-v2.pdf"));
    assert_ne!(after["pdf"]["id"], before["pdf"]["id"]);
    assert!(files::download(&w.app, &root(), after["pdf"]["id"].as_str().unwrap()).is_ok());
    // only the pdf's old file is let go: the attachments of Q2 and anything else stay
    assert_eq!(w.count("SELECT COUNT(*) FROM _files WHERE detached_at IS NOT NULL"), 1);
    assert_eq!(w.count(&format!("SELECT COUNT(*) FROM _files WHERE detached_at IS NOT NULL AND id = '{}'", before["pdf"]["id"].as_str().unwrap())), 1);
    // null empties a file field and lets its files go
    w.import(&[json!({"entity": "Quotation", "id": Q2, "merge": true, "data": {"attachments": null}})], Options::default()).unwrap();
    let q2 = w.call("GET", &format!("Quotation/{}", Q2), json!(null)).unwrap();
    assert!(q2["attachments"].is_null() || q2["attachments"].as_array().map(|a| a.is_empty()).unwrap_or(false), "{}", q2);
    assert_eq!(w.count("SELECT COUNT(*) FROM _files WHERE detached_at IS NOT NULL"), 3);
    assert_eq!(w.count("SELECT COUNT(*) FROM _files WHERE detached_at IS NULL"), 1, "only Q1's new pdf is still attached");
}

#[test]
fn a_merge_line_is_refused_for_a_missing_record_a_bad_shape_or_a_taken_number() {
    let w = workspace();
    write_sources(&w);
    w.import(&sample(), Options::default()).unwrap();
    let e = w
        .import(
            &[
                json!({"entity": "Customer", "id": "nobody", "merge": true, "data": {"name": "X"}}),
                json!({"entity": "Customer", "id": ACME, "merge": "yes", "data": {}}),
                json!({"entity": "Customer", "merge": true, "data": {"name": "X"}}),
                json!({"entity": "Customer", "id": ACME, "merge": true, "version": 9, "created_at": "2025-01-01T00:00:00Z", "data": {}}),
            ],
            Options::default(),
        )
        .unwrap_err();
    for want in ["line 2: `merge` must be true or false", "line 3: a merge line names the record it changes", "line 4: a merge line keeps the record's `created_at`", "line 4: a merge line keeps the record's `version`"] {
        assert!(e.iter().any(|m| m.contains(want)), "{} in {:?}", want, e);
    }
    let e = w.import(&[json!({"entity": "Customer", "id": "nobody", "merge": true, "data": {"name": "X"}})], Options::default()).unwrap_err();
    assert!(e.iter().any(|m| m.contains("merge: there is no Customer `nobody` to change")), "{:?}", e);
    // a number another record holds is refused, and nothing is written
    let e = w.import(&[json!({"entity": "Quotation", "id": Q3, "merge": true, "data": {"number": "ACME-2026-Q0007"}}), json!({"entity": "Customer", "id": ACME, "merge": true, "data": {"name": "Changed"}})], Options::default()).unwrap_err();
    assert!(e.iter().any(|m| m.contains("must be unique")), "{:?}", e);
    let c = w.call("GET", &format!("Customer/{}", ACME), json!(null)).unwrap();
    assert_eq!(c["name"].as_str(), Some("Acme"));
    // a dry run reports the change and writes nothing
    let r = w.import(&[json!({"entity": "Customer", "id": ACME, "merge": true, "data": {"name": "Dry"}})], Options { dry_run: true, ..Default::default() }).unwrap();
    assert_eq!(r.merged["Customer"], 1);
    assert_eq!(w.call("GET", &format!("Customer/{}", ACME), json!(null)).unwrap()["name"].as_str(), Some("Acme"));
}

#[test]
fn a_merge_line_raises_the_series_of_a_number_it_sets() {
    let w = workspace();
    write_sources(&w);
    w.import(&sample(), Options::default()).unwrap();
    let r = w.import(&[json!({"entity": "Quotation", "id": Q3, "merge": true, "data": {"number": "ACME-2026-Q0012"}})], Options::default()).unwrap();
    assert!(r.sequences.iter().any(|(_, _, s, n)| s == "ACME-2026-Q{seq}" && *n == 12), "{:?}", r.sequences);
    assert_eq!(w.count("SELECT last FROM _sequences WHERE series = 'ACME-2026-Q{seq}'"), 12);
}
