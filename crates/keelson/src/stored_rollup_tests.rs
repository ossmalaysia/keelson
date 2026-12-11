//! Kept totals (`store: true` rollups): a running balance changed by each
//! child write, equal at every step to the same total worked out from the
//! children, with a floor no write may cross.
use crate::test_support::{insert_raw, open, rng, root};
use keelson_core::{changes, handle};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
entities:
  Bin:
    fields:
      code: { type: text, required: true }
    computed:
      kept: { type: number, rollup: { entity: Move, via: bin, op: sum, field: qty, where: "status == 'Posted'", store: true, min: 0, message: "Not enough stock" } }
      walked: { type: number, rollup: { entity: Move, via: bin, op: sum, field: qty, where: "status == 'Posted'" } }
      kept_count: { type: number, rollup: { entity: Move, via: bin, op: count, store: true } }
      walked_count: { type: number, rollup: { entity: Move, via: bin, op: count } }
      low: { type: bool, expr: "kept < 5" }
    invariants:
      - { id: cap, expr: "kept <= 1000", message: "The bin holds at most 1000" }
  Move:
    fields:
      bin: { type: ref, entity: Bin, required: true, part_of: true }
      qty: { type: number, required: true }
      status: { type: enum, values: [Draft, Posted], default: Posted }
"#;

fn req(db: &keelson_core::db::Db, c: &Value, m: &str, path: &str, body: Value) -> Result<Value, (u16, String, String)> {
    handle(db, c, &root(), m, path, &body.to_string()).map(|r| r.1).map_err(|e| (e.0, e.1.to_string(), e.2))
}

fn batch(db: &keelson_core::db::Db, c: &Value, ops: Value) -> (u16, Value) {
    match keelson_core::parts::batch(db, c, &root(), &ops.to_string()) {
        Ok(r) => r,
        Err(e) => (e.0, json!({"error": {"code": e.1, "message": e.2}})),
    }
}

fn bin(db: &keelson_core::db::Db, c: &Value, id: &str) -> Value {
    req(db, c, "GET", &format!("/api/v1/records/Bin/{id}"), json!(null)).unwrap()
}

#[test]
fn the_kept_total_equals_the_walked_total_after_every_kind_of_write() {
    let (db, c) = open(CONTRACT);
    let bins: Vec<String> = (0..3).map(|i| req(&db, &c, "POST", "/api/v1/records/Bin", json!({"code": format!("B{i}")})).unwrap()["id"].as_str().unwrap().to_string()).collect();
    let mut moves: Vec<String> = vec![];
    let mut r = rng(7);
    for step in 0..400 {
        let res = match r.below(4) {
            0 | 1 => req(&db, &c, "POST", "/api/v1/records/Move", json!({"bin": r.pick(&bins), "qty": (r.below(40) as f64) - 10.0 + 0.25, "status": if r.chance(80) { "Posted" } else { "Draft" }})),
            2 if !moves.is_empty() => {
                let id = r.pick(&moves).clone();
                req(&db, &c, "PATCH", &format!("/api/v1/records/Move/{id}"), json!({"bin": r.pick(&bins), "qty": (r.below(30) as f64) - 5.0, "status": if r.chance(50) { "Posted" } else { "Draft" }}))
            }
            3 if !moves.is_empty() => {
                let id = moves.remove(r.below(moves.len()));
                let out = req(&db, &c, "DELETE", &format!("/api/v1/records/Move/{id}"), json!(null));
                if out.is_err() { moves.push(id); }
                out
            }
            _ => continue,
        };
        if let Ok(v) = &res {
            if let Some(id) = v["id"].as_str().filter(|_| v.get("deleted").is_none()) {
                if !moves.iter().any(|m| m == id) { moves.push(id.to_string()); }
            }
        } else if let Err(e) = &res {
            assert_eq!(e.1, "invariant_failed", "step {step}: only the floor or the cap may refuse: {e:?}");
        }
        for b in &bins {
            let v = bin(&db, &c, b);
            assert!((v["kept"].as_f64().unwrap() - v["walked"].as_f64().unwrap()).abs() < 1e-9, "step {step}: {v}");
            assert_eq!(v["kept_count"], v["walked_count"], "step {step}");
            assert!(v["kept"].as_f64().unwrap() >= 0.0, "the floor holds");
        }
    }
}

