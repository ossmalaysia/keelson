use crate::test_support::{open, root, who};
use keelson_core::auth::{Actor, Scope};
use keelson_core::db::Db;
use keelson_core::{cases, changes, params, route, ApiErr, App};
use serde_json::{json, Value};

const CONTRACT: &str = r#"app: { name: Rebase }
entities:
  Quotation:
    fields:
      name: { type: text }
      amount: { type: number, default: 1 }
      tax: { type: number }
    computed:
      total: { type: number, expr: "amount + 1" }
  Customer:
    fields:
      name: { type: text }
      region: { type: text }
  Product:
    fields:
      name: { type: text }
"#;

struct Fixture {
    app: App,
    dir: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let (db, contract) = open(CONTRACT);
        Self::with_db(db, contract)
    }

    fn with_db(db: Db, contract: Value) -> Self {
        cases::set_scratch(crate::scratch_db);
        changes::ensure(&db).unwrap();
        keelson_core::users::ensure(&db).unwrap();
        keelson_core::users::create(&db, "root", "test password", Scope::Owner).unwrap();
        changes::record_version(&db, CONTRACT, "root", None, "first").unwrap();
        let dir = std::env::temp_dir().join(format!("keelson-rebase-{}", keelson_core::new_id()));
        std::fs::create_dir(&dir).unwrap();
        let contract_path = dir.join("contract.yaml").to_string_lossy().into_owned();
        std::fs::write(&contract_path, CONTRACT).unwrap();
        Self {
            app: App {
                db,
                contract,
                contract_path,
                throttle: Default::default(),
                files: None,
            },
            dir,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn builder() -> Actor {
    Actor {
        scope: Scope::Build,
        ..who("builder", &[])
    }
}

fn id(change: &Value) -> &str {
    change["id"].as_str().unwrap()
}

fn send(
    app: &mut App,
    actor: &Actor,
    method: &str,
    path: &str,
    body: &str,
) -> Result<Value, ApiErr> {
    route(app, actor, method, &format!("/api/v1/{path}"), body).map(|(_, value)| value)
}

fn propose(app: &mut App, yaml: &str, cases: Option<&[Value]>) -> Value {
    let mut body = json!({"contract": yaml, "summary": "Update the terms"});
    if let Some(cases) = cases {
        body["cases"] = json!(cases);
    }
    send(app, &builder(), "POST", "changes", &body.to_string()).unwrap()
}

fn approve(app: &mut App, change: &Value, body: &str) -> Result<Value, ApiErr> {
    send(
        app,
        &root(),
        "POST",
        &format!("changes/{}/approve", id(change)),
        body,
    )
}

fn get(app: &mut App, change: &Value) -> Value {
    send(
        app,
        &builder(),
        "GET",
        &format!("changes/{}", id(change)),
        "",
    )
    .unwrap()
}

fn prepare(db: &Db, change: &Value) -> changes::Prepared {
    changes::prepare_rebase(db, id(change)).unwrap().unwrap()
}

fn update(app: &mut App, change: &Value) -> Value {
    let prepared = prepare(&app.db, change);
    assert!(changes::commit_rebase(&app.db, prepared).unwrap());
    get(app, change)
}

fn left() -> String {
    CONTRACT.replace("default: 1", "default: 7")
}

fn right() -> String {
    CONTRACT.replace(
        "region: { type: text }",
        "region: { type: text, required: true }",
    )
}

fn case(name: &str, amount: i64) -> Value {
    json!({"name": name, "when": {"create": {"entity": "Quotation", "data": {"name": "Example", "amount": amount}}},
        "expect": {"Quotation": {"amount": amount}}})
}

fn save(app: &mut App, case: Value) {
    let path = format!("tests/{}", case["name"].as_str().unwrap());
    send(
        app,
        &root(),
        "PUT",
        &path,
        &json!({"case": case}).to_string(),
    )
    .unwrap();
}

fn codes(e: ApiErr) -> (u16, &'static str) {
    (e.0, e.1)
}

fn notice(db: &Db, change: &Value) -> Vec<(String, String, String)> {
    let mut st = db
        .prepare("SELECT title, body, url FROM _notifications WHERE id = ?1")
        .unwrap();
    st.query_map(params![format!("{}-stale-root", id(change))], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn audit(db: &Db, change: &Value) -> Vec<(String, String, String)> {
    let mut st = db
        .prepare(
            "SELECT action, actor, surface FROM _audit WHERE record_id = ?1 AND surface = 'rebase'",
        )
        .unwrap();
    st.query_map(params![id(change)], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn separate_changes(app: &mut App) {
    save(app, case("kept", 2));
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    let v1 = b["base_version"].as_i64().unwrap();
    approve(app, &a, "").unwrap();
    let v2 = changes::current_version(&app.db);
    for path in ["changes", "changes?report=1"] {
        let page = send(app, &builder(), "GET", path, "").unwrap();
        assert_eq!(page["items"][0]["id"], b["id"]);
        assert_eq!(page["items"][0]["updating"], true);
        assert!(page["items"][0].get("contract").is_none());
    }
    assert_eq!(get(app, &b)["updating"], true);
    assert_eq!(
        codes(approve(app, &b, "").unwrap_err()),
        (409, "change_updating")
    );
    assert_eq!(get(app, &b)["status"], "proposed");
    assert!(audit(&app.db, &b).is_empty());

    let kept_clock = keelson_engine::clock().unwrap();
    let kept_ctx = keelson_core::ctx();
    let prepared = prepare(&app.db, &b);
    assert!(changes::commit_rebase(&app.db, prepared).unwrap());
    assert_eq!(keelson_engine::clock().unwrap().now_ms, kept_clock.now_ms);
    assert_eq!(keelson_core::ctx(), kept_ctx);
    let b2 = get(app, &b);
    assert_eq!(b2["base_version"], v2);
    assert!(b2.get("updating").is_none());
    assert!(b2["cases"].is_null());
    assert_eq!(b2["report"]["rebased"], json!({"from": v1, "to": v2}));
    assert_eq!(b2["report"]["tests"]["passed"], 1);
    assert_eq!(b2["report"]["tests"]["results"][0]["name"], "kept");
    assert_eq!(
        audit(&app.db, &b),
        [(
            format!("rebase v{v1} -> v{v2}"),
            "keelson".into(),
            "rebase".into()
        )]
    );
    approve(app, &b, &json!({"base_version": v2}).to_string()).unwrap();
    assert_eq!(
        app.contract["entities"]["Quotation"]["fields"]["amount"]["default"],
        7
    );
    assert_eq!(
        app.contract["entities"]["Customer"]["fields"]["region"]["required"],
        true
    );
}

#[test]
fn rebase_separate_changes_and_run_live_tests() {
    separate_changes(&mut Fixture::new().app);
}

#[test]
fn rebase_markdown_and_calendar_onto_computed_sort_and_clock_defaults() {
    let app = &mut Fixture::new().app;
    let live = CONTRACT
        .replace("  Quotation:\n", "  Quotation:\n    sort: -total\n")
        .replace("      tax: { type: number }", concat!(
            "      tax: { type: number }\n",
            "      issued: { type: date, default: today }\n",
            "      opened: { type: datetime, default: now }",
        ));
    let waiting = format!(r#"{}
roles:
  reader: {{title: Reader}}
  editor: {{title: Editor}}
views:
  quotations:
    on: Quotation
    layout: calendar
    calendar: {{date: scheduled, label: [notes, name]}}
"#, CONTRACT.replace("      amount:", concat!(
        "      scheduled: { type: date }\n",
        "      notes: { type: text, format: markdown, read: [editor] }\n",
        "      amount:",
    )));
    let a = propose(app, &live, None);
    let b = propose(app, &waiting, None);
    approve(app, &a, "").unwrap();
    let updated = update(app, &b);
    assert_eq!(updated["status"], "proposed", "{updated}");
    assert!(updated["report"]["changes"].as_array().unwrap().iter().any(|line|
        line["text"] == "Role reader gets the calendar with restricted colour or label fields omitted for view quotations"
    ), "{updated}");
    approve(app, &b, &json!({"base_version": updated["base_version"]}).to_string()).unwrap();
    assert_eq!(app.contract["views"]["quotations"]["layout"], "calendar");
    let quotation = &app.contract["entities"]["Quotation"];
    assert_eq!(quotation["sort"], "-total");
    assert_eq!(quotation["fields"]["issued"]["default"], "today");
    assert_eq!(quotation["fields"]["opened"]["default"], "now");
    assert_eq!(quotation["fields"]["notes"]["format"], "markdown");
}

#[test]
fn rebase_postgres_guard_and_write() {
    if let Some((db, c)) = crate::test_support::pg(CONTRACT) {
        let mut f = Fixture::with_db(db, c);
        separate_changes(&mut f.app);
        overlap(&mut f.app);
    }
}

fn overlap(app: &mut App) {
    let yaml = changes::current_yaml(&app.db).unwrap();
    let previous = if yaml.contains("default: 7") {
        "default: 7"
    } else {
        "default: 1"
    };
    let a = propose(app, &yaml.replace(previous, "default: 8"), None);
    let b = propose(app, &yaml.replace(previous, "default: 9"), None);
    approve(app, &a, "").unwrap();
    let first = prepare(&app.db, &b);
    let second = prepare(&app.db, &b);
    assert!(changes::commit_rebase(&app.db, first).unwrap());
    assert!(!changes::commit_rebase(&app.db, second).unwrap());
    let stale = get(app, &b);
    assert_eq!(stale["status"], "stale");
    assert!(stale["decided_at"].is_string());
    assert_eq!(stale["note"], "both change Quotation");
    assert!(stale.get("updating").is_none());
    assert_eq!(
        audit(&app.db, &b),
        [(
            "stale: both change Quotation".into(),
            "keelson".into(),
            "rebase".into()
        )]
    );
    assert_eq!(
        notice(&app.db, &b),
        [(
            "Contract change could not be updated".into(),
            "Update the terms: both change Quotation. Ask for it to be proposed again.".into(),
            "#/Changes".into()
        )]
    );
}

#[test]
fn rebase_overlap_notifies_admin_once() {
    overlap(&mut Fixture::new().app);
}

#[test]
fn rebase_invalid_contract_has_a_reason() {
    let app = &mut Fixture::new().app;
    let a = propose(
        app,
        &CONTRACT.replace("      tax: { type: number }\n", ""),
        None,
    );
    let b = propose(app, &CONTRACT.replace("amount + 1", "amount + tax"), None);
    approve(app, &a, "").unwrap();
    let stale = update(app, &b);
    assert_eq!(stale["status"], "stale");
    let note = stale["note"].as_str().unwrap();
    assert!(
        note.contains("merged contract is invalid")
            && note.contains("`tax` is not a field of Quotation"),
        "{note}"
    );
}

#[test]
fn rebase_keeps_tests_added_by_both_changes() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), Some(&[case("a", 1)]));
    let b = propose(app, &right(), Some(&[case("b", 2)]));
    approve(app, &a, "").unwrap();
    let b2 = update(app, &b);
    assert_eq!(b2["cases"], json!([case("a", 1), case("b", 2)]));
    assert_eq!(b2["report"]["tests"]["passed"], 2);
    assert!(b2["report"].get("tests_removed").is_none());
    approve(
        app,
        &b2,
        &json!({"base_version": b2["base_version"]}).to_string(),
    )
    .unwrap();
    assert_eq!(
        changes::current_cases(&app.db),
        [case("a", 1), case("b", 2)]
    );
}

#[test]
fn rebase_test_edits_and_removals_conflict_by_name() {
    for proposed in [vec![case("terms", 3)], vec![]] {
        let app = &mut Fixture::new().app;
        save(app, case("terms", 1));
        let a = propose(app, CONTRACT, Some(&[case("terms", 2)]));
        let b = propose(app, CONTRACT, Some(&proposed));
        approve(app, &a, "").unwrap();
        let stale = update(app, &b);
        assert_eq!(stale["status"], "stale");
        assert_eq!(stale["note"], "both change the contract test \"terms\"");
    }
}

#[test]
fn rebase_commit_rechecks_the_live_version_and_its_cases() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    approve(app, &a, "").unwrap();
    let old = prepare(&app.db, &b);
    let c = propose(
        app,
        &left().replace("  Product:", "  Product:\n    title: Products"),
        None,
    );
    approve(app, &c, "").unwrap();
    assert!(!changes::commit_rebase(&app.db, old).unwrap());
    let b1 = get(app, &b);
    assert_eq!(b1["contract"], b["contract"]);
    assert_eq!(b1["base_version"], b["base_version"]);
    assert_eq!(b1["report"], b["report"]);
    assert!(audit(&app.db, &b).is_empty());

    let old = prepare(&app.db, &b);
    save(app, case("added after prepare", 1));
    assert!(!changes::commit_rebase(&app.db, old).unwrap());
    assert_eq!(get(app, &b), b1);
    let b2 = update(app, &b);
    assert_eq!(b2["base_version"], changes::current_version(&app.db));
    assert_eq!(
        b2["report"]["rebased"],
        json!({"from": b["base_version"], "to": c["base_version"].as_i64().unwrap() + 1})
    );
    assert_eq!(
        b2["report"]["tests"]["results"][0]["name"],
        "added after prepare"
    );
}

