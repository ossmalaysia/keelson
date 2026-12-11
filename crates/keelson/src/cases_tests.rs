//! Contract tests (`keelson_core::cases`), the dry run of an automation and
//! the routes and tools for both, on a small made-up app.
use crate::test_support::{open, root, who};
use keelson_core::auth::{Actor, Scope};
use keelson_core::{cases, changes, handle, params, route, App};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { title: Case tests, timezone: "+08:00" }
roles:
  sales: { title: Sales }
  boss: { title: Boss }
  bot: { title: Bot }
entities:
  Deal:
    fields:
      name: { type: text, required: true }
      amount: { type: number }
      note: { type: text }
      stage: { type: enum, values: [Open, Won, Lost], default: Open }
    lifecycle:
      field: stage
      initial: Open
      states: [Open, Won, Lost]
      transitions:
        - { name: win, from: [Open], to: Won, guard: "amount > 0", message: "A won deal has an amount" }
        - { name: lose, from: [Open], to: Lost }
    access:
      - { roles: [sales, bot], allow: [read, create, update] }
      - { roles: [boss], allow: [all] }
  Task:
    fields:
      title: { type: text, required: true }
      deal: { type: ref, entity: Deal }
    access:
      - { roles: [sales, bot, boss], allow: [read, create, update] }
automations:
  task_on_win:
    run_as: bot
    when: { entity: Deal, moves: { to: Won } }
    do:
      - create: { entity: Task, data: { title: "'Kick off ' + name", deal: "id" } }
  tell_boss:
    run_as: bot
    when: { entity: Task, created: true }
    do:
      - notify: { to: boss, title: "New task {title}" }
  big_note:
    run_as: bot
    when: { entity: Deal, created: true }
    if: "amount > 1000"
    do:
      - update: { set: { note: "'big'" } }
  broken:
    run_as: bot
    when: { entity: Deal, changed: [note] }
    if: "note == 'explode'"
    do:
      - update: { set: { amount: "1 / 0" } }
"#;

fn setup() {
    cases::set_scratch(crate::scratch_db);
}

fn contract() -> Value {
    changes::parse_and_check(CONTRACT).unwrap()
}

fn run_yaml(yaml: &str) -> Value {
    setup();
    cases::run_all(&contract(), &cases::parse(yaml).unwrap())
}