#[test]
fn the_floor_refuses_a_write_and_keeps_nothing_of_it() {
    let (db, c) = open(CONTRACT);
    let b = req(&db, &c, "POST", "/api/v1/records/Bin", json!({"code": "A"})).unwrap()["id"].as_str().unwrap().to_string();
    req(&db, &c, "POST", "/api/v1/records/Move", json!({"bin": b, "qty": 3})).unwrap();
    let e = req(&db, &c, "POST", "/api/v1/records/Move", json!({"bin": b, "qty": -4})).unwrap_err();
    assert_eq!((e.0, e.1.as_str(), e.2.as_str()), (422, "invariant_failed", "Not enough stock"));
    let v = bin(&db, &c, &b);
    assert_eq!(v["kept"].as_f64(), Some(3.0));
    assert_eq!(v["kept_count"], json!(1), "the refused move was not stored");
    assert_eq!(v["low"], json!(true), "computed fields read the kept total");
    // the parent's own rules see the total as the write would leave it
    let e = req(&db, &c, "POST", "/api/v1/records/Move", json!({"bin": b, "qty": 998})).unwrap_err();
    assert!(e.2.contains("at most 1000"), "{e:?}");
    // a batch that fails part-way keeps none of its totals
    let (status, body) = batch(&db, &c, json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/Move", "body": {"bin": b, "qty": 10}},
        {"method": "POST", "path": "/api/v1/records/Move", "body": {"bin": b, "qty": -20}}
    ]}));
    assert_eq!((status, body["error"]["code"].as_str()), (422, Some("invariant_failed")), "{body}");
    assert_eq!(bin(&db, &c, &b)["kept"].as_f64(), Some(3.0));
    // adding before taking away in one batch is fine
    let (status, body) = batch(&db, &c, json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/Move", "body": {"bin": b, "qty": 10}},
        {"method": "POST", "path": "/api/v1/records/Move", "body": {"bin": b, "qty": -13}}
    ]}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(bin(&db, &c, &b)["kept"].as_f64(), Some(0.0));
}

