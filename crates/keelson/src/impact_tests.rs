//! A change's impact on existing data (changes.rs): only what the change brings
//! in, or makes worse, is its impact; what is already true on the live contract
//! is folded into `already_true`. The invariant dry run works a record out as a
//! save does (rollups fresh, never a stored copy), and its lines are withheld
//! from anyone who may not read all data, in both lists.
use crate::test_support::*;
use keelson_core::{changes, route, App};
use keelson_core::auth::{Actor, Scope};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { name: Impact }
entities:
  Payment:
    label: number
    fields:
      number: { type: text }
      amount: { type: money, required: true }
    computed:
      allocated: { type: money, rollup: { entity: Allocation, via: payment, op: sum, field: amount } }
    invariants:
      - { id: within_amount, expr: "coalesce(allocated, 0) <= amount", message: "The allocations add up to more than the payment" }
  Allocation:
    fields:
      payment: { type: ref, entity: Payment, required: true }
      amount: { type: money, required: true }
  Line:
    fields:
      status: { type: enum, values: [DRAFT, ISSUED], default: DRAFT }
      qty: { type: number }
    invariants:
      - { id: draft_only, expr: "status == 'DRAFT'", message: "Lines can only be changed while a draft" }
"#;

fn texts(rep: &Value, key: &str) -> Vec<String> {
    rep[key].as_array().unwrap_or(&vec![]).iter().map(|l| l.as_str().unwrap().to_string()).collect()
}

/// p1: allocations within it, and no stored copy of `allocated` (as a record
/// imported before the rollup existed); p2: a stale stored copy far above its
/// amount, but its real allocations fit; p3: allocated over its amount.
/// Lines: two issued (locked by the rule), one draft.
fn fixture() -> (keelson_core::db::Db, Value) {
    let (db, c) = open(CONTRACT);
    let at = Some("2026-01-01T00:00:00.000Z");
    insert_raw(&db, "Payment", "p1", at, at, &json!({"number": "P1", "amount": 100}).to_string());
    insert_raw(&db, "Payment", "p2", at, at, &json!({"number": "P2", "amount": 50, "allocated": 999}).to_string());
    insert_raw(&db, "Payment", "p3", at, at, &json!({"number": "P3", "amount": 10}).to_string());
    for (id, p, amount) in [("a1", "p1", 60), ("a2", "p2", 50), ("a3", "p3", 25)] {
        insert_raw(&db, "Allocation", id, at, at, &json!({"payment": p, "amount": amount}).to_string());
    }
    for (id, status) in [("l1", "ISSUED"), ("l2", "ISSUED"), ("l3", "DRAFT")] {
        insert_raw(&db, "Line", id, at, at, &json!({"status": status, "qty": 1}).to_string());
    }
    (db, c)
}

#[test]
fn impact_dry_run_works_rollups_out_fresh_as_a_save_does() {
    let (db, old) = fixture();
    // against an empty live contract, everything the dry run finds is new
    let rep = changes::report(&db, &Value::Null, &old);
    let all = texts(&rep, "impact").join("\n");
    // only p3 breaks it: p1 has no stored copy (no "unknown field"), p2's stale copy is not read
    assert!(all.contains("1 of 3 existing Payment records do not satisfy \"The allocations add up to more than the payment\""), "{all}");
    assert!(!all.contains("could not be checked"), "{all}");
    assert!(all.contains("2 of 3 existing Line records do not satisfy \"Lines can only be changed while a draft\""), "{all}");
}

#[test]
fn impact_folds_what_is_already_true_on_the_live_contract() {
    let (db, old) = fixture();
    // a display-only change: nothing it brings in
    let new = changes::parse_and_check(&CONTRACT.replace("    label: number\n", "    label: number\n    list: [number, amount]\n")).unwrap();
    let rep = changes::report(&db, &old, &new);
    assert_eq!(texts(&rep, "impact"), Vec::<String>::new(), "{rep}");
    let already = texts(&rep, "already_true").join("\n");
    assert!(already.contains("1 of 3 existing Payment records"), "{already}");
    assert!(already.contains("2 of 3 existing Line records"), "{already}");
}

#[test]
fn impact_shows_a_new_rule_and_a_worse_one_prominently() {
    let (db, old) = fixture();
    // a new rule, and the lock rule now also refusing drafts: 3 lines instead of 2
    let new = changes::parse_and_check(&CONTRACT
        .replace("expr: \"status == 'DRAFT'\"", "expr: \"status == 'NONE'\"")
        .replace("      - { id: within_amount,", "      - { id: has_number, expr: \"number == 'P1'\", message: \"Numbered P1\" }\n      - { id: within_amount,"))
    .unwrap();
    let rep = changes::report(&db, &old, &new);
    let impact = texts(&rep, "impact").join("\n");
    assert!(impact.contains("2 of 3 existing Payment records do not satisfy \"Numbered P1\""), "{impact}");
    assert!(impact.contains("3 of 3 existing Line records do not satisfy \"Lines can only be changed while a draft\" (was 2 on the live contract); they stay"), "{impact}");
    let already = texts(&rep, "already_true").join("\n");
    assert!(already.contains("1 of 3 existing Payment records"), "{already}");
    assert!(!already.contains("Line"), "{already}");
}