#[test]
fn rebase_commit_cannot_change_a_rejected_proposal() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    approve(app, &a, "").unwrap();
    let old = prepare(&app.db, &b);
    let rejected = send(
        app,
        &root(),
        "POST",
        &format!("changes/{}/reject", id(&b)),
        r#"{"note":"Stop"}"#,
    )
    .unwrap();
    assert!(!changes::commit_rebase(&app.db, old).unwrap());
    assert_eq!(get(app, &b), rejected);
}

#[test]
fn rebase_test_failure_stays_in_the_report() {
    let app = &mut Fixture::new().app;
    let mut kept = case("the old default", 1);
    kept["when"]["create"]["data"] = json!({"name": "Example"});
    save(app, kept);
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    assert_eq!(b["report"]["tests"]["passed"], 1);
    approve(app, &a, "").unwrap();
    let b2 = update(app, &b);
    assert_eq!(b2["status"], "proposed");
    assert_eq!(b2["report"]["tests"]["failed"], 1);
    assert_eq!(
        b2["report"]["tests"]["results"][0]["name"],
        "the old default"
    );
    approve(
        app,
        &b2,
        &json!({"base_version": b2["base_version"]}).to_string(),
    )
    .unwrap();
}

#[test]
fn rebase_after_rollback_and_keep_the_first_report_base() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    approve(app, &a, "").unwrap();
    let b2 = update(app, &b);
    let versions = send(
        app,
        &root(),
        "POST",
        &format!("versions/{}/rollback", b["base_version"]),
        "",
    )
    .unwrap();
    assert_eq!(get(app, &b2)["updating"], true);
    let b3 = update(app, &b2);
    assert_eq!(
        b3["report"]["rebased"],
        json!({"from": b["base_version"], "to": versions["current"]})
    );
    assert_eq!(b3["contract"], right());

    let mut old = b3["report"].clone();
    old.as_object_mut().unwrap().remove("already_true");
    app.db
        .execute(
            "UPDATE _changes SET report = ?1 WHERE id = ?2",
            params![old.to_string(), id(&b)],
        )
        .unwrap();
    let refreshed = get(app, &b);
    assert_eq!(refreshed["report"]["rebased"], b3["report"]["rebased"]);
    assert!(refreshed["report"]["already_true"].is_array());
}