#[test]
fn totals_are_built_from_stored_children_on_load_and_again_when_the_definition_changes() {
    let (db, c) = open(CONTRACT);
    insert_raw(&db, "Bin", "b1", Some("2026-12-01T00:00:00Z"), Some("2026-12-01T00:00:00Z"), r#"{"code":"B1"}"#);
    insert_raw(&db, "Move", "m1", Some("2026-12-01T00:00:00Z"), Some("2026-12-01T00:00:00Z"), r#"{"bin":"b1","qty":5,"status":"Posted"}"#);
    insert_raw(&db, "Move", "m2", Some("2026-12-01T00:00:00Z"), Some("2026-12-01T00:00:00Z"), r#"{"bin":"b1","qty":7,"status":"Draft"}"#);
    // records loaded around the rules: built again when asked (an import does this)
    keelson_core::stored_rollups::rebuild_over(&db, &c, &["Move"]).unwrap();
    assert_eq!(bin(&db, &c, "b1")["kept"].as_f64(), Some(5.0));
    // the definition changes: the next load builds it again from the children
    let c2 = changes::parse_and_check(&CONTRACT.replace("where: \"status == 'Posted'\", store: true", "store: true")).unwrap();
    keelson_core::ensure_tables(&db, &c2).unwrap();
    assert_eq!(bin(&db, &c2, "b1")["kept"].as_f64(), Some(12.0));
    // an unchanged definition is not built again: a value set aside stays until the definition changes
    db.execute("UPDATE _rollup_values SET value = 42000000 WHERE id = 'b1' AND name = 'kept'", keelson_core::params![]).unwrap();
    keelson_core::ensure_tables(&db, &c2).unwrap();
    assert_eq!(bin(&db, &c2, "b1")["kept"].as_f64(), Some(42.0));
}

#[test]
fn the_contract_check_refuses_what_cannot_be_kept_exactly() {
    let bad = |from: &str, to: &str| changes::parse_and_check(&CONTRACT.replace(from, to)).unwrap_err().join("\n");
    let k = "kept: { type: number, rollup: { entity: Move, via: bin, op: sum, field: qty, where: \"status == 'Posted'\", store: true, min: 0, message: \"Not enough stock\" } }";
    assert!(bad(k, "kept: { type: number, rollup: { entity: Move, via: bin, op: max, field: qty, store: true } }").contains("only `op: sum` and `op: count` can be kept"));
    assert!(bad(k, "kept: { type: number, rollup: { entity: Move, via: bin, op: sum, field: qty, where: \"bin.code == 'A'\", store: true } }").contains("not a stored field of Move"));
    assert!(bad(k, "kept: { type: number, rollup: { entity: Move, via: bin, op: sum, field: qty, where: \"today() > '2026-01-01'\", store: true } }").contains("today()"));
    assert!(bad(k, "kept: { type: number, rollup: { entity: Move, via: bin, op: sum, field: qty, min: 0 } }").contains("only a kept rollup"));
    assert!(bad(k, "kept: { type: number, rollup: { entity: Move, via: bin, op: sum, field: qty, store: yes } }").contains("must be true or false"));
    let with_doubled = CONTRACT.replace("      status: { type: enum, values: [Draft, Posted], default: Posted }\n", "      status: { type: enum, values: [Draft, Posted], default: Posted }\n    computed:\n      doubled: { type: number, expr: \"qty * 2\" }\n");
    let e = changes::parse_and_check(&with_doubled.replace(k, "kept: { type: number, rollup: { entity: Move, via: bin, op: sum, field: doubled, store: true } }")).unwrap_err().join("\n");
    assert!(e.contains("stored number or money field"), "{e}");
}

fn merge(db: &keelson_core::db::Db, c: &Value, ent: &str, keep: &str, body: Value) -> Result<Value, (u16, String, String)> {
    keelson_core::merge::run(db, c, &root(), ent, keep, &body.to_string()).map(|(_, value)| value).map_err(|e| (e.0, e.1.into(), e.2))
}

#[test]
fn creates_review_merge_recalculates_kept_totals_and_removes_deleted_parents() {
    let (db, c) = open(&CONTRACT.replace("  Bin:\n", "  Bin:\n    merge: { roles: [], drop: delete }\n"));
    let make_bin = |code| req(&db, &c, "POST", "/api/v1/records/Bin", json!({"code": code})).unwrap()["id"].as_str().unwrap().to_string();
    let keep = make_bin("KEEP");
    let drop = make_bin("DROP");
    let other = make_bin("OTHER");
    for (bin, qty) in [(&keep, 3), (&drop, 9), (&drop, -4), (&other, 1)] {
        req(&db, &c, "POST", "/api/v1/records/Move", json!({"bin": bin, "qty": qty})).unwrap();
    }
    for id in [&keep, &other] {
        db.execute("UPDATE _rollup_values SET value = 6000000 WHERE id = ?1 AND name = 'kept'", keelson_core::params![id]).unwrap();
    }
    let preview = merge(&db, &c, "Bin", &keep, json!({"drop": drop})).unwrap();
    assert_eq!(bin(&db, &c, &keep)["kept"].as_f64(), Some(6.0), "preview leaves the database alone");
    merge(&db, &c, "Bin", &keep, json!({"drop": drop, "confirm_token": preview["confirm_token"]})).unwrap();
    let kept = bin(&db, &c, &keep);
    let dropped_rows = db.query_row("SELECT count(*) FROM _rollup_values WHERE entity = 'Bin' AND id = ?1", keelson_core::params![drop], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!((kept["kept"].as_f64(), kept["walked"].as_f64(), &kept["kept_count"], dropped_rows),
               (Some(8.0), Some(8.0), &json!(3), 0));
    assert_eq!(bin(&db, &c, &other)["kept"].as_f64(), Some(6.0), "an unrelated parent was left alone");
}

#[test]
fn creates_review_merge_checks_the_final_floor() {
    let (db, mut c) = open(&CONTRACT.replace("  Move:\n", "  Move:\n    merge: { roles: [], drop: delete }\n"));
    let b = req(&db, &c, "POST", "/api/v1/records/Bin", json!({"code": "FLOOR"})).unwrap()["id"].as_str().unwrap().to_string();
    let make_move = |qty| req(&db, &c, "POST", "/api/v1/records/Move", json!({"bin": b, "qty": qty})).unwrap()["id"].as_str().unwrap().to_string();
    let keep = make_move(2);
    let drop = make_move(7);
    let minus = make_move(-4);
    let expected = Some((422, "invariant_failed".into(), "Not enough stock".into()));
    assert_eq!(merge(&db, &c, "Move", &keep, json!({"drop": drop})).err(), expected);
    // A preview made under a lower floor must still be checked on confirmation.
    c["entities"]["Bin"]["computed"]["kept"]["rollup"]["min"] = json!(-3);
    let preview = merge(&db, &c, "Move", &keep, json!({"drop": drop})).unwrap();
    c["entities"]["Bin"]["computed"]["kept"]["rollup"]["min"] = json!(0);
    assert_eq!(merge(&db, &c, "Move", &keep, json!({"drop": drop, "confirm_token": preview["confirm_token"]})).err(), expected);
    assert_eq!(bin(&db, &c, &b)["kept"].as_f64(), Some(5.0));
    for id in [&keep, &drop, &minus] {
        assert!(req(&db, &c, "GET", &format!("/api/v1/records/Move/{id}"), Value::Null).is_ok());
    }
}