#[test]
fn impact_dry_run_lines_are_withheld_in_both_lists() {
    let (db, old) = fixture();
    let new = changes::parse_and_check(&CONTRACT.replace("expr: \"status == 'DRAFT'\"", "expr: \"status == 'NONE'\"")).unwrap();
    let rep = changes::report(&db, &old, &new);
    assert!(!texts(&rep, "impact").is_empty() && !texts(&rep, "already_true").is_empty());
    let theirs = changes::report_for(rep.clone(), false);
    let shown = format!("{} {}", theirs["impact"], theirs["already_true"]);
    assert!(!shown.contains("existing"), "{shown}");
    assert_eq!(texts(&theirs, "impact"), vec!["Existing records were checked against the new rules; the results are shown to admins only".to_string()]);
    let full = changes::report_for(rep.clone(), true);
    assert_eq!(full["impact"], rep["impact"]);
    assert_eq!(full["already_true"], rep["already_true"]);
}

#[test]
fn change_reports_keep_invariant_impact_private_through_rebase() {
    keelson_core::cases::set_scratch(crate::scratch_db);
    let (db, contract) = fixture();
    changes::ensure(&db).unwrap();
    changes::record_version(&db, CONTRACT, "root", None, "first").unwrap();
    let mut app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    let builder = Actor { scope: Scope::Build, ..who("builder", &[]) };
    let mut proposals = Vec::new();
    for expr in ["qty == 2", "qty == 1"] {
        let yaml = CONTRACT.replace("status == 'DRAFT'", expr);
        let body = json!({"contract": yaml}).to_string();
        let (_, validated) = route(&mut app, &builder, "POST", "/api/v1/changes/validate", &body).unwrap();
        let (status, change) = route(&mut app, &builder, "POST", "/api/v1/changes", &body).unwrap();
        assert_eq!(status, 201);
        assert_eq!(change["report"], validated);
        proposals.push(change);
    }
    assert_eq!(proposals[0]["report"].to_string(), proposals[1]["report"].to_string());
    assert_eq!(texts(&proposals[0]["report"], "impact"), [
        "Existing records were checked against the new rules; the results are shown to admins only",
    ]);

    for (version, failures) in [(1, "3 of 3"), (2, "4 of 4")] {
        if version == 2 {
            insert_raw(&app.db, "Line", "l4", None, None, &json!({"status": "DRAFT", "qty": 1}).to_string());
            let live = CONTRACT.replace("name: Impact", "name: Impact revised");
            changes::record_version(&app.db, &live, "root", None, "rename").unwrap();
            app.contract = changes::parse_and_check(&live).unwrap();
            for proposal in &proposals {
                let id = proposal["id"].as_str().unwrap();
                let prepared = changes::prepare_rebase(&app.db, id).unwrap().unwrap();
                assert!(changes::commit_rebase(&app.db, prepared).unwrap());
            }
        }
        let mut restricted = Vec::new();
        for (index, proposal) in proposals.iter().enumerate() {
            let id = proposal["id"].as_str().unwrap();
            let path = format!("/api/v1/changes/{id}?contract=0");
            let (_, reviewed) = route(&mut app, &root(), "GET", &path, "").unwrap();
            assert_eq!(reviewed["base_version"], version);
            let impact = reviewed["report"]["impact"].to_string();
            assert_eq!(impact.contains(&format!("{failures} existing Line records")), index == 0, "{impact}");
            assert!(reviewed["report"]["already_true"].to_string().contains("1 of 3 existing Payment records"));
            let (_, shown) = route(&mut app, &builder, "GET", &path, "").unwrap();
            restricted.push(shown["report"].to_string());
        }
        assert_eq!(restricted[0], restricted[1]);
    }
}

#[test]
fn impact_of_a_change_waiting_from_before_is_worked_out_again_once() {
    let (db, old) = fixture();
    changes::ensure(&db).unwrap();
    changes::record_version(&db, CONTRACT, "root", None, "first").unwrap();
    let yaml = CONTRACT.replace("    label: number\n", "    label: number\n    list: [number, amount]\n");
    let chg = changes::propose(&db, &old, &yaml, "list columns", "root", "mcp").unwrap();
    let id = chg["id"].as_str().unwrap().to_string();
    // as stored before this change: everything in impact, no already_true, a contract-test line
    let stale = json!({"class": "additive", "changes": chg["report"]["changes"], "impact": ["1 of 1 contract tests fail on the proposed contract: t", "2 of 3 existing Line records do not satisfy \"Lines can only be changed while a draft\"; they stay as they are but cannot be saved until fixed"], "data_loss": false});
    db.execute("UPDATE _changes SET report = ?1 WHERE id = ?2", keelson_core::params![stale.to_string(), id]).unwrap();
    let light = changes::list(&db, 25, 0, false).unwrap();
    assert!(light["items"][0].get("report").is_none());
    let got = changes::get_with_contract(&db, &id, false).unwrap();
    assert_eq!(texts(&got["report"], "impact"), vec!["1 of 1 contract tests fail on the proposed contract: t".to_string()], "{}", got["report"]);
    assert!(texts(&got["report"], "already_true").join("\n").contains("2 of 3 existing Line records"));
    let listed = changes::list(&db, 25, 0, true).unwrap();
    assert_eq!(listed["items"][0]["report"], got["report"]);
    assert_eq!(changes::get(&db, &id).unwrap()["report"], got["report"]);
}