fn failures(r: &Value) -> Vec<String> {
    r["failures"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect()
}

#[test]
fn each_kind_of_when_and_expect() {
    let out = run_yaml(r#"
- name: create, with an automation that changes it
  when:
    create: { entity: Deal, as: sales, data: { name: Alpha, amount: 5000 } }
  expect:
    Deal: { note: big, stage: Open }
    count: { Deal: 1 }

- name: a move sets off automations in a chain, and one notifies a role
  given:
    Deal: [{ id: d1, name: Alpha, amount: 5, stage: Open }]
  when:
    move: { entity: Deal, id: d1, name: win, as: sales }
  expect:
    d1: { stage: Won }
    count: { Task: { where: { deal: d1 }, is: 1 } }
    notified: [boss]

- name: update, then a list of actions on a record named in the case
  given:
    Deal: [{ id: d1, name: Alpha }]
  when:
    - update: { entity: Deal, id: d1, as: { user: sam, roles: [sales] }, data: { note: hello } }
    - create: { entity: Deal, name: second, data: { name: Beta } }
    - update: { entity: Deal, id: second, data: { amount: 7 } }
  expect:
    d1: { note: hello }
    second: { name: Beta, amount: 7 }

- name: delete by someone allowed
  given:
    Deal: [{ id: d1, name: Alpha }]
  when:
    delete: { entity: Deal, id: d1, as: boss }
  expect:
    count: { Deal: 0 }

- name: delete by someone who may not is refused
  given:
    Deal: [{ id: d1, name: Alpha }]
  when:
    delete: { entity: Deal, id: d1, as: sales }
  expect:
    refused: not_allowed
    count: { Deal: 1 }

- name: a guard refuses a move
  given:
    Deal: [{ id: d1, name: Alpha, stage: Open }]
  when:
    move: { entity: Deal, id: d1, name: win }
  expect:
    refused: guard_failed

- name: run an automation on a record
  given:
    Deal: [{ id: d2, name: Gamma, amount: 9000 }]
  when:
    run: { automation: big_note, id: d2 }
  expect:
    d2: { note: big }

- name: a link checked through to the record it points at
  given:
    Deal: [{ id: d1, name: Alpha }]
  when:
    create: { entity: Task, data: { title: Call, deal: d1 } }
  expect:
    Task: { title: Call, deal: { name: Alpha } }

- name: an automation that fails, expected
  given:
    Deal: [{ id: d1, name: Alpha, amount: 1 }]
  when:
    update: { entity: Deal, id: d1, data: { note: explode } }
  expect:
    failed_runs: [broken]
    d1: { amount: 1 }
"#);
    for r in out["results"].as_array().unwrap() {
        assert_eq!(r["passed"], json!(true), "{}: {:?}", r["name"], failures(r));
    }
    assert_eq!((out["passed"].as_u64(), out["failed"].as_u64()), (Some(9), Some(0)));
}

#[test]
fn a_failing_case_says_what_was_expected_and_what_was_found() {
    let out = run_yaml(r#"
- name: everything wrong
  given:
    Deal: [{ id: d1, name: Alpha, amount: 5 }]
  when:
    update: { entity: Deal, id: d1, data: { note: explode } }
  expect:
    d1: { note: calm, amount: 5 }
    count: { Deal: 3, Task: { where: { deal: d1 }, is: 1 } }
    notified: [boss]
    refused: forbidden

- name: not a valid case
  given:
    Nope: []
  when:
    fly: { entity: Deal }
  expect:
    Deal: { nme: x }
"#);
    let r = &out["results"][0];
    assert_eq!(r["passed"], json!(false));
    let f = failures(r).join("\n");
    for want in [
        "it should have been refused with `forbidden`, but every action was accepted",
        "the automation broken failed on Deal d1: ",
        "boss should have been notified, but was not",
        "there should be 3 Deal records, but there are 1",
        "there should be 1 Task records with deal d1, but there are 0",
        "d1: `note` should be calm, but is explode",
    ] {
        assert!(f.contains(want), "wanted: {}\nin:\n{}", want, f);
    }
    let words = cases::words(r);
    assert!(words.starts_with("FAIL  everything wrong\n      - "), "{words}");
    let bad = failures(&out["results"][1]).join("\n");
    assert!(bad.contains("the case is not valid: given: `Nope` is not an entity") && bad.contains("when[0]: one of create, update, delete, move, run, view or merge"), "{bad}");
    assert_eq!(out["failed"], 2);
}

fn app() -> App {
    setup();
    let (db, contract) = open(CONTRACT);
    changes::ensure(&db).unwrap();
    keelson_core::users::ensure(&db).unwrap();
    changes::record_version(&db, CONTRACT, "test", None, "first").unwrap();
    // an approved change writes the contract file: a made-up place for it
    let dir = std::env::temp_dir().join(format!("keelson-cases-{}", keelson_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("contract.yaml").to_string_lossy().to_string();
    App { db, contract, contract_path: path, throttle: Default::default(), files: None }
}

fn counts(app: &App) -> Vec<i64> {
    ["Deal", "Task", "_audit", "_automation_runs", "_notifications", "_push_outbox", "_users"]
        .iter()
        .map(|t| app.db.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", t), params![], |r| r.get(0)).unwrap())
        .collect()
}

fn build() -> Actor {
    Actor { via: keelson_core::auth::Via::Screen, client: None, owner: None, name: "builder".into(), scope: Scope::Build, roles: vec![], all_data: false, key: false }
}

#[test]
fn a_case_never_touches_the_apps_data() {
    let mut app = app();
    handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Deal", r#"{"name": "Real deal", "amount": 99}"#).unwrap();
    let before = counts(&app);
    let case = json!({"name": "sees nothing of the app", "when": {"create": {"entity": "Deal", "data": {"name": "Made up"}}}, "expect": {"count": {"Deal": 1}}});
    let out = route(&mut app, &build(), "POST", "/api/v1/tests/run", &json!({"case": case}).to_string()).unwrap().1;
    assert_eq!(out["passed"], 1, "{}", out);
    assert_eq!(counts(&app), before, "nothing written to the app's database");
    // the thread's time, clock and audit context are put back
    let clocked = json!({"name": "at a time", "clock": "2026-12-04T09:00:00+08:00", "when": {"create": {"entity": "Deal", "data": {"name": "Timed"}}}, "expect": {"Deal": {"created_at": "2026-12-04T01:00:00.000Z"}}});
    let before_time = keelson_core::fixed_time();
    let out = cases::run_all(&app.contract, &[clocked]);
    assert_eq!(out["passed"], 1, "{}", out);
    assert_eq!(keelson_core::fixed_time(), before_time);
}

#[test]
fn cases_are_kept_with_the_contract_and_its_changes() {
    let mut app = app();
    let ok = json!({"when": {"create": {"entity": "Deal", "data": {"name": "A", "amount": 5000}}}, "expect": {"Deal": {"note": "big"}}});
    // scopes: build reads and runs, owner saves and deletes
    assert_eq!(route(&mut app, &build(), "PUT", "/api/v1/tests/big%20deals", &json!({"case": ok}).to_string()).unwrap_err().0, 403);
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "GET", "/api/v1/tests", "").unwrap_err().0, 403);
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "POST", "/api/v1/tests/run", "").unwrap_err().0, 403);
    let saved = route(&mut app, &root(), "PUT", "/api/v1/tests/big%20deals", &json!({"case": ok}).to_string()).unwrap().1;
    assert_eq!(saved["name"], "big deals");
    let bad = route(&mut app, &root(), "PUT", "/api/v1/tests/bad", &json!({"case": {"when": {"create": {"entity": "Nope"}}, "expect": {}}}).to_string()).unwrap_err();
    assert_eq!(bad.1, "invalid_case");
    let list = route(&mut app, &build(), "GET", "/api/v1/tests", "").unwrap().1;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(route(&mut app, &build(), "GET", "/api/v1/tests/big%20deals", "").unwrap().1["expect"], ok["expect"]);
    assert_eq!(route(&mut app, &build(), "POST", "/api/v1/tests/big%20deals/run", "").unwrap().1["passed"], 1);
    assert_eq!(route(&mut app, &build(), "POST", "/api/v1/tests/run", "{}").unwrap().1["passed"], 1);
    let v1 = changes::current_version(&app.db);
    // `keelson pull` reads them with the contract
    assert_eq!(route(&mut app, &build(), "GET", "/api/v1/contract", "").unwrap().1["cases"][0]["name"], "big deals");
    // a proposed change that breaks a test: the report says so, and it can still be approved
    let breaking = CONTRACT.replace("set: { note: \"'big'\" }", "set: { note: \"'large'\" }");
    let chg = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"contract": breaking, "summary": "say large"}).to_string()).unwrap().1;
    let rep = &chg["report"];
    assert_eq!(rep["tests"]["failed"], 1, "{}", rep);
    assert!(rep["impact"][0].as_str().unwrap().contains("1 of 1 contract tests fail on the proposed contract: big deals"), "{}", rep["impact"]);
    // the same change bringing its own tests: they are run, and kept when it is approved
    let fixed = json!([{"name": "large deals", "when": {"create": {"entity": "Deal", "data": {"name": "A", "amount": 5000}}}, "expect": {"Deal": {"note": "large"}}}]);
    let chg2 = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"contract": breaking, "summary": "say large", "cases": fixed}).to_string()).unwrap().1;
    assert_eq!(chg2["report"]["tests"]["passed"], 1);
    let id = chg2["id"].as_str().unwrap().to_string();
    route(&mut app, &root(), "POST", &format!("/api/v1/changes/{}/approve", id), "").unwrap();
    let now = changes::current_cases(&app.db);
    assert_eq!(now.len(), 1);
    assert_eq!(now[0]["name"], "large deals");
    // a later version made from disk keeps them; a rollback brings back the old ones
    changes::sync_from_disk(&app.db, &format!("{}\n# edited", breaking)).unwrap();
    assert_eq!(changes::current_cases(&app.db)[0]["name"], "large deals");
    route(&mut app, &root(), "POST", &format!("/api/v1/versions/{}/rollback", v1), "").unwrap();
    assert_eq!(changes::current_cases(&app.db)[0]["name"], "big deals", "the tests of the version rolled back to");
    // only tests: a change can carry new tests alone
    let live = changes::current_yaml(&app.db).unwrap();
    let only = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"contract": live, "summary": "a test", "cases": fixed.as_array().unwrap().iter().cloned().chain([ok.clone()]).map(|mut c| { if c.get("name").is_none() { c["name"] = json!("again"); } c }).collect::<Vec<_>>()}).to_string());
    assert!(only.is_ok(), "{:?}", only);
    // deleting
    route(&mut app, &root(), "PUT", "/api/v1/tests/temp", &json!({"case": ok}).to_string()).unwrap();
    assert_eq!(route(&mut app, &build(), "DELETE", "/api/v1/tests/temp", "").unwrap_err().0, 403);
    route(&mut app, &root(), "DELETE", "/api/v1/tests/temp", "").unwrap();
    assert_eq!(route(&mut app, &root(), "DELETE", "/api/v1/tests/temp", "").unwrap_err().0, 404);
}