#[test]
fn rebase_approval_requires_the_updated_reports_base_version() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    approve(app, &a, "").unwrap();
    let rebased = update(app, &b);
    assert!(rebased["report"]["rebased"].is_object());
    let versions = changes::versions(&app.db);
    let live = app.contract.clone();
    let yaml = std::fs::read_to_string(&app.contract_path).unwrap();

    for body in ["{}", "", "null"] {
        let err = approve(app, &rebased, body).unwrap_err();
        assert_eq!((err.0, err.1), (409, "change_updated"), "{body:?}");
        assert!(
            err.2.contains("Reload")
                && err.2.contains("read its report again")
                && err.2.contains("base_version")
        );
        assert_eq!(get(app, &rebased), rebased);
        assert_eq!(changes::versions(&app.db), versions);
        assert_eq!(app.contract, live);
        assert_eq!(std::fs::read_to_string(&app.contract_path).unwrap(), yaml);
    }

    let body = json!({"base_version": rebased["base_version"]}).to_string();
    let applied = approve(app, &rebased, &body).unwrap();
    assert_eq!(applied["status"], "applied");
    assert_eq!(
        app.contract["entities"]["Customer"]["fields"]["region"]["required"],
        true
    );
}

#[test]
fn rebase_approval_accepts_an_empty_object_for_a_never_rebased_proposal() {
    let app = &mut Fixture::new().app;
    let change = propose(app, &left(), None);
    assert!(change["report"].get("rebased").is_none());
    let applied = approve(app, &change, "{}").unwrap();
    assert_eq!(applied["status"], "applied");
    assert_eq!(
        app.contract["entities"]["Quotation"]["fields"]["amount"]["default"],
        7
    );
}

