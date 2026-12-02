//! Locked stages (`lock_states`), end to end on a real SQLite database: a
//! record in one of them takes its moves and nothing else, its parts are
//! locked, and `/meta` says so for forms.
use crate::test_support::{self, root, who};
use keelson_core::auth::Actor;
use keelson_core::db::Db;
use keelson_core::{changes, handle};
use serde_json::{json, Value};

pub const CONTRACT: &str = r#"
app: { name: billing, timezone: "+08:00" }
roles:
  clerk: { title: Clerk }
entities:
  Invoice:
    fields:
      number: { type: text, numbering: { pattern: "INV-{seq:3}", on: issue } }
      customer: { type: text, required: true }
      notes: { type: text }
      issued_on: { type: date }
      issued_total: { type: money }
      paid_ref: { type: text }
      status: { type: enum, values: [Draft, Issued, Paid, Void], default: Draft }
    access:
      - { roles: [clerk], allow: [all] }
    computed:
      total: { type: money, rollup: { entity: InvoiceLine, via: invoice, op: sum, field: amount } }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued, Paid, Void]
      terminal: [Paid, Void]
      lock_terminal: true
      lock_states: [Issued]
      transitions:
        - { name: issue, from: [Draft], to: Issued, set: { issued_on: today, issued_total: total } }
        - { name: pay, from: [Issued], to: Paid, inputs: [paid_ref] }
        - { name: void, from: [Draft, Issued], to: Void, roles: [clerk] }
  InvoiceLine:
    fields:
      invoice: { type: ref, entity: Invoice, required: true, part_of: true }
      amount: { type: money, required: true }
    access:
      - { roles: [clerk], allow: [all] }
"#;

