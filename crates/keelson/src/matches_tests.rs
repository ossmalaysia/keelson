//! `matches(text, pattern)` in a contract, end to end on a real SQLite database.
use crate::test_support::{open, root};
use keelson_core::{changes, handle};
use serde_json::{json, Value};

// The pattern as people write it in YAML: double-quoted with each backslash
// written twice, and single-quoted (or a block) with one.
const CONTRACT: &str = r#"
entities:
  Company:
    fields:
      name: { type: text, required: true }
      code: { type: text }
    computed:
      malaysian: { type: bool, expr: "matches(lower(name), '\\b(sdn\\.?\\s*bhd|berhad)\\b')" }
      singapore: { type: bool, expr: 'matches(name, ''(?i)\bpte\.?\s*ltd\b'')' }
    invariants:
      - { id: code_shape, expr: "code == '' || matches(code, '^[A-Z]{3}$')", message: "A code is three capital letters" }
"#;

fn post(db: &keelson_core::db::Db, c: &Value, body: Value) -> Result<Value, (u16, String)> {
    handle(db, c, &root(), "POST", "/api/v1/records/Company", &body.to_string()).map(|r| r.1).map_err(|e| (e.0, e.1.to_string()))
}

#[test]
fn a_pattern_in_a_contract_matches_words() {
    let (db, c) = open(CONTRACT);
    let r = post(&db, &c, json!({"name": "Acme Sdn. Bhd."})).unwrap();
    assert_eq!((r["malaysian"].clone(), r["singapore"].clone()), (json!(true), json!(false)));
    let r = post(&db, &c, json!({"name": "Hasdn Bhdx Trading"})).unwrap();
    assert_eq!(r["malaysian"], json!(false), "only whole words count");
    let r = post(&db, &c, json!({"name": "ACME PTE LTD"})).unwrap();
    assert_eq!((r["malaysian"].clone(), r["singapore"].clone()), (json!(false), json!(true)));
    assert!(post(&db, &c, json!({"name": "A", "code": "ABC"})).is_ok());
    assert_eq!(post(&db, &c, json!({"name": "A", "code": "abcd"})).unwrap_err(), (422, "invariant_failed".to_string()));
}

#[test]
fn a_bad_pattern_is_refused_when_the_contract_loads() {
    let bad = |from: &str, to: &str| changes::parse_and_check(&CONTRACT.replacen(from, to, 1)).err().unwrap_or_default().join("\n");
    assert!(bad("'^[A-Z]{3}$'", "'^[A-Z'").contains("pattern is not valid"));
    // one backslash in a double-quoted YAML string is a YAML escape (`\b` a backspace)
    assert!(bad(r"'\\b(sdn", r"'\b(sdn").contains("control character"));
    assert!(bad("matches(code, '^[A-Z]{3}$')", "matches(code)").contains("takes 2 arguments"));
}