#[test]
fn rebase_approval_checks_the_seen_version_and_owner() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    approve(app, &a, "").unwrap();
    let old = json!({"base_version": b["base_version"]}).to_string();
    assert_eq!(
        codes(approve(app, &b, r#"{"base_version":0}"#).unwrap_err()),
        (409, "change_updated")
    );
    assert_eq!(
        codes(approve(app, &b, &old).unwrap_err()),
        (409, "change_updating")
    );
    let b2 = update(app, &b);
    let e = approve(app, &b, &old).unwrap_err();
    assert!(e.2.contains(&format!("version {}", b2["base_version"])));
    assert_eq!(codes(e), (409, "change_updated"));
    for bad in [
        r#"{"base_version":"2"}"#,
        r#"{"base_version":null}"#,
        r#"{"base_version":true}"#,
    ] {
        assert_eq!(
            codes(approve(app, &b, bad).unwrap_err()),
            (422, "invalid_base_version")
        );
    }
    let path = format!("changes/{}/approve", id(&b));
    assert_eq!(
        send(app, &builder(), "POST", &path, &old).unwrap_err().0,
        403
    );
    let key = Actor {
        key: true,
        ..builder()
    };
    assert_eq!(send(app, &key, "POST", &path, &old).unwrap_err().0, 403);
    approve(
        app,
        &b,
        &json!({"base_version": b2["base_version"]}).to_string(),
    )
    .unwrap();
    assert_eq!(
        codes(approve(app, &b, &old).unwrap_err()),
        (409, "not_pending")
    );
}

#[test]
fn rebase_already_live_is_stale_without_a_notification() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &format!("{}# same change\n", left()), None);
    approve(app, &a, "").unwrap();
    let stale = update(app, &b);
    assert_eq!(stale["status"], "stale");
    assert_eq!(
        stale["note"],
        "everything in this change is already in the live contract"
    );
    assert!(notice(&app.db, &b).is_empty());
}