type Res = Result<Value, (u16, String, String)>;
fn call_as(db: &Db, c: &Value, a: &Actor, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, a, method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn call(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Res {
    call_as(db, c, &root(), method, path, body)
}
fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

/// An issued invoice with one line of 100.
fn issued(db: &Db, c: &Value) -> (String, String) {
    let inv = id(&call(db, c, "POST", "records/Invoice", json!({"customer": "Acme", "notes": "first"})).unwrap());
    let line = id(&call(db, c, "POST", "records/InvoiceLine", json!({"invoice": inv, "amount": 100})).unwrap());
    let got = call(db, c, "PATCH", &format!("records/Invoice/{}", inv), json!({"status": "Issued"})).unwrap();
    assert_eq!((got["number"].as_str(), got["issued_on"].as_str()), (Some("INV-001"), Some("2026-11-30")), "the move numbers and fills it");
    (inv, line)
}

fn locked(e: (u16, String, String), says: &str) {
    assert_eq!((e.0, e.1.as_str()), (409, "record_locked"), "{}", e.2);
    assert!(e.2.contains(says), "{}", e.2);
}

#[test]
fn an_issued_record_takes_its_moves_and_nothing_else() {
    let (db, c) = test_support::open(CONTRACT);
    let (inv, _) = issued(&db, &c);
    let path = format!("records/Invoice/{}", inv);
    // a header field
    locked(call(&db, &c, "PATCH", &path, json!({"notes": "changed"})).unwrap_err(), "this Invoice is Issued and `notes` can no longer be changed; only its moves can be made (pay, void)");
    // a field together with a move
    locked(call(&db, &c, "PATCH", &path, json!({"status": "Paid", "customer": "Other"})).unwrap_err(), "`customer` can no longer be changed");
    // no change at all is still not a move
    locked(call(&db, &c, "PATCH", &path, json!({})).unwrap_err(), "only its moves can be made");
    // nor a delete
    locked(call(&db, &c, "DELETE", &path, json!({})).unwrap_err(), "this Invoice is Issued");
    // a stage with no move leading there keeps the lifecycle's own answer
    let e = call(&db, &c, "PATCH", &path, json!({"status": "Draft"})).unwrap_err();
    assert_eq!(e.1, "transition_not_allowed", "{}", e.2);
    let got = call(&db, &c, "GET", &path, json!({})).unwrap();
    assert_eq!((got["notes"].as_str(), got["customer"].as_str()), (Some("first"), Some("Acme")), "nothing changed");
    // a form sends every field back: unchanged values with the move are fine,
    // and so is a value the move fills (it is replaced, as for any move)
    let mut form = json!({});
    for k in ["number", "customer", "notes", "issued_on", "issued_total", "paid_ref", "version"] {
        form[k] = got.get(k).cloned().unwrap_or(Value::Null);
    }
    form["status"] = json!("Paid");
    // as a browser sends them: the stored 100.0 as 100, no value as ''
    assert_eq!(got["issued_total"].to_string(), "100.0");
    form["issued_total"] = json!(100);
    form["paid_ref"] = json!("");
    let paid = call(&db, &c, "PATCH", &path, form).unwrap();
    assert_eq!(paid["status"], "Paid");
    // Paid is terminal with lock_terminal: final, not even a move
    locked(call(&db, &c, "PATCH", &path, json!({"status": "Void"})).unwrap_err(), "this Invoice is Paid and can no longer be changed");
}

#[test]
fn a_draft_is_free_and_the_move_into_the_locked_stage_may_change_fields() {
    let (db, c) = test_support::open(CONTRACT);
    let inv = id(&call(&db, &c, "POST", "records/Invoice", json!({"customer": "Acme"})).unwrap());
    let path = format!("records/Invoice/{}", inv);
    call(&db, &c, "PATCH", &path, json!({"notes": "draft notes"})).unwrap();
    // the record is not locked yet when it makes the move, so this save may edit too
    let got = call(&db, &c, "PATCH", &path, json!({"status": "Issued", "notes": "final notes"})).unwrap();
    assert_eq!((got["status"].as_str(), got["notes"].as_str()), (Some("Issued"), Some("final notes")));
    // a move limited to a role is still limited
    let e = call_as(&db, &c, &who("ann", &[]), "PATCH", &path, json!({"status": "Void"})).unwrap_err();
    assert!(e.0 == 404 || e.0 == 403, "{:?}", e);
    let got = call_as(&db, &c, &who("cat", &["clerk"]), "PATCH", &path, json!({"status": "Void"})).unwrap();
    assert_eq!(got["status"], "Void");
}

#[test]
fn the_lines_of_an_issued_record_are_locked() {
    let (db, c) = test_support::open(CONTRACT);
    let (inv, line) = issued(&db, &c);
    let says = "this Invoice is Issued and its InvoiceLine records can no longer be changed";
    locked(call(&db, &c, "POST", "records/InvoiceLine", json!({"invoice": inv, "amount": 5})).unwrap_err(), says);
    locked(call(&db, &c, "PATCH", &format!("records/InvoiceLine/{}", line), json!({"amount": 5})).unwrap_err(), says);
    locked(call(&db, &c, "DELETE", &format!("records/InvoiceLine/{}", line), json!({})).unwrap_err(), says);
    // a line of a draft may still move in or out of it, but not out of the issued one
    let draft = id(&call(&db, &c, "POST", "records/Invoice", json!({"customer": "Beta"})).unwrap());
    locked(call(&db, &c, "PATCH", &format!("records/InvoiceLine/{}", line), json!({"invoice": draft})).unwrap_err(), says);
    let l2 = id(&call(&db, &c, "POST", "records/InvoiceLine", json!({"invoice": draft, "amount": 7})).unwrap());
    locked(call(&db, &c, "PATCH", &format!("records/InvoiceLine/{}", l2), json!({"invoice": inv})).unwrap_err(), says);
}

#[test]
fn meta_tells_a_form_which_stages_are_locked() {
    let (db, c) = test_support::open(CONTRACT);
    let _ = db;
    let mut m = keelson_core::access::contract_for(&c, &who("cat", &["clerk"]));
    keelson_core::approvals::annotate(&c, &who("cat", &["clerk"]), &mut m);
    assert_eq!(m["entities"]["Invoice"]["lifecycle"]["lock_states"], json!(["Issued"]));
    assert_eq!(m["entities"]["Invoice"]["lifecycle"]["lock_terminal"], json!(true));
}

#[test]
fn lock_states_is_checked_in_the_contract() {
    let bad = |from: &str, to: &str| changes::parse_and_check(&CONTRACT.replace(from, to)).unwrap_err().join("\n");
    assert!(bad("lock_states: [Issued]", "lock_states: [Sent]").contains("Invoice.lifecycle.lock_states: `Sent` is not a state of the lifecycle"));
    assert!(bad("lock_states: [Issued]", "lock_states: Issued").contains("lock_states: must be a list of states"));
    assert!(bad("lock_states: [Issued]", "lock_states: [1]").contains("each entry must be a state name"));
    assert!(bad("lock_terminal: true", "lock_terminal: yes please").contains("lock_terminal: must be true or false"));
}

#[test]
fn one_batch_adds_the_lines_and_issues_with_the_totals_frozen() {
    // lines also keep a rule of their own that reads their invoice
    let yaml = CONTRACT.replace(
        "      amount: { type: money, required: true }\n",
        "      amount: { type: money, required: true }\n    invariants:\n      - { id: draft_only, expr: \"invoice.status == 'Draft'\", message: \"Lines can be added only to a draft\" }\n",
    );
    assert_ne!(yaml, CONTRACT);
    let (db, c) = test_support::open(&yaml);
    let batch = |ops: Value| keelson_core::parts::batch(&db, &c, &root(), &json!({ "operations": ops }).to_string()).unwrap();
    // each line's rule holds when the line is written; the invoice moves after them
    let (s, r) = batch(json!([
        {"method": "POST", "path": "/api/v1/records/Invoice", "body": {"customer": "Acme"}, "ref": "inv"},
        {"method": "POST", "path": "/api/v1/records/InvoiceLine", "body": {"invoice": "$inv.id", "amount": 60}},
        {"method": "POST", "path": "/api/v1/records/InvoiceLine", "body": {"invoice": "$inv.id", "amount": 40}},
        {"method": "PATCH", "path": "/api/v1/records/Invoice/$inv.id", "body": {"status": "Issued"}},
    ]));
    assert_eq!(s, 200, "{r}");
    let issued = &r["results"][3]["body"];
    assert_eq!((issued["status"].as_str(), issued["number"].as_str(), issued["issued_total"].as_f64()), (Some("Issued"), Some("INV-001"), Some(100.0)), "{r}");
    // a line after the move, in the same batch, meets the lock at its own operation
    let (s, r) = batch(json!([
        {"method": "POST", "path": "/api/v1/records/Invoice", "body": {"customer": "Beta"}, "ref": "inv"},
        {"method": "POST", "path": "/api/v1/records/InvoiceLine", "body": {"invoice": "$inv.id", "amount": 1}},
        {"method": "PATCH", "path": "/api/v1/records/Invoice/$inv.id", "body": {"status": "Issued"}},
        {"method": "POST", "path": "/api/v1/records/InvoiceLine", "body": {"invoice": "$inv.id", "amount": 2}},
    ]));
    assert_eq!((s, r["error"]["code"].as_str(), r["error"]["operation"].as_i64()), (409, Some("record_locked"), Some(3)), "{r}");
    assert_eq!(call(&db, &c, "GET", "records/Invoice", json!({})).unwrap()["total"], 1, "nothing of the failed batch is kept");
}

#[test]
fn a_move_takes_its_inputs_even_in_a_locked_state() {
    let (db, c) = test_support::open(CONTRACT);
    let (inv, _) = issued(&db, &c);
    let path = format!("records/Invoice/{}", inv);
    // an input alone is not a move
    locked(call(&db, &c, "PATCH", &path, json!({"paid_ref": "TT-1"})).unwrap_err(), "`paid_ref` can no longer be changed");
    // another move does not take it
    locked(call(&db, &c, "PATCH", &path, json!({"status": "Void", "paid_ref": "TT-1"})).unwrap_err(), "`paid_ref` can no longer be changed");
    // other fields still may not ride along with the move
    locked(call(&db, &c, "PATCH", &path, json!({"status": "Paid", "paid_ref": "TT-1", "notes": "x"})).unwrap_err(), "`notes` can no longer be changed");
    // the move with its input
    let got = call(&db, &c, "PATCH", &path, json!({"status": "Paid", "paid_ref": "TT-1"})).unwrap();
    assert_eq!((got["status"].as_str(), got["paid_ref"].as_str()), (Some("Paid"), Some("TT-1")));
}

#[test]
fn inputs_are_checked_in_the_contract() {
    let bad = |t: &str| {
        let y = CONTRACT.replace("{ name: pay, from: [Issued], to: Paid, inputs: [paid_ref] }", t);
        let v: Value = serde_yaml::from_str(&y).unwrap();
        keelson_core::check_locks(&v).join("; ")
    };
    assert!(bad("{ name: pay, from: [Issued], to: Paid, inputs: [nope] }").contains("`nope` is not a field of Invoice"));
    assert!(bad("{ name: pay, from: [Issued], to: Paid, inputs: [status] }").contains("is the lifecycle field"));
    assert!(bad("{ name: pay, from: [Issued], to: Paid, inputs: [number] }").contains("is numbered by the engine"));
    assert!(bad("{ name: pay, from: [Issued], to: Paid, inputs: paid_ref }").contains("must be a list of fields"));
    assert_eq!(bad("{ name: pay, from: [Issued], to: Paid, inputs: [paid_ref] }"), "");
}