#[test]
fn the_dry_run_shows_each_step_and_keeps_nothing() {
    let mut app = app();
    let d = handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Deal", r#"{"name": "Alpha", "amount": 5}"#).unwrap().1;
    let id = d["id"].as_str().unwrap().to_string();
    let _ = keelson_core::automations::take_queued();
    let before = counts(&app);
    let stored = |app: &App| app.db.query_row("SELECT data FROM Deal WHERE id = ?1", params![id], |r| r.get::<_, String>(0)).unwrap();
    let data_before = stored(&app);
    // scope: admins only (it quotes stored values)
    assert_eq!(route(&mut app, &build(), "POST", "/api/v1/automations/task_on_win/try", &json!({"record": id}).to_string()).unwrap_err().0, 403);
    let t = route(&mut app, &root(), "POST", "/api/v1/automations/task_on_win/try", &json!({"record": id}).to_string()).unwrap().1;
    assert_eq!(t["status"], "done", "{}", t);
    let w = t["steps"].as_array().unwrap().iter().find(|s| s["kind"] == "write").unwrap();
    assert_eq!((w["action"].as_str(), w["entity"].as_str(), w["fields"]["title"].as_str()), (Some("create"), Some("Task"), Some("Kick off Alpha")));
    assert_eq!(t["would_then_run"][0]["automation"], "tell_boss", "listed, not run");
    // an `if` not true: why it stops
    let skip = route(&mut app, &root(), "POST", "/api/v1/automations/big_note/try", &json!({"record": id}).to_string()).unwrap().1;
    assert_eq!(skip["status"], "skipped");
    assert_eq!(skip["steps"][0], json!({"kind": "if", "expression": "amount > 1000", "value": false}));
    assert_eq!(counts(&app), before, "no record, audit row, run, notification or push");
    assert_eq!(stored(&app), data_before);
    assert!(!keelson_core::automations::take_queued(), "nothing left queued");
    // a proposed contract's automation, on the live record: tried, and the live contract left as it was
    let proposed = CONTRACT.replace("if: \"amount > 1000\"", "if: \"amount > 1\"").replace("set: { note: \"'big'\" }", "set: { note: \"'tried'\" }");
    let p = route(&mut app, &root(), "POST", "/api/v1/automations/big_note/try", &json!({"record": id, "contract": proposed}).to_string()).unwrap().1;
    assert_eq!((p["status"].as_str(), p["proposed"].as_bool()), (Some("done"), Some(true)));
    assert!(p["steps"].as_array().unwrap().iter().any(|s| s["kind"] == "write" && s["fields"]["note"] == "tried"), "{}", p);
    assert!(app.contract.to_string().contains("amount > 1000"));
    assert_eq!(counts(&app), before);
    assert_eq!(route(&mut app, &root(), "POST", "/api/v1/automations/nope/try", &json!({"record": id}).to_string()).unwrap_err().0, 404);
    assert_eq!(route(&mut app, &root(), "POST", "/api/v1/automations/big_note/try", r#"{"record": "nope"}"#).unwrap_err().0, 404);
    // in words
    let words = cases::trace_words(&t);
    assert!(words.contains("would create Task") && words.contains("would then run tell_boss"), "{words}");
}

#[test]
fn a_draft_keeps_the_source_of_a_computed_lookup_key() {
    setup();
    let (db, contract) = open(r#"
app: { title: Computed lookup }
roles:
  bot: { title: Bot }
entities:
  Contact:
    label: name
    fields:
      name: { type: text, required: true }
      email: { type: text }
    computed:
      email_key: { type: text, expr: "lower(trim(email))", index: true }
    access:
      - { roles: [bot], allow: [read] }
  Mail:
    fields:
      sender: { type: text }
      contact: { type: ref, entity: Contact }
    access:
      - { roles: [bot], allow: [read, update] }
automations:
  file_mail:
    run_as: bot
    when: { entity: Mail, created: true }
    do:
      - update: { set: { contact: "find(Contact, email_key, sender)" } }
"#);
    let mut app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    let post = |ent: &str, data: &str| {
        let (_, record) = handle(&app.db, &app.contract, &root(), "POST", &format!("/api/v1/records/{ent}"), data).unwrap();
        record["id"].as_str().unwrap().to_string()
    };
    let contact = post("Contact", r#"{"name": "Ana", "email": "Ana@Sales.example"}"#);
    let mail = post("Mail", r#"{"sender": "ana@sales.example"}"#);
    let draft = route(&mut app, &root(), "POST", "/api/v1/automations/file_mail/try/case", &json!({"record": mail}).to_string()).unwrap().1;

    crate::test_support::run_all(&app);
    let filed = handle(&app.db, &app.contract, &root(), "GET", &format!("/api/v1/records/Mail/{mail}"), "").unwrap().1;
    assert_eq!(filed["contact"], contact);

    let case = &draft["case"];
    let given_contact = &case["given"]["Contact"][0];
    assert!(given_contact["email"].is_string(), "{}", case);
    let local = case["when"]["run"]["id"].as_str().unwrap();
    assert_eq!(case["expect"][local]["contact"], given_contact["id"], "{}", case);
}

#[test]
fn the_mcp_tools_follow_the_same_scopes() {
    let mut app = app();
    let names = |scope: Scope| -> Vec<String> {
        let a = Actor { via: keelson_core::auth::Via::Screen, client: None, owner: None, name: "x".into(), scope, roles: vec![], all_data: scope == Scope::Owner, key: false };
        let r = keelson_core::mcp::handle(&mut app_for_list(), &a, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap();
        r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
    };
    let build_tools = names(Scope::Build);
    let owner_tools = names(Scope::Owner);
    let use_tools = names(Scope::Use);
    for t in ["list_tests", "get_test", "run_tests"] {
        assert!(build_tools.contains(&t.to_string()) && !use_tools.contains(&t.to_string()), "{t}");
    }
    for t in ["save_test", "delete_test", "try_automation", "draft_test_from_trial"] {
        assert!(owner_tools.contains(&t.to_string()) && !build_tools.contains(&t.to_string()), "{t}");
    }
    let call = |app: &mut App, actor: &Actor, name: &str, args: Value| keelson_core::mcp::handle(app, actor, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
    let case = json!({"when": {"create": {"entity": "Deal", "data": {"name": "A", "amount": 5000}}}, "expect": {"Deal": {"note": "big"}}});
    let r = call(&mut app, &root(), "save_test", json!({"name": "via mcp", "case": case}));
    assert!(r["result"]["isError"] != json!(true), "{}", r);
    let r = call(&mut app, &build(), "run_tests", json!({}));
    let text: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["passed"], 1, "{}", r);
    let r = call(&mut app, &build(), "save_test", json!({"name": "no", "case": case}));
    assert!(r["error"]["message"].as_str().unwrap_or("").contains("unknown tool `save_test`"), "a build key does not have it: {}", r);
}

#[test]
fn mcp_tool_input_schemas_are_compatible() {
    let response = keelson_core::mcp::handle(&mut app_for_list(), &root(), &json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list"
    })).unwrap();
    let tools = response["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "list_documents"));
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object", "{name}: inputSchema must have type object");
        for keyword in ["oneOf", "anyOf", "allOf", "enum", "not"] {
            assert!(schema.get(keyword).is_none(), "{name}: top-level {keyword} in inputSchema");
        }
    }
}

#[test]
fn mcp_list_documents_requires_exactly_one_selector() {
    let mut app = app_for_list();
    for (arguments, message) in [
        (json!({"entity": "Deal"}), "provide either `id` or `template`"),
        (json!({"entity": "Deal", "id": "record", "template": "layout"}), "provide only one of `id` or `template`"),
    ] {
        let response = keelson_core::mcp::handle(&mut app, &root(), &json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "list_documents", "arguments": arguments},
        })).unwrap();
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(response["result"]["content"][0]["text"], message);
    }
}

fn app_for_list() -> App {
    let (db, contract) = open(CONTRACT);
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

#[test]
fn keelson_test_reads_the_tests_folder_and_opens_no_database() {
    setup();
    let dir = std::env::temp_dir().join(format!("keelson-test-cmd-{}", keelson_core::new_id()));
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    let contract = dir.join("contract.yaml");
    std::fs::write(&contract, CONTRACT).unwrap();
    std::fs::write(dir.join("tests/deals.yaml"), "- name: a big deal is noted\n  when:\n    create: { entity: Deal, data: { name: A, amount: 5000 } }\n  expect:\n    Deal: { note: big }\n").unwrap();
    let args = |extra: &[&str]| -> Vec<String> { ["--contract", contract.to_str().unwrap()].iter().chain(extra.iter()).map(|s| s.to_string()).collect() };
    assert_eq!(crate::test_cmd(&args(&[])), 0);
    // a failing case: exit 1
    let bad = dir.join("bad.yaml");
    std::fs::write(&bad, "- name: wrong\n  when:\n    create: { entity: Deal, data: { name: A } }\n  expect:\n    Deal: { note: big }\n").unwrap();
    assert_eq!(crate::test_cmd(&args(&[bad.to_str().unwrap(), "--json"])), 1);
    // nothing but the files it was given: no database beside them
    let made: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    assert!(made.iter().all(|f| ["contract.yaml", "tests", "bad.yaml"].contains(&f.as_str())), "{made:?}");
    // the cases `propose` sends: those in tests/
    assert_eq!(crate::local_cases(contract.to_str().unwrap(), &[]).unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_declared_role_wins_over_the_word_connector_and_names_repeat_nowhere() {
    setup();
    let with_role = CONTRACT.replace("  bot: { title: Bot }\n", "  bot: { title: Bot }\n  connector: { title: A role that happens to be called connector }\n").replace("      - { roles: [sales, bot], allow: [read, create, update] }\n      - { roles: [boss], allow: [all] }", "      - { roles: [sales, bot, connector], allow: [read, create, update] }\n      - { roles: [boss], allow: [all] }");
    let c = changes::parse_and_check(&with_role).unwrap();
    let case = cases::parse("- name: as the role\n  when:\n    create: { entity: Deal, as: connector, data: { name: A } }\n  expect:\n    Deal: { name: A }\n").unwrap();
    assert_eq!(cases::run_all(&c, &case)["passed"], 1);
    // without such a role, `connector` on an entity no connector fills is refused as a bad case
    let r = cases::run_all(&contract(), &case);
    assert!(r["results"][0]["failures"][0].as_str().unwrap().contains("not filled by a connector"), "{}", r);
    assert_eq!(cases::duplicates(&cases::parse("- name: a\n- name: b\n- name: a\n").unwrap()), ["a"]);
}

#[test]
fn pull_writes_only_the_server_cases_no_local_file_has_and_a_change_names_the_tests_it_drops() {
    let dir = std::env::temp_dir().join(format!("keelson-pull-{}", keelson_core::new_id()));
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    let contract = dir.join("contract.yaml");
    std::fs::write(dir.join("tests/mine.yaml"), "- name: local one\n  when: { create: { entity: Deal, data: { name: A } } }\n  expect: { count: { Deal: 1 } }\n").unwrap();
    let server = cases::parse("- name: local one\n- name: made on the server\n").unwrap();
    let pulled = crate::pulled_cases(contract.to_str().unwrap(), &server);
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0]["name"], "made on the server");
    std::fs::write(dir.join("tests/server.yaml"), cases::to_yaml(&pulled)).unwrap();
    assert_eq!(crate::local_cases(contract.to_str().unwrap(), &[]).unwrap().len(), 2, "no name twice after a pull");
    std::fs::write(dir.join("tests/again.yaml"), "- name: local one\n").unwrap();
    assert!(crate::local_cases(contract.to_str().unwrap(), &[]).unwrap_err().contains("two contract tests have the same name: local one"));
    let _ = std::fs::remove_dir_all(&dir);
    // a change that brings tests replaces the kept ones: the report names those it would drop
    let mut app = app();
    let ok = json!({"when": {"create": {"entity": "Deal", "data": {"name": "A"}}}, "expect": {"count": {"Deal": 1}}});
    route(&mut app, &root(), "PUT", "/api/v1/tests/kept%20one", &json!({"case": ok}).to_string()).unwrap();
    let mut other = ok.clone();
    other["name"] = json!("new one");
    let rep = route(&mut app, &build(), "POST", "/api/v1/changes/validate", &json!({"contract": CONTRACT.replace("Case tests", "Case tests 2"), "cases": [other]}).to_string()).unwrap().1;
    assert_eq!(rep["tests_removed"], json!(["kept one"]), "{}", rep);
    assert!(rep["impact"].to_string().contains("1 kept contract tests are not in this change and would be removed: kept one"));
    let dup = route(&mut app, &build(), "POST", "/api/v1/changes/validate", &json!({"contract": CONTRACT, "cases": [other.clone(), other]}).to_string()).unwrap_err();
    assert_eq!(dup.1, "invalid_cases");
}

#[test]
fn a_dry_run_that_would_notify_sends_nothing_and_a_proposed_schema_leaves_none_behind() {
    let mut app = app();
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('bo', 'use', '', '', 1, '')", params![]).unwrap();
    keelson_core::users::set_roles(&app.db, "bo", &["boss".to_string()]).unwrap();
    let t = handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Task", r#"{"title": "Call"}"#).unwrap().1;
    crate::test_support::run_all(&app);
    let id = t["id"].as_str().unwrap().to_string();
    let told: i64 = app.db.query_row("SELECT COUNT(*) FROM _notifications", params![], |r| r.get(0)).unwrap();
    assert_eq!(told, 1, "the real one, when the task was made");
    let before = counts(&app);
    let tr = route(&mut app, &root(), "POST", "/api/v1/automations/tell_boss/try", &json!({"record": id}).to_string()).unwrap().1;
    assert_eq!(tr["status"], "done", "{}", tr);
    assert!(tr["steps"].as_array().unwrap().iter().any(|s| s["kind"] == "notify"), "the trace says it would notify: {}", tr);
    assert_eq!(counts(&app), before, "no notification row, no push queued");
    // a proposed contract with a new entity and an indexed computed field
    let schema = |app: &App| -> Vec<String> {
        let mut st = app.db.prepare("SELECT type || ' ' || name FROM sqlite_master ORDER BY name").unwrap();
        st.query_map(params![], |r| r.get::<_, String>(0)).unwrap().flatten().collect()
    };
    let table = |app: &App, t: &str| -> String {
        let mut st = app.db.prepare(&format!("SELECT * FROM {}", t)).unwrap();
        format!("{:?}", st.query_map(params![], |r| r.get::<_, Option<String>>(0)).unwrap().flatten().collect::<Vec<_>>())
    };
    let proposed = CONTRACT.replace("  Task:\n", "  Lead:\n    fields:\n      email: { type: email, index: true }\n    computed:\n      at: { type: text, expr: \"domain(email)\", index: true }\n  Task:\n").replace("      stage: { type: enum, values: [Open, Won, Lost], default: Open }\n", "      stage: { type: enum, values: [Open, Won, Lost], default: Open }\n    computed:\n      shout: { type: text, expr: \"upper(name)\", index: true }\n");
    let d = handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Deal", r#"{"name": "Zed", "amount": 5000}"#).unwrap().1;
    crate::test_support::run_all(&app);
    let (s0, k0, a0) = (schema(&app), table(&app, "_stored_computed"), table(&app, "_automation_settings"));
    let tr = route(&mut app, &root(), "POST", "/api/v1/automations/big_note/try", &json!({"record": d["id"], "contract": proposed}).to_string()).unwrap().1;
    assert_eq!(tr["status"], "done", "{}", tr);
    assert_eq!(schema(&app), s0, "no table or index left behind");
    assert_eq!(table(&app, "_stored_computed"), k0);
    assert_eq!(table(&app, "_automation_settings"), a0);
}

#[test]
fn a_change_can_be_sent_as_edits_to_the_version_read_and_an_older_one_is_refused() {
    let mut app = app();
    let v = changes::current_version(&app.db);
    // the outline names each section and entity with its lines; a part is its text as written
    let o = route(&mut app, &build(), "GET", "/api/v1/contract?outline=1", "").unwrap().1;
    assert_eq!(o["version"], v);
    let parts: Vec<&str> = o["outline"].as_array().unwrap().iter().map(|p| p["part"].as_str().unwrap()).collect();
    for p in ["app", "roles", "entities", "Deal", "Task", "automations"] {
        assert!(parts.contains(&p), "{p} in {parts:?}");
    }
    let deal = route(&mut app, &build(), "GET", "/api/v1/contract?part=Deal", "").unwrap().1;
    let text = deal["text"].as_str().unwrap();
    assert!(text.starts_with("  Deal:\n") && text.contains("transitions:") && !text.contains("Task:"), "{text}");
    assert!(CONTRACT.contains(text), "a part is copied exactly");
    assert_eq!(route(&mut app, &build(), "GET", "/api/v1/contract?part=Nope", "").unwrap_err().0, 404);
    let whole = route(&mut app, &build(), "GET", "/api/v1/contract?cases=0", "").unwrap().1;
    assert!(whole.get("cases").is_none() && whole["contract"] == CONTRACT);
    // reading and proposing stay build-scope
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "GET", "/api/v1/contract?outline=1", "").unwrap_err().0, 403);
    let edit = json!([{"old": "      note: { type: text }\n", "new": "      note: { type: text }\n      source: { type: text }\n"}]);
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "POST", "/api/v1/changes", &json!({"edits": edit, "base_version": v, "summary": "x"}).to_string()).unwrap_err().0, 403);
    // refusals: no base, a base that is not live, text not found or found twice, both forms at once
    let refused = |app: &mut App, body: Value| route(app, &build(), "POST", "/api/v1/changes", &body.to_string()).unwrap_err();
    assert_eq!(refused(&mut app, json!({"edits": edit, "summary": "x"})).1, "base_version_required");
    let stale = refused(&mut app, json!({"edits": edit, "base_version": v - 1, "summary": "x"}));
    assert_eq!((stale.0, stale.1), (409, "stale_base"));
    assert_eq!(refused(&mut app, json!({"contract": CONTRACT.replace("Case tests", "Other"), "base_version": v + 1, "summary": "x"})).1, "stale_base", "the whole contract too");
    assert_eq!(refused(&mut app, json!({"edits": [{"old": "no such text", "new": ""}], "base_version": v, "summary": "x"})).1, "edit_not_found");
    assert_eq!(refused(&mut app, json!({"edits": [{"old": "type: text", "new": "type: text"}], "base_version": v, "summary": "x"})).1, "edit_not_unique");
    assert_eq!(refused(&mut app, json!({"edits": edit, "contract": CONTRACT, "base_version": v, "summary": "x"})).1, "invalid_edits");
    assert_eq!(refused(&mut app, json!({"edits": [], "base_version": v, "summary": "x"})).1, "invalid_edits");
    // a dry run stores nothing; the proposal holds the live contract with the edit applied
    let rep = route(&mut app, &build(), "POST", "/api/v1/changes/validate", &json!({"edits": edit, "base_version": v}).to_string()).unwrap().1;
    assert_ne!(rep["class"], "none", "{rep}");
    assert_eq!(route(&mut app, &build(), "GET", "/api/v1/changes", "").unwrap().1["items"].as_array().unwrap().len(), 0);
    let chg = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"edits": edit, "base_version": v, "summary": "a source"}).to_string()).unwrap().1;
    let full = route(&mut app, &build(), "GET", &format!("/api/v1/changes/{}", chg["id"].as_str().unwrap()), "").unwrap().1;
    assert_eq!(full["contract"].as_str().unwrap(), CONTRACT.replacen("      note: { type: text }\n", "      note: { type: text }\n      source: { type: text }\n", 1));
    assert_eq!(full["base_version"], v);
    // over MCP: get_contract with no arguments is the outline; propose_change takes edits
    let call = |app: &mut App, name: &str, args: Value| {
        let r = keelson_core::mcp::handle(app, &build(), &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
        (r["result"]["isError"] == json!(true), serde_json::from_str::<Value>(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap())
    };
    let (err, out) = call(&mut app, "get_contract", json!({}));
    assert!(!err && out["outline"].is_array() && out.get("contract").is_none(), "{out}");
    let (_, out) = call(&mut app, "get_contract", json!({"part": "Task"}));
    assert!(out["text"].as_str().unwrap().starts_with("  Task:"), "{out}");
    let (_, out) = call(&mut app, "get_contract", json!({"full": true}));
    assert!(out["contract"].is_string() && out.get("cases").is_none(), "{out}");
    let (err, out) = call(&mut app, "propose_change", json!({"summary": "a channel", "base_version": v, "edits": [{"old": "      amount: { type: number }\n", "new": "      amount: { type: number }\n      channel: { type: text }\n"}]}));
    assert!(!err && out["status"] == "proposed", "{out}");
    let (err, out) = call(&mut app, "validate_change", json!({"base_version": v - 1, "edits": edit}));
    assert!(err && out["code"] == "stale_base", "{out}");
}