#[test]
fn rebase_two_waiting_changes_straight_to_the_latest_version() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    let c = propose(
        app,
        &CONTRACT.replace("  Product:", "  Product:\n    title: Products"),
        None,
    );
    app.db
        .execute(
            "UPDATE _changes SET created_at = ?1 WHERE id = ?2",
            params!["2000-01-01", id(&b)],
        )
        .unwrap();
    approve(app, &a, "").unwrap();
    let next = propose(app, &left().replace("name: Rebase", "name: Quotes"), None);
    approve(app, &next, "").unwrap();
    let live = changes::current_version(&app.db);
    assert_eq!(
        changes::rebase_needed(&app.db).unwrap(),
        [(id(&b).into(), live), (id(&c).into(), live)]
    );
    for change in [&b, &c] {
        let updated = update(app, change);
        assert_eq!(
            updated["report"]["rebased"],
            json!({"from": change["base_version"], "to": live})
        );
        assert_eq!(updated["base_version"], live);
        assert!(updated["contract"]
            .as_str()
            .unwrap()
            .contains("name: Quotes"));
    }
}

#[test]
fn rebase_old_rows_use_the_base_versions_cases() {
    let app = &mut Fixture::new().app;
    save(app, case("original", 1));
    let a = propose(app, &left(), Some(&[case("original", 2), case("a", 1)]));
    let b = propose(app, &right(), Some(&[case("original", 1), case("b", 2)]));
    app.db
        .execute(
            "UPDATE _changes SET base_cases = NULL WHERE id = ?1",
            params![id(&b)],
        )
        .unwrap();
    approve(app, &a, "").unwrap();
    let b2 = update(app, &b);
    assert_eq!(
        b2["cases"],
        json!([case("original", 2), case("a", 1), case("b", 2)])
    );
    let saved: String = app
        .db
        .query_row(
            "SELECT base_cases FROM _changes WHERE id = ?1",
            params![id(&b)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&saved).unwrap(),
        json!([case("original", 2), case("a", 1)])
    );
}

