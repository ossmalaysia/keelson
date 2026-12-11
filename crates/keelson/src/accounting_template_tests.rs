//! The accounting template (`templates/accounting`): it passes the contract
//! check, is offered in the gallery, and its ledger holds on a real database:
//! issuing an invoice posts balanced entries, a receipt cannot pay more than
//! is owed, nobody writes the ledger directly, and a closed period takes no
//! more postings.
use crate::test_support::{self, who};
use keelson_core::auth::{Actor, Scope};
use keelson_core::db::Db;
use keelson_core::{handle, template_list, template_text, users};
use serde_json::{json, Value};

type Res = Result<Value, (u16, String, String)>;
fn call(db: &Db, c: &Value, a: &Actor, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, a, method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn post(db: &Db, c: &Value, a: &Actor, ent: &str, body: Value) -> String {
    call(db, c, a, "POST", &format!("records/{}", ent), body).unwrap_or_else(|e| panic!("{} {:?}", ent, e))["id"].as_str().unwrap().to_string()
}
fn get(db: &Db, c: &Value, a: &Actor, ent: &str, id: &str) -> Value {
    call(db, c, a, "GET", &format!("records/{}/{}", ent, id), Value::Null).unwrap()
}
fn patch(db: &Db, c: &Value, a: &Actor, ent: &str, id: &str, body: Value) -> Res {
    call(db, c, a, "PATCH", &format!("records/{}/{}", ent, id), body)
}
fn postings(db: &Db, c: &Value, a: &Actor, q: &str) -> Vec<Value> {
    call(db, c, a, "GET", &format!("records/Posting?{}", q), Value::Null).unwrap()["items"].as_array().unwrap().clone()
}

#[test]
fn the_accounting_template_is_offered_and_its_ledger_balances() {
    let items = template_list()["items"].as_array().unwrap().clone();
    assert!(items.iter().any(|t| t["id"] == "accounting" && t["title"] == "Accounting"), "{:?}", items);
    let (db, c) = test_support::open(&template_text("accounting").unwrap());
    users::ensure(&db).unwrap();
    for n in ["fina", "adam", "cindy"] {
        users::create(&db, n, "a long password 1", Scope::Use).unwrap();
    }
    let fina = who("fina", &["finance_manager"]);
    let adam = who("adam", &["accountant"]);
    let cindy = who("cindy", &["clerk"]);
    // a year opens with its twelve periods
    let fy = post(&db, &c, &fina, "FiscalYear", json!({"code": "FY2026", "starts": "2026-01-01"}));
    patch(&db, &c, &fina, "FiscalYear", &fy, json!({"status": "OPEN"})).unwrap();
    assert_eq!(get(&db, &c, &fina, "FiscalYear", &fy)["period_count"].as_f64(), Some(12.0));
    let nov = call(&db, &c, &fina, "GET", "records/FiscalPeriod?code=2026-11", Value::Null).unwrap()["items"][0]["id"].as_str().unwrap().to_string();
    let acc = |code: &str, name: &str, cat: &str| post(&db, &c, &fina, "Account", json!({"code": code, "name": name, "category": cat}));
    let (bank, ar, sst, sales) = (acc("1010", "Bank", "BANK"), acc("1100", "Trade receivables", "RECEIVABLE"), acc("2200", "SST payable", "TAX_PAYABLE"), acc("4010", "Sales", "SALES"));
    let sv8 = post(&db, &c, &adam, "TaxCode", json!({"code": "SV-8", "description": "Service tax 8%", "usage": "SUPPLY", "tax_type": "SERVICE_TAX", "rate": 8, "account": sst}));
    let cust = post(&db, &c, &cindy, "Customer", json!({"name": "Kedai Maju", "ar_account": ar}));

    // an invoice: 2 x 500 at 8% service tax, issued and posted in one move
    let inv = post(&db, &c, &cindy, "SalesInvoice", json!({"customer": cust, "date": "2026-11-20", "period": nov}));
    post(&db, &c, &cindy, "SalesInvoiceLine", json!({"invoice": inv, "description": "Consulting", "qty": 2, "unit_price": 500, "account": sales, "tax_code": sv8}));
    let issued = patch(&db, &c, &cindy, "SalesInvoice", &inv, json!({"status": "ISSUED"})).unwrap();
    assert_eq!((issued["number"].as_str(), issued["total"].as_f64()), (Some("IV-2026-00001"), Some(1080.0)));
    let ps = postings(&db, &c, &adam, &format!("sales_invoice={}", inv));
    let sum = |k: &str| ps.iter().map(|p| p[k].as_f64().unwrap_or(0.0)).sum::<f64>();
    assert_eq!((ps.len(), sum("debit"), sum("credit")), (3, 1080.0, 1080.0), "{:?}", ps);
    assert_eq!(get(&db, &c, &adam, "Account", &sst)["balance"].as_f64(), Some(80.0));
    // issued means locked
    assert_eq!(patch(&db, &c, &cindy, "SalesInvoice", &inv, json!({"reference": "x"})).unwrap_err().1, "record_locked");

    // the ledger is written only by a document's own posting move
    let direct = call(&db, &c, &cindy, "POST", "records/Posting", json!({"date": "2026-11-20", "period": nov, "account": bank, "category": "BANK", "debit": 5, "net": 5, "source": "SALES", "sales_invoice": inv}));
    assert_eq!(direct.unwrap_err().1, "record_locked");

    // a receipt cannot pay more than the invoice owes
    let rc = post(&db, &c, &cindy, "Receipt", json!({"customer": cust, "date": "2026-11-25", "bank_account": bank, "period": nov}));
    let line = post(&db, &c, &cindy, "ReceiptLine", json!({"receipt": rc, "kind": "INVOICE", "invoice": inv, "amount": 2000}));
    assert_eq!(patch(&db, &c, &cindy, "Receipt", &rc, json!({"status": "POSTED"})).unwrap_err().1, "guard_failed");
    patch(&db, &c, &cindy, "ReceiptLine", &line, json!({"amount": 1080})).unwrap();
    patch(&db, &c, &cindy, "Receipt", &rc, json!({"status": "POSTED"})).unwrap();
    let inv_now = get(&db, &c, &cindy, "SalesInvoice", &inv);
    assert_eq!((inv_now["outstanding"].as_f64(), inv_now["payment_status"].as_str()), (Some(0.0), Some("PAID")));
    assert_eq!(get(&db, &c, &cindy, "Customer", &cust)["balance"].as_f64(), Some(0.0));

    // a closed period takes no more postings
    let nov_rec = get(&db, &c, &fina, "FiscalPeriod", &nov);
    assert_eq!((nov_rec["debit"].as_f64(), nov_rec["credit"].as_f64()), (Some(2160.0), Some(2160.0)));
    assert_eq!(patch(&db, &c, &adam, "FiscalPeriod", &nov, json!({"status": "CLOSED"})).unwrap_err().0, 403);
    patch(&db, &c, &fina, "FiscalPeriod", &nov, json!({"status": "CLOSED"})).unwrap();
    let jv = post(&db, &c, &adam, "JournalEntry", json!({"date": "2026-11-30", "description": "Late accrual", "period": nov}));
    post(&db, &c, &adam, "JournalLine", json!({"entry": jv, "account": bank, "debit": 10}));
    post(&db, &c, &adam, "JournalLine", json!({"entry": jv, "account": sales, "credit": 10}));
    assert_eq!(patch(&db, &c, &adam, "JournalEntry", &jv, json!({"status": "POSTED"})).unwrap_err().1, "guard_failed");
}
