use crate::test_support::{open, root};
use keelson_core::auth::Scope;
use keelson_core::{automations, changes, handle, params, push, users, App};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { title: Research library, timezone: "+00:00" }
roles:
  curator: { title: Curator }
  librarian: { title: Librarian }
entities:
  Guide:
    fields:
      collection: { type: text }
      issue: { type: number }
      reviewed_at: { type: datetime }
      phase: { type: enum, values: [EDITING, CURRENT, ARCHIVED], default: EDITING }
      locked: { type: bool }
      classified: { type: text, read: [librarian] }
      manuscript: { type: file }
    computed:
      score: { type: number, expr: "1" }
    lifecycle:
      field: phase
      initial: EDITING
      transitions:
        - { name: release, from: [EDITING], to: CURRENT, set: { reviewed_at: now } }
        - { name: archive, from: [CURRENT], to: ARCHIVED, guard: "locked != true", roles: [curator] }
    access:
      - { roles: [curator, librarian], allow: [all] }
  Shelf:
    fields:
      collection: { type: text }
automations:
  archive_earlier:
    run_as: curator
    when: { entity: Guide, moves: release }
    do:
      - for_each:
          entity: Guide
          same: [collection, issue]
          where: "phase == 'CURRENT' && reviewed_at < trigger.reviewed_at"
          do: [{ move: archive }]
"#;