#[test]
fn rebase_database_error_retries_and_missing_base_is_stale() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    approve(app, &a, "").unwrap();
    app.db
        .execute_batch("ALTER TABLE _contract_versions RENAME TO _offline_versions")
        .unwrap();
    assert!(matches!(
        changes::prepare_rebase(&app.db, id(&b)),
        Err((_, "db_error", _, _))
    ));
    app.db
        .execute_batch("ALTER TABLE _offline_versions RENAME TO _contract_versions")
        .unwrap();
    assert_eq!(get(app, &b)["status"], "proposed");
    app.db
        .execute(
            "DELETE FROM _contract_versions WHERE version = ?1",
            params![b["base_version"].as_i64().unwrap()],
        )
        .unwrap();
    let stale = update(app, &b);
    assert_eq!(stale["status"], "stale");
    assert!(stale["note"]
        .as_str()
        .unwrap()
        .contains("based on is missing"));
}

#[test]
fn rebase_runner_leaves_the_write_lock_free_while_preparing() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    approve(app, &a, "").unwrap();
    let lock = std::sync::Mutex::new(());
    let (entered, preparing) = std::sync::mpsc::channel();
    let (finished, resume) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let request_lock = &lock;
        scope.spawn(move || {
            preparing
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let _request = request_lock
                .try_lock()
                .expect("a request can write during prepare");
            finished.send(()).unwrap();
            drop(_request);
        });
        crate::run_change_updater(
            &app.db,
            Some(&lock),
            &mut crate::ChangeUpdates::new(),
            |db, id, live| {
                entered.send(()).unwrap();
                resume
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                changes::prepare_rebase_at(db, id, live)
            },
        );
    });
    assert!(get(app, &b)["report"]["rebased"].is_object());
}

#[test]
fn rebase_runner_retries_errors_on_a_tick_and_panics_on_a_new_version() {
    let app = &mut Fixture::new().app;
    let a = propose(app, &left(), None);
    let b = propose(app, &right(), None);
    approve(app, &a, "").unwrap();
    let mut state = crate::ChangeUpdates::new();
    let attempts = std::cell::Cell::new(0);
    let broken = |_: &Db, _: &str, _: i64| {
        attempts.set(attempts.get() + 1);
        if attempts.get() == 1 {
            return Err((500, "db_error", "test error".into(), None));
        }
        panic!("test panic");
    };
    crate::run_change_updater(&app.db, None, &mut state, broken);
    crate::run_change_updater(&app.db, None, &mut state, broken);
    assert_eq!(attempts.get(), 1);
    state.next_tick = std::time::Instant::now();
    crate::run_change_updater(&app.db, None, &mut state, broken);
    state.next_tick = std::time::Instant::now();
    crate::run_change_updater(&app.db, None, &mut state, broken);
    assert_eq!(attempts.get(), 2);
    assert_eq!(get(app, &b)["status"], "proposed");
    changes::sync_from_disk(&app.db, &format!("{}# new version\n", left())).unwrap();
    crate::run_change_updater(&app.db, None, &mut state, changes::prepare_rebase_at);
    assert!(get(app, &b)["report"]["rebased"].is_object());
}
