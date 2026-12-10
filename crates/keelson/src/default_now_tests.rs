//! `default: now` on a date-time field and `default: today` on a date field:
//! filled with the moment a record is made (when not given, or given empty),
//! in the workspace time zone, by people, batches and automations alike.
use crate::documents_tests::workspace;
use keelson_core::changes;
use serde_json::{json, Value};

const YAML: &str = r#"
keelson: 1
app: { name: stamp, timezone: "+08:00" }
roles:
  sales: { title: Sales }
  manager: { title: Manager }
entities:
  Movement:
    fields:
      qty: { type: number, required: true }
      posted_at: { type: datetime, default: now }
      posted_on: { type: date, default: today }
      due_on: { type: date }
    access:
      - { roles: [sales], allow: [all] }
"#;

fn check(y: &str) -> String {
    changes::parse_and_check(y).err().unwrap_or_default().join("\n")
}

#[test]
fn a_record_made_now_is_stamped_unless_given_a_time() {
    let mut t = workspace(YAML);
    let sales = t.sales.clone();
    let before = keelson_core::now();
    let (c, m) = t.json(&sales, "POST", "/api/v1/records/Movement", json!({"qty": 1}));
    assert_eq!(c, 201, "{}", m);
    let at = m["posted_at"].as_str().unwrap();
    // the same value a move's `set: now` gives (the workspace time zone where the request carries its clock)
    assert!(at.len() >= 20 && at.get(..4) == before.get(..4), "{} {}", at, before);
    let on = m["posted_on"].as_str().unwrap();
    assert_eq!(on.len(), 10, "{}", on);
    assert_eq!(m["due_on"], Value::Null, "a date without the default stays empty");
    assert!(before.get(..4) == on.get(..4), "{} {}", before, on);
    // given empty: stamped all the same
    let (_, m) = t.json(&sales, "POST", "/api/v1/records/Movement", json!({"qty": 2, "posted_at": "", "posted_on": null}));
    assert!(m["posted_at"].is_string() && m["posted_on"].is_string(), "{}", m);
    // given a time: kept
    let (_, m) = t.json(&sales, "POST", "/api/v1/records/Movement", json!({"qty": 3, "posted_at": "2026-01-02T09:00:00+08:00", "posted_on": "2026-01-02"}));
    assert_eq!((m["posted_at"].as_str().unwrap().get(..10), m["posted_on"].as_str()), (Some("2026-01-02"), Some("2026-01-02")));
    // an update leaves it as it is, even when cleared
    let id = m["id"].as_str().unwrap().to_string();
    let (c, m) = t.json(&sales, "PATCH", &format!("/api/v1/records/Movement/{}", id), json!({"posted_on": null}));
    assert_eq!((c, m["posted_on"].clone()), (200, Value::Null), "{}", m);
    // a batch stamps too
    let (c, r) = t.json(&sales, "POST", "/api/v1/batch", json!({"operations": [{"method": "POST", "path": "/api/v1/records/Movement", "body": {"qty": 4}}]}));
    assert_eq!(c, 200, "{}", r);
    assert!(r["results"][0]["body"]["posted_at"].is_string(), "{}", r);
}

#[test]
fn now_and_today_need_the_right_field_type() {
    assert_eq!(check(YAML), "");
    assert!(check(&YAML.replace("posted_at: { type: datetime, default: now }", "posted_at: { type: date, default: now }")).contains("`default: now` needs `type: datetime`"));
    assert!(check(&YAML.replace("posted_on: { type: date, default: today }", "posted_on: { type: text, default: today }")).contains("`default: today` needs `type: date`"));
}