fn app(db: keelson_core::db::Db, contract: Value) -> App {
    keelson_core::users::ensure(&db).unwrap();
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

fn request(app: &App, method: &str, id: Option<&str>, data: Value) -> Value {
    let path = id.map_or_else(|| "/api/v1/records/Guide".to_string(), |id| format!("/api/v1/records/Guide/{id}"));
    handle(&app.db, &app.contract, &root(), method, &path, &data.to_string()).unwrap_or_else(|e| panic!("{e:?}")).1
}

fn guide(app: &App, collection: Value, issue: i64, locked: bool) -> String {
    request(app, "POST", None, json!({"collection": collection, "issue": issue, "locked": locked}))["id"].as_str().unwrap().to_string()
}

fn release(app: &App, id: &str, at: u64) {
    keelson_core::set_time(Some(at));
    keelson_core::set_clock(&app.contract);
    request(app, "PATCH", Some(id), json!({"phase": "CURRENT"}));
}

fn phase(app: &App, id: &str) -> Value {
    request(app, "GET", Some(id), Value::Null)["phase"].clone()
}

const AT: u64 = 1_795_982_400_000;

fn late_release(app: &App) {
    let first = guide(app, json!("Marine life"), 1, false);
    let newest = guide(app, json!("Marine life"), 1, false);
    let other_issue = guide(app, json!("Marine life"), 2, false);
    let other_collection = guide(app, json!("Botany"), 1, false);
    let no_collection = guide(app, Value::Null, 1, false);
    let also_no_collection = guide(app, Value::Null, 1, false);
    for (i, id) in [&other_issue, &other_collection, &no_collection, &also_no_collection].into_iter().enumerate() {
        release(app, id, AT - (5 - i as u64) * 1_000);
        crate::test_support::run_all(app);
    }
    release(app, &first, AT + 1_000);
    release(app, &newest, AT + 2_000);
    app.db.execute("UPDATE _automation_runs SET due_at = ?2 WHERE record_id = ?1", params![first, AT as i64 + 3_000]).unwrap();
    assert_eq!(automations::run_due(app, 1, 60_000).ran, 1);
    assert_eq!(phase(app, &first), "ARCHIVED");
    assert_eq!(phase(app, &newest), "CURRENT");
    keelson_core::set_time(Some(AT + 3_000));
    assert_eq!(automations::run_due(app, 1, 60_000).ran, 1);
    for id in [&newest, &other_issue, &other_collection, &no_collection, &also_no_collection] {
        assert_eq!(phase(app, id), "CURRENT");
    }
    keelson_core::set_time(None);
}

#[test]
fn peer_automation_keeps_the_newest_release_on_sqlite() {
    let (db, contract) = open(CONTRACT);
    late_release(&app(db, contract));
}

#[test]
fn peer_automation_keeps_the_newest_release_on_postgres() {
    if let Some((db, contract)) = crate::test_support::pg(CONTRACT) {
        late_release(&app(db, contract));
    }
}

#[test]
fn peer_automation_keeps_the_newest_release_without_transactions() {
    let db = crate::backends::open_without_transactions(":memory:").unwrap();
    let contract = keelson_core::changes::parse_and_check(CONTRACT).unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    late_release(&app(db, contract));
}

#[test]
fn peer_automation_excludes_the_trigger_and_refuses_over_fifty_peers() {
    let yaml = CONTRACT.replace(
        "          where: \"phase == 'CURRENT' && reviewed_at < trigger.reviewed_at\"\n          do: [{ move: archive }]",
        "          where: \"locked == false\"\n          do: [{ update: { set: { locked: \"true\" } } }]",
    );
    let (db, contract) = open(&yaml);
    let mut app = app(db, contract);
    let trigger = guide(&app, json!("Botany"), 1, false);
    let mut ids = Vec::new();
    for _ in 0..50 {
        ids.push(guide(&app, json!("Botany"), 1, false));
    }
    let excluded = guide(&app, json!("Botany"), 1, true);
    let trial = automations::run::try_run(&mut app, "archive_earlier", &trigger, None).unwrap();
    assert_eq!(trial["linked_records"]["done"], 50, "{trial}");
    assert!(trial["linked_records"]["items"].as_array().unwrap().iter().all(|r| r["record_id"] != trigger && r["record_id"] != excluded));

    ids.push(guide(&app, json!("Botany"), 1, false));
    release(&app, &trigger, AT);
    crate::test_support::run_all(&app);
    let runs = automations::runs(&app.db, &root(), "").unwrap();
    assert!(runs["items"][0]["error"].as_str().unwrap().contains("at most 50"));
    for id in ids.iter().chain([&trigger]) {
        assert_eq!(request(&app, "GET", Some(id), Value::Null)["locked"], false);
    }
    keelson_core::set_time(None);
}

#[test]
fn peer_automation_dry_run_and_a_refusal_keep_the_linked_run_semantics() {
    let (db, contract) = open(CONTRACT);
    let mut app = app(db, contract);
    let locked = guide(&app, json!("Botany"), 1, true);
    let earlier = guide(&app, json!("Botany"), 1, false);
    let trigger = guide(&app, json!("Botany"), 1, false);
    // The first two records are released at the same instant so neither
    // archives the other before the release under test.
    for id in [&locked, &earlier] {
        release(&app, id, AT);
    }
    crate::test_support::run_all(&app);
    release(&app, &trigger, AT + 1_000);
    let trial = automations::run::try_run(&mut app, "archive_earlier", &trigger, None).unwrap();
    assert_eq!(trial["linked_records"]["done"], 1, "{trial}");
    assert_eq!(trial["linked_records"]["failed"], 1, "{trial}");
    assert_eq!(phase(&app, &earlier), "CURRENT");
    crate::test_support::run_all(&app);
    assert_eq!(phase(&app, &earlier), "ARCHIVED");
    assert_eq!(phase(&app, &locked), "CURRENT");
    let runs = automations::runs(&app.db, &root(), "").unwrap();
    let failed = runs["items"].as_array().unwrap().iter().find(|v| v["status"] == "failed").unwrap();
    assert_eq!(failed["children"]["failed"], 1);
    request(&app, "PATCH", Some(&locked), json!({"locked": false}));
    automations::retry(&app.db, &app.contract, &root(), failed["id"].as_str().unwrap()).unwrap();
    crate::test_support::run_all(&app);
    assert_eq!(phase(&app, &locked), "ARCHIVED");
    assert_eq!(phase(&app, &trigger), "CURRENT");
    keelson_core::set_time(None);
}

#[test]
fn peer_automation_contract_refuses_bad_fields_and_disclosures() {
    let same = "same: [collection, issue]";
    let where_ = "reviewed_at < trigger.reviewed_at";
    let bad = [
        (same, "same: []", "non-empty list"),
        (same, "same: collection", "non-empty list"),
        (same, "same: [collection, collection]", "listed more than once"),
        (same, "same: [collection.issue]", "not a stored field"),
        (same, "same: [score]", "not a stored field"),
        (same, "same: [manuscript]", "file field"),
        (same, "same: [classified]", "role `curator` cannot read"),
        (same, "same: [collection]\n          via: shelf", "not both"),
        (same, "same: [collection]\n          from: shelf", "not both"),
        ("entity: Guide\n          same", "entity: Shelf\n          same", "must use Guide"),
        ("      manuscript:", "      trigger: { type: ref, entity: Shelf }\n      manuscript:", "reserves this name"),
        ("      score:", "      trigger: { type: number, expr: \"1\" }\n      score:", "reserves this name"),
        (where_, "trigger.score > 0", "trigger.<stored field>"),
        (where_, "trigger.reviewed_at.value != null", "trigger.<stored field>"),
        (where_, "trigger != null", "trigger.<stored field>"),
        (where_, "trigger.classified == 'x'", "role `curator` cannot read"),
        ("do: [{ move: archive }]", "do: [{ update: { set: { collection: trigger.collection } } }]", "`trigger` is not a field"),
    ];
    for (before, after, expected) in bad {
        let yaml = CONTRACT.replace(before, after);
        assert_ne!(yaml, CONTRACT);
        let errors = keelson_core::changes::parse_and_check(&yaml).unwrap_err().join("\n");
        assert!(errors.contains(expected), "expected {expected:?} for {after:?}, got {errors}");
    }
}

fn sharing_contract() -> String {
    CONTRACT
        .replace("      reviewed_at: { type: datetime }", "      reviewed_at: { type: datetime }\n      previous: { type: ref, entity: Guide, read: [curator] }")
        .replace("      - { roles: [curator, librarian], allow: [all] }", "      - { roles: [curator], allow: [all] }\n      - { roles: [librarian], allow: [read], where: \"phase == 'CURRENT'\" }")
        .replace("    run_as: curator", "    run_as: curator\n    shares: [collection, previous]")
        .replace("same: [collection, issue]", "same: [collection]")
        .replace("reviewed_at < trigger.reviewed_at", "id == trigger.previous")
}

#[test]
fn peer_automation_shares_only_the_firing_records_named_fields() {
    let shared = sharing_contract();
    for (yaml, expected, exempt) in [
        (shared.replace("    shares: [collection, previous]\n", ""), vec!["the `same` reads `trigger.collection`", "the `where` reads `trigger.previous`"], ""),
        (shared.replace("[collection, previous]", "[collection]"), vec!["the `where` reads `trigger.previous`"], "trigger.collection"),
        (shared.replace("[collection, previous]", "[previous]"), vec!["the `same` reads `trigger.collection`"], "trigger.previous"),
        (shared.replacen("collection: { type: text }", "collection: { type: text, read: [curator] }", 1), vec!["the `same` reads `collection` of Guide, which role `librarian` cannot read"], "trigger.collection"),
        (shared.replace("id == trigger.previous", "id == trigger.previous && previous != null"), vec!["the `where` reads `previous`"], "trigger.previous"),
        (shared.replace("[collection, previous]", "[collection, previous, reviewed_at]").replace("id == trigger.previous", "id == trigger.previous && reviewed_at != null"), vec!["does not read `reviewed_at`"], ""),
    ] {
        let errors = changes::parse_and_check(&yaml).unwrap_err().join("\n");
        for message in expected {
            assert!(errors.contains(message), "expected {message:?}, got {errors}");
        }
        assert!(exempt.is_empty() || !errors.contains(exempt), "{errors}");
    }
    let after = changes::parse_and_check(&shared).unwrap();
    let (db, before) = open(CONTRACT);
    let report = changes::report(&db, &before, &after).to_string();
    assert!(report.contains("archive_earlier now shares Guide.collection and Guide.previous with everyone who can read the Guide records it creates or changes"), "{report}");

    let creates = shared
        .replace("  Shelf:\n", "  Shelf:\n    access: [{ roles: [curator], allow: [all] }]\n")
        .replace("{ move: archive }", "{ create: { entity: Shelf, data: { collection: \"'Marine life'\" } } }");
    let after = changes::parse_and_check(&creates).unwrap();
    let report = changes::report(&db, &before, &after).to_string();
    assert!(report.contains("archive_earlier now shares Guide.collection and Guide.previous with everyone who can read the Guide and Shelf records it creates or changes"), "{report}");
}

#[test]
fn peer_automation_reports_shares_for_a_notify_only_loop() {
    let shared = sharing_contract()
        .replace("do: [{ move: archive }]", "do: [{ notify: { to: curator, title: Guide replaced } }]");
    let unshared = shared.replace("    shares: [collection, previous]\n", "");
    let (db, before) = open(&unshared);
    let after = changes::parse_and_check(&shared).unwrap();
    let report = changes::report(&db, &before, &after);
    assert!(report["changes"].as_array().unwrap().iter().any(|line| {
        line["kind"] == "access_changed" && line["text"].as_str().is_some_and(|text| {
            text.starts_with("archive_earlier now shares Guide.collection and Guide.previous")
        })
    }), "{report}");
}

fn release_replacement(app: &App) -> (String, String, String) {
    let previous = guide(app, json!("Marine life"), 1, false);
    let unrelated = guide(app, json!("Marine life"), 1, false);
    let trigger = guide(app, json!("Marine life"), 1, false);
    for id in [&previous, &unrelated] {
        release(app, id, AT);
    }
    crate::test_support::run_all(app);
    request(app, "PATCH", Some(&trigger), json!({"previous": previous}));
    release(app, &trigger, AT + 1_000);
    crate::test_support::run_all(app);
    keelson_core::set_time(None);
    (previous, unrelated, trigger)
}

#[test]
fn peer_automation_shares_run_moves_only_the_matching_peer() {
    let (db, contract) = open(&sharing_contract());
    let app = app(db, contract);
    let (previous, unrelated, trigger) = release_replacement(&app);
    assert_eq!(phase(&app, &previous), "ARCHIVED");
    assert_eq!(phase(&app, &unrelated), "CURRENT");
    assert_eq!(phase(&app, &trigger), "CURRENT");
}

#[test]
fn peer_automation_shares_do_not_grant_notification_access() {
    // Hide one deciding field at a time: the field in same, then the field in where.
    let shared = sharing_contract()
        .replace("do: [{ move: archive }]", "do: [{ notify: { to: [curator, librarian], title: Guide replaced } }]");
    for (yaml, told) in [
        (shared.replace(", read: [curator]", ""), true),
        (shared.replace(", read: [curator]", "").replacen("collection: { type: text }", "collection: { type: text, read: [curator] }", 1), false),
        (shared, false),
    ] {
        let (db, contract) = open(&yaml);
        let app = app(db, contract);
        for role in ["curator", "librarian"] {
            users::create(&app.db, role, "a long password 1", Scope::Use).unwrap();
            users::set_roles(&app.db, role, &[role.to_string()]).unwrap();
        }
        release_replacement(&app);
        let inbox = |role| push::list(&app.db, &users::actor_for(&app.db, role).unwrap(), "").unwrap();
        assert_eq!(inbox("curator")["items"][0]["title"], "Guide replaced");
        assert_eq!(inbox("librarian")["items"].as_array().unwrap().len(), usize::from(told), "{yaml}");
    }
}
