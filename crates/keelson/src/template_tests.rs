use crate::documents_tests::{workspace, workspace_on, T};
use crate::test_support::who;
use keelson_core::{changes, documents, import, params};
use serde_json::{json, Value};

const CONTRACT: &str = r##"
app: { name: certificates }
roles:
  sales: { title: Reader }
  manager: { title: Editor }
assets:
  seal: { kind: image, title: Official seal, use: documents }
  logo: { kind: image, title: Logo }
entities:
  Certificate:
    fields:
      name: { type: text }
      description: { type: text }
      staff_note: { type: text, read: [manager] }
      stage: { type: enum, values: [Draft, Issued], default: Draft }
    access:
      - { roles: [sales], allow: [read, update] }
      - { roles: [manager], allow: [all] }
    lifecycle:
      field: stage
      initial: Draft
      states: [Draft, Issued]
      transitions:
        - { name: issue, from: [Draft], to: Issued }
        - { name: revise, from: [Issued], to: Draft }
    documents:
      certificate:
        audience: customer
        freeze_on: issue
        layout_from: { entity: Design, source: source, where: "eligible", sort: -rank }
        page: { size: A5 }
        style: { color: "#ff0000", grid: true }
        layout: [{ text: "Fallback {name}" }]
      internal:
        freeze_on: issue
        layout_from: { entity: Design, source: source, where: "kind == 'internal' && stage == 'Published'", sort: -rank }
        layout: [{ text: "{staff_note}" }]
      plain:
        layout: [{ text: "Plain {name}" }]
  Group:
    fields:
      active: { type: bool }
  Design:
    fields:
      name: { type: text }
      kind: { type: text }
      source: { type: text }
      priority: { type: number }
      stage: { type: enum, values: [Draft, Published, Retired], default: Draft }
      trigger: { type: bool }
      group: { type: ref, entity: Group }
    computed:
      eligible: { type: bool, expr: "(kind == 'certificate' && stage == 'Published') || kind == 'immediate' || (kind == 'linked' && group.active == true)" }
      rank: { type: number, expr: "coalesce(priority, 0) + 1" }
    access:
      - { roles: [manager], allow: [all] }
    lifecycle:
      field: stage
      initial: Draft
      states: [Draft, Published, Retired]
      transitions:
        - { name: publish, from: [Draft], to: Published }
        - { name: retire, from: [Published], to: Retired }
    merge:
      roles: [manager]
      keep:
        set: { stage: "'Published'" }
      drop: delete
automations:
  publish_design:
    when: { entity: Design, changed: [trigger] }
    run_as: manager
    if: trigger
    do:
      - move: publish
"##;

const KEPT_ROLLUP_CONTRACT: &str = r##"
app: { name: Certificates }
entities:
  Certificate:
    fields:
      name: { type: text }
    documents:
      certificate:
        layout_from: { entity: Design, source: source, where: "votes == 1", sort: -votes }
        layout: [{ text: "Fallback {name}" }]
  Design:
    fields:
      source: { type: text }
    computed:
      votes: { type: number, rollup: { entity: Vote, via: design, op: count, store: true } }
  Vote:
    fields:
      design: { type: ref, entity: Design, required: true }
      number: { type: text, numbering: { pattern: "V-{seq:3}" } }
"##;

const DRAW_ERROR: &str = "this document's template is not valid; ask someone who manages templates";
const WRITE_ERROR: &str = "this change would put an invalid document template in use; ask someone who manages templates";
const CHANGE_ERROR: &str = "a document template in use would no longer be valid under this change; ask an admin to check it";

fn builder(t: &T) -> String {
    keelson_core::auth::create(&t.s.app.db, "layout-builder", keelson_core::auth::Scope::Build, &["sales".into()]).unwrap()
}

fn mcp(t: &mut T, key: &str, name: &str, arguments: Value) -> Value {
    let (status, out) = t.json(key, "POST", "/mcp", json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}
    }));
    assert_eq!(status, 200, "{out}");
    let answer = serde_json::from_str::<Value>(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    if out["result"]["isError"] == true { json!({"error": answer}) } else { answer }
}

fn redacted(result: (u16, Value), message: &str, secrets: &[&str]) {
    let (status, out) = result;
    assert_eq!(status, 422, "{out}");
    assert_eq!(out["error"]["message"], message, "{out}");
    assert_eq!(out["error"]["field"], Value::Null, "{out}");
    for secret in secrets {
        assert!(!out.to_string().contains(secret), "{out} disclosed {secret}");
    }
}

#[test]
fn documents_template_kept_rollup_write_and_refusal() {
    for no_undo in [false, true] {
        let mut t = workspace_on(KEPT_ROLLUP_CONTRACT, |d| std::rc::Rc::new(crate::filestore::LocalDir { dir: d.join("files") }), no_undo);
        let key = t.admin.clone();
        let cert = create(&mut t, "Certificate", json!({"name": "Exhibit"}));
        let good = create(&mut t, "Design", json!({"source": "layout: [{ text: 'Chosen {name}' }]"}));
        let bad = create(&mut t, "Design", json!({"source": "layout: ["}));
        assert!(html(&mut t, &key, &path(&cert)).contains("Fallback Exhibit"));

        let create_vote = |t: &mut T, design: &str| {
            t.json(&key, "POST", "/api/v1/records/Vote", json!({"design": design}))
        };
        invalid(create_vote(&mut t, &bad), "source", &[&bad, "YAML"]);
        let db = &t.s.app.db;
        for table in ["Vote", "_rollup_values", "_sequences"] {
            let count: i64 = db.query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), params![], |r| r.get(0)).unwrap();
            assert_eq!(count, 0, "{table}, no_undo={no_undo}");
        }
        assert!(html(&mut t, &key, &path(&cert)).contains("Fallback Exhibit"));

        let (status, vote) = create_vote(&mut t, &good);
        assert_eq!(status, 201, "{vote}");
        assert_eq!(vote["number"], "V-001");
        assert_eq!(keelson_core::stored_rollups::read(&t.s.app.db, "Design", &good, "votes"), 1_000_000);
        assert!(html(&mut t, &key, &path(&cert)).contains("Chosen Exhibit"));

        let vote_id = vote["id"].as_str().unwrap();
        invalid(patch(&mut t, "Vote", vote_id, json!({"design": bad})), "source", &[&bad, "YAML"]);
        let (_, saved) = t.json(&key, "GET", &format!("/api/v1/records/Vote/{vote_id}"), Value::Null);
        assert_eq!(saved["design"], good);
        assert_eq!(saved["version"], vote["version"]);
        let db = &t.s.app.db;
        assert_eq!(keelson_core::stored_rollups::read(db, "Design", &good, "votes"), 1_000_000);
        assert_eq!(keelson_core::stored_rollups::read(db, "Design", &bad, "votes"), 0);
    }
}

#[test]
fn documents_template_move_creates_refuses_a_broken_template() {
    let yaml = CONTRACT.replace(
        "- { name: issue, from: [Draft], to: Issued }",
        r#"- name: issue
          from: [Draft]
          to: Issued
          creates:
            - entity: Design
              data: { kind: "'immediate'", source: "'layout: ['" }"#,
    );
    let mut t = workspace(&yaml);
    let cert = certificate(&mut t);
    invalid(patch(&mut t, "Certificate", &cert, json!({"stage": "Issued"})), "source", &["the move issue could not make its Design", "YAML"]);
    let key = t.admin.clone();
    let (_, saved) = t.json(&key, "GET", &format!("/api/v1/records/Certificate/{cert}"), Value::Null);
    assert_eq!(saved["stage"], "Draft");
    assert_eq!(saved["version"], 1);
    for table in ["Design", "_documents"] {
        let count: i64 = t.s.app.db.query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), params![], |r| r.get(0)).unwrap();
        assert_eq!(count, 0, "{table}");
    }
}

#[test]
fn documents_template_approval_checks_the_proposed_kept_rollup() {
    let live = KEPT_ROLLUP_CONTRACT.replace("store: true", "store: true, where: \"false\"");
    let mut t = workspace(&live);
    let bad = create(&mut t, "Design", json!({"source": "layout: ["}));
    let pending = changes::propose(&t.s.app.db, &t.s.app.contract, KEPT_ROLLUP_CONTRACT, "Count votes", "root", "test").unwrap();
    create(&mut t, "Vote", json!({"design": bad}));
    let db = &t.s.app.db;
    let error = changes::approve(db, &t.s.app.contract_path, pending["id"].as_str().unwrap(), "root").unwrap_err();
    assert_eq!(error.0, 422, "{error:?}");
    assert!(error.2.contains(&bad), "{error:?}");
    assert_eq!(changes::current_version(db), 1);
    assert_eq!(keelson_core::stored_rollups::read(db, "Design", &bad, "votes"), 0);
}

#[test]
fn documents_template_kept_rollup_reaches_import_merge_and_case_givens() {
    let yaml = KEPT_ROLLUP_CONTRACT.replace(
        "  Design:\n",
        "  Design:\n    merge: { roles: [editor], drop: delete }\n",
    ).replace("entities:\n", "roles: { editor: { title: Editor } }\nentities:\n");
    let mut t = workspace(&yaml);
    let bad = create(&mut t, "Design", json!({"source": "layout: ["}));
    let good = create(&mut t, "Design", json!({"source": "layout: [{ text: Good }]"}));
    let vote = create(&mut t, "Vote", json!({"design": good}));
    let db = &t.s.app.db;
    let contract = &t.s.app.contract;
    let imported = json!({"entity": "Vote", "id": "imported-vote", "data": {"design": bad}});
    let errors = import::run(db, contract, None, &|_| unreachable!(), &imported.to_string(), &Default::default()).unwrap_err();
    assert!(errors.join("\n").contains(&bad), "{errors:?}");
    assert!(keelson_core::get_one(db, "Vote", "imported-vote").is_err());

    let actor = keelson_core::auth::Actor { roles: vec!["editor".into()], ..crate::test_support::root() };
    let (_, plan) = keelson_core::merge::run(db, contract, &actor, "Design", &bad, &json!({"drop": good}).to_string()).unwrap();
    let err = keelson_core::merge::run(
        db, contract, &actor, "Design", &bad, &json!({"drop": good, "confirm_token": plan["confirm_token"]}).to_string(),
    ).unwrap_err();
    assert_eq!((err.0, err.3.as_deref()), (422, Some("source")));
    assert_eq!(keelson_core::get_one(db, "Vote", &vote).unwrap()["design"], good);
    assert_eq!(keelson_core::stored_rollups::read(db, "Design", &good, "votes"), 1_000_000);
    assert_eq!(keelson_core::stored_rollups::read(db, "Design", &bad, "votes"), 0);

    keelson_core::cases::set_scratch(crate::scratch_db);
    let case = json!({
        "name": "Broken matching template in given rows",
        "given": {"Design": [{"id": "bad", "source": "layout: ["}], "Vote": [{"id": "vote", "design": "bad"}]},
        "when": {"create": {"entity": "Certificate", "data": {"name": "Example"}}},
        "expect": {"count": {"Certificate": 1}}
    });
    let result = keelson_core::cases::run(contract, &case);
    assert_eq!(result["passed"], false, "{result}");
    assert!(result["failures"][0].as_str().unwrap().contains("given: template Design `bad`"), "{result}");
}

fn create(t: &mut T, entity: &str, body: Value) -> String {
    let key = t.admin.clone();
    let (status, result) = t.json(&key, "POST", &format!("/api/v1/records/{entity}"), body);
    assert_eq!(status, 201, "{result}");
    result["id"].as_str().unwrap().into()
}

fn certificate(t: &mut T) -> String {
    create(
        t,
        "Certificate",
        json!({"name": "Exhibit", "description": "On display", "staff_note": "Private note"}),
    )
}

fn design(t: &mut T, kind: &str, priority: i32, source: &str) -> String {
    create(
        t,
        "Design",
        json!({"name": "Design source", "kind": kind, "priority": priority, "source": source}),
    )
}

fn patch(t: &mut T, entity: &str, id: &str, data: Value) -> (u16, Value) {
    let key = t.admin.clone();
    t.json(&key, "PATCH", &format!("/api/v1/records/{entity}/{id}"), data)
}

fn publish(t: &mut T, id: &str) -> Value {
    let (status, out) = patch(t, "Design", id, json!({"stage": "Published"}));
    assert_eq!(status, 200, "{out}");
    out
}

fn path(id: &str) -> String {
    format!("/api/v1/documents/Certificate/{id}/certificate")
}

fn html(t: &mut T, key: &str, path: &str) -> String {
    let r = t.call(key, "GET", path, vec![], &[]);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    String::from_utf8(r.body).unwrap()
}

fn invalid(result: (u16, Value), field: &str, details: &[&str]) {
    let (status, out) = result;
    assert_eq!(status, 422, "{out}");
    assert_eq!(out["error"]["field"], field, "{out}");
    let msg = out["error"]["message"].as_str().unwrap();
    for detail in details {
        assert!(msg.contains(detail), "{msg:?} should contain {detail:?}");
    }
}

#[test]
fn documents_template_contract_checks_the_selector_and_fallback() {
    changes::parse_and_check(CONTRACT).unwrap();
    for (from, to, message) in [
        ("entity: Design, source:", "entity: Missing, source:", "layout_from.entity"),
        (
            "source: source, where: \"eligible\"",
            "source: priority, where: \"eligible\"",
            "stored text field",
        ),
        ("where: \"eligible\"", "where: \"name ==\" ", "does not parse"),
        ("where: \"eligible\"", "where: \"missing == 1\"", "not a field of Design"),
        ("where: \"eligible\"", "where: \"name.value\"", "own fields"),
        ("where: \"eligible\"", "where: \"unknown() \"", "unknown function"),
        ("where: \"eligible\", ", "", "layout_from.where"),
        ("sort: -rank", "sort: -missing", "layout_from.sort"),
        ("sort: -rank", "sort: -rank, extra: true", "unknown option"),
        ("        layout: [{ text: \"Fallback {name}\" }]\n", "", "needs a fallback layout"),
        (
            "        layout: [{ text: \"Fallback {name}\" }]",
            "        template: '<p>HTML</p>'\n        layout: [{ text: \"Fallback {name}\" }]",
            "cannot be used with an HTML template",
        ),
    ] {
        let errors = changes::parse_and_check(&CONTRACT.replacen(from, to, 1)).unwrap_err().join("\n");
        assert!(errors.contains(message), "{errors} should contain {message}");
    }
}

#[test]
fn documents_template_fallback_computed_matching_and_newest() {
    let mut t = workspace(CONTRACT);
    let cert = certificate(&mut t);
    let url = path(&cert);
    let reader = t.sales.clone();
    let editor = t.manager.clone();
    let baseline = html(&mut t, &reader, &url);
    assert!(baseline.contains("Fallback Exhibit") && baseline.contains("#ff0000"));
    assert!(baseline.contains("419.5pt 595.3pt"));
    let first = design(&mut t, "certificate", 10, "layout: [{ text: 'First {name}' }]");
    let second = design(
        &mut t,
        "certificate",
        20,
        "page: { size: Letter }\nstyle: { gap: 2mm }\nlayout: [{ text: 'Newest {name}' }]",
    );
    assert_eq!(html(&mut t, &reader, &url), baseline);
    // Publish in the opposite order to show that the configured sort chooses it.
    publish(&mut t, &second);
    publish(&mut t, &first);
    let paper = html(&mut t, &reader, &url);
    assert_eq!(paper, html(&mut t, &editor, &url));
    assert!(paper.contains("Newest Exhibit") && paper.contains("612.0pt 792.0pt") && !paper.contains("#ff0000"));
    assert_eq!(
        t.json(&reader, "GET", &format!("/api/v1/records/Design/{second}"), Value::Null).0,
        404
    );
    let (_, data) = t.json(&reader, "GET", &format!("{url}?format=json"), Value::Null);
    assert!(data["doc"].get("template").is_none(), "{data}");
    assert!(!data.to_string().contains(&second));
    let (_, data) = t.json(&editor, "GET", &format!("{url}?format=json"), Value::Null);
    assert_eq!(data["doc"]["template"], json!({"entity": "Design", "id": second, "version": 2}));
    assert!(!data.to_string().contains("Design source"));
    assert_eq!(patch(&mut t, "Design", &second, json!({"stage": "Retired"})).0, 200);
    let paper = html(&mut t, &reader, &url);
    assert!(paper.contains("First Exhibit") && !paper.contains("#ff0000"));
    assert!(paper.contains("595.3pt 841.9pt"));
}

#[test]
fn documents_templates_published_in_the_same_second_sort_by_updated_at() {
    let yaml = CONTRACT.replace("sort: -rank", "sort: -updated_at");
    let mut t = workspace(&yaml);
    let admin = t.admin.clone();
    let at = 1_795_982_400_000;
    let publish = |t: &mut T, time, id: &str| {
        keelson_core::set_time(Some(time));
        let (status, out) = patch(t, "Design", id, json!({"stage": "Published"}));
        assert_eq!(status, 200, "{out}");
        out
    };
    let later = design(&mut t, "certificate", 1, "layout: [{ text: Later }]");
    let earlier = design(&mut t, "certificate", 1, "layout: [{ text: Earlier }]");
    publish(&mut t, at + 100, &earlier);
    publish(&mut t, at + 200, &later);
    for id in [&earlier, &later] {
        let (status, uses) = t.json(&admin, "GET",
            &format!("/api/v1/documents?entity=Design&template={id}"), Value::Null);
        assert_eq!(status, 200, "{uses}");
        assert_eq!(uses["items"][0]["current"]["id"], later, "{uses}");
    }
    keelson_core::set_time(None);
}

#[test]
fn documents_template_table_where_checks_the_contract_and_template_writes() {
    let yaml = CONTRACT.replace(
        "        layout: [{ text: \"Fallback {name}\" }]",
        "        lines: { entity: Item, via: certificate }\n        layout: [{ table: { rows: lines, where: 'selected', columns: [{ value: name }] } }]",
    );
    let yaml = yaml.replace("  Group:", r#"  Item:
    fields:
      certificate: { type: ref, entity: Certificate }
      name: { type: text }
      quantity: { type: number }
      internal_rate: { type: number, read: [manager] }
      reader_visible: { type: bool }
    computed:
      selected: { type: bool, expr: "quantity > 0" }
      hidden_choice: { type: bool, expr: "internal_rate > 0" }
    access:
      - { roles: [sales], allow: [read], where: "reader_visible == true" }
      - { roles: [manager], allow: [all] }
  Group:"#);
    let mut t = workspace(&yaml);
    for (filter, diagnostic) in [
        ("absent", "is not a field of Item"),
        ("description", "is not a field of Item"),
        ("internal_rate > 0", "not shown to a customer"),
        ("hidden_choice", "not shown to a customer"),
        ("doc.final", "must be a line field"),
        ("count(Item, name, 'Example') > 0", "record lookups are not allowed"),
        ("quantity >", "table.where:"),
    ] {
        let changed = yaml.replace("where: 'selected'", &format!("where: {filter:?}"));
        let errors = changes::parse_and_check(&changed).unwrap_err().join("\n");
        assert!(errors.contains("table.where") && errors.contains(diagnostic), "{errors}");
        let source = format!("layout: [{{ table: {{ rows: lines, where: {filter:?}, columns: [{{ value: name }}] }} }}]");
        let id = design(&mut t, "certificate", 1, &source);
        invalid(patch(&mut t, "Design", &id, json!({"stage": "Published"})), "source", &["table.where", diagnostic]);
    }
    let id = design(&mut t, "certificate", 1, "layout: [{ table: { rows: lines, where: selected, columns: [{ value: name }] } }]");
    assert_eq!(patch(&mut t, "Design", &id, json!({"stage": "Published"})).0, 200);
    let cert = certificate(&mut t);
    for (name, quantity, visible) in [("Visible item", 3, true), ("Hidden item", 3, false), ("Filtered item", 0, true)] {
        create(&mut t, "Item", json!({"certificate": cert, "name": name, "quantity": quantity, "reader_visible": visible}));
    }
    let sales = t.sales.clone();
    let manager = t.manager.clone();
    let reader_page = html(&mut t, &sales, &path(&cert));
    let manager_page = html(&mut t, &manager, &path(&cert));
    assert!(reader_page.contains("Visible item") && !reader_page.contains("Hidden item"), "{reader_page}");
    assert!(manager_page.contains("Hidden item") && !manager_page.contains("Filtered item"), "{manager_page}");
}

#[test]
fn documents_template_work_order_renders_and_keeps_its_task_table() {
    let mut t = workspace(r#"
app: { name: maintenance }
entities:
  WorkOrder:
    fields:
      site: { type: text }
      progress: { type: enum, values: [Queued, Dispatched], default: Queued }
    lifecycle:
      field: progress
      initial: Queued
      states: [Queued, Dispatched]
      transitions:
        - { name: dispatch, from: [Queued], to: Dispatched }
    documents:
      job_sheet:
        freeze_on: dispatch
        lines: { entity: Task, via: order, sort: sequence }
        layout_from: { entity: SheetRevision, source: blueprint, where: "availability == 'Live'", sort: -edition }
        layout: [{ text: "Standard job sheet for {site}" }]
  Task:
    fields:
      order: { type: ref, entity: WorkOrder }
      sequence: { type: number }
      instruction: { type: text }
  SheetRevision:
    fields:
      blueprint: { type: text }
      edition: { type: number }
      availability: { type: enum, values: [Proposed, Live, Withdrawn], default: Proposed }
    lifecycle:
      field: availability
      initial: Proposed
      states: [Proposed, Live, Withdrawn]
      transitions:
        - { name: activate, from: [Proposed], to: Live }
        - { name: withdraw, from: [Live], to: Withdrawn }
"#);
    let admin = t.admin.clone();
    let order = create(&mut t, "WorkOrder", json!({"site": "Pump house"}));
    for (sequence, instruction) in [(2, "Replace filter"), (1, "Inspect valve")] {
        create(&mut t, "Task", json!({"order": order, "sequence": sequence, "instruction": instruction}));
    }
    let url = format!("/api/v1/documents/WorkOrder/{order}/job_sheet");
    let blueprint = "layout:\n  - text: 'Crew job sheet for {site}'\n  - table:\n      rows: lines\n      columns:\n        - { title: Task instructions, value: instruction }";
    let first = create(&mut t, "SheetRevision", json!({"blueprint": blueprint, "edition": 1}));
    assert!(html(&mut t, &admin, &url).contains("Standard job sheet for Pump house"));
    assert_eq!(patch(&mut t, "SheetRevision", &first, json!({"availability": "Live"})).0, 200);
    let previous = html(&mut t, &admin, &url);
    assert!(previous.contains("Crew job sheet for Pump house") && previous.contains("Task instructions"));
    assert!(previous.find("Inspect valve").unwrap() < previous.find("Replace filter").unwrap(), "{previous}");

    let second = create(
        &mut t,
        "SheetRevision",
        json!({"blueprint": blueprint.replace("Crew", "Field"), "edition": 2}),
    );
    let (status, published) = patch(&mut t, "SheetRevision", &second, json!({"availability": "Live"}));
    assert_eq!(status, 200, "{published}");
    assert!(html(&mut t, &admin, &url).contains("Field job sheet for Pump house"));

    assert_eq!(patch(&mut t, "WorkOrder", &order, json!({"progress": "Dispatched"})).0, 200);
    let kept = html(&mut t, &admin, &format!("{url}?version=1"));
    assert!(kept.contains("Field job sheet for Pump house") && kept.contains("Inspect valve") && kept.contains("Replace filter"));
    let (status, data) = t.json(&admin, "GET", &format!("{url}?version=1&format=json"), Value::Null);
    assert_eq!(status, 200, "{data}");
    assert_eq!(data["doc"]["final"], true);
    assert_eq!(
        data["doc"]["template"],
        json!({"entity": "SheetRevision", "id": second, "version": published["version"]})
    );

    assert_eq!(patch(&mut t, "SheetRevision", &second, json!({"availability": "Withdrawn"})).0, 200);
    assert_eq!(html(&mut t, &admin, &format!("{url}?preview=1")), previous);
    assert_eq!(html(&mut t, &admin, &format!("{url}?version=1")), kept);
}

#[test]
fn documents_template_draft_refusals_and_filtered_preview() {
    let mut t = workspace(CONTRACT);
    let cert = certificate(&mut t);
    let url = path(&cert);
    let admin = t.admin.clone();
    let reader = t.sales.clone();
    let bad = design(&mut t, "certificate", 3, "audience: internal\nlines: {}\nfilename: free\nfreeze_on: issue\nlayout:\n  - text: '{staff_note} {missing}'\n  - image: { asset: missing_asset }\n  - unknown_block: true");
    let messages = [
        "audience",
        "lines",
        "filename",
        "freeze_on",
        "staff_note",
        "missing",
        "missing_asset",
        "unknown_block",
    ];
    invalid(patch(&mut t, "Design", &bad, json!({"stage": "Published"})), "source", &messages);
    let query = format!("{url}?template={bad}");
    for format in ["html", "pdf", "json"] {
        invalid(
            t.json(&admin, "GET", &format!("{query}&format={format}"), Value::Null),
            "source",
            &messages,
        );
    }
    assert_eq!(t.json(&reader, "GET", &format!("{query}&format=json"), Value::Null).0, 404);
    assert_eq!(
        t.json(&admin, "GET", &format!("{url}?template={cert}&format=json"), Value::Null).0,
        404
    );
    assert_eq!(
        t.json(
            &admin,
            "GET",
            &format!("/api/v1/documents/Certificate/missing/certificate?template={bad}&format=json"),
            Value::Null
        )
        .0,
        404
    );
    invalid(
        t.json(&admin, "GET", &format!("{query}&version=1&format=json"), Value::Null),
        "template",
        &["version"],
    );
    invalid(
        t.json(
            &admin,
            "GET",
            &format!("/api/v1/documents/Certificate/{cert}/plain?template={bad}&format=json"),
            Value::Null,
        ),
        "template",
        &["no layout_from"],
    );
    assert_eq!(patch(&mut t, "Design", &bad, json!({"source": "layout: ["})).0, 200);
    invalid(
        t.json(&admin, "GET", &format!("{query}&format=pdf"), Value::Null),
        "source",
        &["YAML"],
    );
    assert_eq!(patch(&mut t, "Design", &bad, json!({"source": "style: { size: 9 }"})).0, 200);
    invalid(
        t.json(&admin, "GET", &format!("{query}&format=json"), Value::Null),
        "source",
        &["layout: must be a list"],
    );
    assert_eq!(
        patch(&mut t, "Design", &bad, json!({"source": "layout: [{ text: 'Preview {name}' }]"})).0,
        200
    );
    let (status, data) = t.json(&admin, "GET", &format!("{query}&format=json"), Value::Null);
    assert_eq!(status, 200, "{data}");
    assert!(data["record"].get("staff_note").is_none());
    assert_eq!(data["doc"]["final"], false);
    assert_eq!(data["doc"]["version"], Value::Null);
    assert!(html(&mut t, &admin, &query).contains("Preview Exhibit"));
    let count: i64 =
        t.s.app
            .db
            .query_row("SELECT COUNT(*) FROM _documents", params![], |r| r.get(0))
            .unwrap();
    assert_eq!(count, 0);
}

fn template_uses(t: &mut T, key: &str, entity: &str, id: &str) -> (u16, Value) {
    let (status, rest) = t.json(key, "GET", &format!("/api/v1/documents?template={id}&entity={entity}"), Value::Null);
    assert_eq!(mcp(t, key, "list_documents", json!({"entity": entity, "template": id})), rest);
    (status, rest)
}

#[test]
fn documents_template_use_list_on_rest_and_mcp() {
    let contract = CONTRACT.replace(
        "    access:\n      - { roles: [manager], allow: [all] }\n",
        "    access:\n      - { roles: [manager], allow: [all] }\n      - { roles: [sales], allow: [read], where: \"priority > 1\" }\n",
    ).replace("  Group:\n", r#"  RestrictedSheet:
    fields:
      name: { type: text }
    access:
      - { roles: [manager], allow: [all] }
    documents:
      sheet:
        layout_from: { entity: Design, source: source, where: "eligible || (kind == 'uncatalogued' && stage == 'Published')", sort: -rank }
        layout: [{ text: '{name}' }]
  Group:
"#);
    let mut t = workspace(&contract);
    let admin = t.admin.clone();
    let reader = t.sales.clone();
    let current = design(&mut t, "certificate", 1, "layout: [{ text: '{name}' }]");
    let draft = design(&mut t, "certificate", 2, "filename: unused\nlayout: [{ text: '{unknown}' }, { bad_block: true }]");
    publish(&mut t, &current);
    let (status, out) = template_uses(&mut t, &admin, "Design", &current);
    assert_eq!(status, 200, "{out}");
    let items = out["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], json!({"entity": "Certificate", "doc": "certificate", "title": "Certificate",
        "document_title": "certificate", "in_use": true, "valid": true, "errors": [],
        "current": {"id": current, "version": 2}}));
    assert_eq!(items[1]["entity"], "RestrictedSheet");
    assert_eq!(items[1]["in_use"], true);

    let (status, out) = template_uses(&mut t, &reader, "Design", &draft);
    assert_eq!(status, 200, "{out}");
    let items = out["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["doc"], "certificate");
    assert_eq!(items[0]["current"], Value::Null);
    assert_eq!(items[0]["in_use"], false);
    assert_eq!(items[0]["valid"], false);
    let errors = items[0]["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 3, "{errors:?}");
    for message in ["filename", "unknown", "bad_block"] {
        assert!(errors.iter().any(|e| e.as_str().unwrap().contains(message)), "{errors:?}");
    }

    let internal = design(&mut t, "internal", 2, "layout: [{ text: '{staff_note}' }]");
    let (status, out) = template_uses(&mut t, &reader, "Design", &internal);
    assert_eq!(status, 200, "{out}");
    let items = out["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["doc"], "internal");
    assert_eq!(items[0]["in_use"], false);
    assert_eq!(items[0]["valid"], true);

    let uncatalogued = design(&mut t, "uncatalogued", 2, "layout: [{ text: '{name}' }]");
    let (status, out) = template_uses(&mut t, &reader, "Design", &uncatalogued);
    assert_eq!(status, 200, "{out}");
    let items = out["items"].as_array().unwrap();
    assert_eq!(items.iter().map(|row| row["doc"].as_str().unwrap()).collect::<Vec<_>>(), ["certificate", "internal"]);

    let cert = certificate(&mut t);
    for (key, entity, id) in [(&reader, "Design", current.as_str()), (&admin, "Design", "missing"), (&admin, "Certificate", cert.as_str())] {
        let (status, out) = template_uses(&mut t, key, entity, id);
        assert_eq!(status, 404, "{out}");
        assert_eq!(out["error"]["code"], "not_found");
    }

    let mut hidden = workspace(&contract.replace("source: { type: text }", "source: { type: text, read: [manager] }"));
    let draft = design(&mut hidden, "certificate", 2, "layout: [{ private_block: true }]");
    let reader = hidden.sales.clone();
    let (status, out) = hidden.json(&reader, "GET", &format!("/api/v1/records/Design/{draft}"), Value::Null);
    assert_eq!(status, 200, "{out}");
    assert!(out.get("source").is_none());
    let (status, out) = template_uses(&mut hidden, &reader, "Design", &draft);
    assert_eq!(status, 404, "{out}");
    assert_eq!(out["error"]["code"], "not_found");
    assert!(!out.to_string().contains("private_block"));
}

#[test]
fn documents_template_use_list_refuses_to_disclose_hidden_where_or_sort_fields() {
    for field in ["kind", "priority"] {
        let contract = CONTRACT.replace(
            "    access:\n      - { roles: [manager], allow: [all] }\n",
            "    access:\n      - { roles: [manager], allow: [all] }\n      - { roles: [sales], allow: [read] }\n",
        );
        let (kind, ty) = if field == "kind" { ("kind", "text") } else { ("priority", "number") };
        let contract = contract.replace(&format!("{kind}: {{ type: {ty} }}"), &format!("{kind}: {{ type: {ty}, read: [manager] }}"));
        let mut t = workspace(&contract);
        let sales = t.sales.clone();
        let manager = t.manager.clone();
        let certificate = design(&mut t, "certificate", 1, "layout: [{ text: '{name}' }]");
        publish(&mut t, &certificate);
        let internal = design(&mut t, "internal", 2, "layout: [{ private_block: true }]");
        let (status, selected) = template_uses(&mut t, &sales, "Design", &certificate);
        assert_eq!(status, 200, "{selected}");
        assert_eq!(template_uses(&mut t, &sales, "Design", &internal), (200, selected.clone()));
        let items = selected["items"].as_array().unwrap();
        assert_eq!(items.iter().map(|item| item["doc"].as_str().unwrap()).collect::<Vec<_>>(), ["certificate", "internal"]);
        for item in items {
            assert_eq!(item["in_use"], Value::Null);
            assert_eq!(item["valid"], Value::Null);
            assert_eq!(item["current"], Value::Null);
            assert_eq!(item["errors"], json!([]));
        }
        let (_, selected) = template_uses(&mut t, &manager, "Design", &certificate);
        assert_eq!(selected["items"][0]["in_use"], true);
        let (_, draft) = template_uses(&mut t, &manager, "Design", &internal);
        assert_eq!(draft["items"][0]["valid"], false);
        assert!(draft["items"][0]["errors"].to_string().contains("private_block"));
    }
}

#[test]
fn documents_template_use_list_without_a_lifecycle_on_rest_and_mcp() {
    let mut t = workspace(r#"
app: { name: Notices }
entities:
  Notice:
    fields:
      name: { type: text }
    documents:
      bulletin:
        layout_from: { entity: Pattern, source: source, where: "kind == 'bulletin'", sort: id }
        layout: [{ text: '{name}' }]
      memo:
        layout_from: { entity: Pattern, source: source, where: "kind == 'memo'", sort: id }
        layout: [{ text: '{name}' }]
  Pattern:
    fields:
      kind: { type: text }
      source: { type: text }
"#);
    let admin = t.admin.clone();
    for (kind, expected) in [("memo", vec!["memo"]), ("unassigned", vec!["bulletin", "memo"])] {
        let id = create(&mut t, "Pattern", json!({"kind": kind, "source": "layout: [{ text: '{name}' }]"}));
        let (status, out) = template_uses(&mut t, &admin, "Pattern", &id);
        assert_eq!(status, 200, "{out}");
        let items = out["items"].as_array().unwrap();
        assert_eq!(items.iter().map(|row| row["doc"].as_str().unwrap()).collect::<Vec<_>>(), expected);
        assert!(items.iter().all(|row| row["valid"] == true && row["in_use"] == (kind == "memo")));
    }
}

#[test]
fn documents_template_preview_requires_source_field_read_access() {
    let contract = CONTRACT
        .replace("source: { type: text }", "source: { type: text, read: [manager] }")
        .replace(
            "    access:\n      - { roles: [manager], allow: [all] }\n",
            "    access:\n      - { roles: [manager], allow: [all] }\n      - { roles: [sales], allow: [read] }\n",
        );
    let mut t = workspace(&contract);
    let cert = certificate(&mut t);
    let url = path(&cert);
    let admin = t.admin.clone();
    let reader = t.sales.clone();
    let valid = design(&mut t, "certificate", 1, "layout: [{ text: 'PrivateLayoutText {name}' }]");
    let broken = design(&mut t, "certificate", 2, "layout: [{ private_unknown_block: yes }]");
    publish(&mut t, &valid);
    assert!(html(&mut t, &reader, &url).contains("PrivateLayoutText Exhibit"));
    assert!(html(&mut t, &admin, &format!("{url}?template={valid}")).contains("PrivateLayoutText Exhibit"));
    invalid(
        t.json(&admin, "GET", &format!("{url}?template={broken}&format=json"), Value::Null),
        "source",
        &["private_unknown_block"],
    );

    for (id, source_text) in [(&valid, "PrivateLayoutText"), (&broken, "private_unknown_block")] {
        let (status, record) = t.json(&reader, "GET", &format!("/api/v1/records/Design/{id}"), Value::Null);
        assert_eq!(status, 200, "{record}");
        assert!(record.get("source").is_none(), "{record}");
        let error = json!({"code": "not_found", "message": format!("Design `{id}` not found"), "field": null});
        for format in ["html", "pdf", "json"] {
            let (status, out) = t.json(&reader, "GET", &format!("{url}?template={id}&format={format}"), Value::Null);
            assert_eq!(status, 404, "{out}");
            assert!(!out.to_string().contains(source_text), "{out}");
            assert_eq!(out, json!({"error": error}));
        }
        let (status, out) = t.json(&reader, "POST", "/mcp", json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                "name": "get_document", "arguments": {"entity": "Certificate", "id": cert, "document": "certificate", "template": id}
            }
        }));
        assert_eq!(status, 200, "{out}");
        assert!(!out.to_string().contains(source_text), "{out}");
        assert_eq!(out["result"], json!({"isError": true, "content": [{"type": "text", "text": error.to_string()}]}));
    }
}

#[test]
fn documents_template_broken_selected_layout_fails_loudly() {
    let mut t = workspace(&CONTRACT.replace(
        "layout: [{ text: \"Plain {name}\" }]",
        "layout: [{ image: { asset: logo } }]",
    ));
    let cert = certificate(&mut t);
    let admin = t.admin.clone();
    let reader = t.sales.clone();
    let selected = design(&mut t, "certificate", 5, "layout: [{ text: Valid }]");
    publish(&mut t, &selected);
    let raw = json!({"stage": "Published", "kind": "certificate", "source": "layout: [{ private_block: yes }, { text: '{private_field}' }]"});
    t.s.app
        .db
        .execute("UPDATE Design SET data = ?1 WHERE id = ?2", params![raw.to_string(), selected])
        .unwrap();
    let secrets = [&selected[..], "private_block", "private_field", "\"source\""];
    for format in ["html", "pdf", "json"] {
        let path = format!("{}?format={format}", path(&cert));
        invalid(t.json(&admin, "GET", &path, Value::Null), "source", &secrets[..3]);
        redacted(t.json(&reader, "GET", &path, Value::Null), DRAW_ERROR, &secrets);
    }
    for tool in ["get_document", "get_document_data"] {
        let args = json!({"entity": "Certificate", "id": cert, "document": "certificate"});
        invalid((422, mcp(&mut t, &admin, tool, args.clone())), "source", &secrets[..3]);
        redacted((422, mcp(&mut t, &reader, tool, args)), DRAW_ERROR, &secrets);
    }
    let record = format!("/api/v1/records/Certificate/{cert}");
    invalid(t.json(&admin, "PATCH", &record, json!({"stage": "Issued"})), "source", &secrets[..3]);
    redacted(t.json(&reader, "PATCH", &record, json!({"stage": "Issued"})), WRITE_ERROR, &secrets);
    let (status, assets) = t.json(&reader, "GET", "/api/v1/assets", Value::Null);
    assert_eq!(status, 200, "{assets}");
    assert_eq!(assets["unresolved"], json!(["Certificate.certificate"]));
    assert_eq!(assets["items"].as_array().unwrap().len(), 2);
    let logo = assets["items"].as_array().unwrap().iter().find(|a| a["name"] == "logo").unwrap();
    assert_eq!(logo["used_by"], json!(["Certificate.plain"]));
    for secret in secrets {
        assert!(!assets.to_string().contains(secret), "{assets}");
    }
    assert_eq!(
        patch(
            &mut t,
            "Design",
            &selected,
            json!({"source": "layout: [{ image: { asset: seal } }]"})
        )
        .0,
        200
    );
    let r = t.call(&admin, "GET", &format!("{}?format=pdf", path(&cert)), vec![], &[]);
    assert_eq!(r.status, 422);
    let message = String::from_utf8_lossy(&r.body);
    assert!(
        message.contains(&selected) && message.contains("has not been uploaded"),
        "{message}"
    );
    redacted(
        t.json(&reader, "GET", &format!("{}?format=pdf", path(&cert)), Value::Null),
        DRAW_ERROR,
        &[&selected, "seal", "has not been uploaded"],
    );
    redacted(t.json(&reader, "PATCH", &record, json!({"stage": "Issued"})), WRITE_ERROR, &[&selected, "seal"]);
}

#[test]
fn documents_template_kept_bytes_and_provenance_follow_access() {
    let mut t = workspace(CONTRACT);
    let cert = certificate(&mut t);
    let admin = t.admin.clone();
    let reader = t.sales.clone();
    let first = design(&mut t, "certificate", 1, "layout: [{ text: 'Original {name}' }]");
    let internal = design(&mut t, "internal", 1, "layout: [{ text: '{staff_note}' }]");
    publish(&mut t, &first);
    publish(&mut t, &internal);
    let issued_as_reader = t.json(
        &reader,
        "PATCH",
        &format!("/api/v1/records/Certificate/{cert}"),
        json!({"stage": "Issued"}),
    );
    // The public document can be issued by this reader. Revert and issue as
    // the owner so the kept internal document actually contains the staff field.
    assert_eq!(issued_as_reader.0, 200, "{}", issued_as_reader.1);
    assert_eq!(patch(&mut t, "Certificate", &cert, json!({"stage": "Draft"})).0, 200);
    assert_eq!(patch(&mut t, "Certificate", &cert, json!({"stage": "Issued"})).0, 200);
    let url = path(&cert);
    let issued_query = format!("{url}?format=pdf&version=2");
    let issued = t.call(&admin, "GET", &issued_query, vec![], &[]);
    assert_eq!(issued.status, 200);
    let next = design(&mut t, "certificate", 2, "layout: [{ text: 'Replacement {name}' }]");
    publish(&mut t, &next);
    let (status, meta) = t.json(&reader, "GET", &format!("/api/v1/documents/Certificate/{cert}"), Value::Null);
    assert_eq!(status, 200, "{meta}");
    let version = |doc: &str| meta["items"].as_array().unwrap().iter().find(|item| item["name"] == doc).unwrap()["versions"][1].clone();
    assert_eq!(version("certificate")["may_open"], true);
    assert!(version("certificate").get("template").is_none());
    let (_, admin_meta) = t.json(&admin, "GET", &format!("/api/v1/documents/Certificate/{cert}"), Value::Null);
    assert_eq!(admin_meta["items"][0]["versions"][1]["template"], json!({"entity": "Design", "id": first, "version": 2}));
    assert_eq!(version("internal")["may_open"], false);
    assert!(version("internal").get("template").is_none());
    let (status, out) = t.json(
        &reader,
        "GET",
        &format!("/api/v1/documents/Certificate/{cert}/internal?version=2&format=json"),
        Value::Null,
    );
    assert_eq!(status, 403, "{out}");
    let (_, files) = t.json(&reader, "GET", "/api/v1/files", Value::Null);
    assert!(files["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["doc"] == "certificate" && item.get("template").is_none()));
    assert!(!files.to_string().contains(&first));
    let (_, admin_files) = t.json(&admin, "GET", "/api/v1/files", Value::Null);
    assert!(admin_files["items"].as_array().unwrap().iter().any(|item| item["doc"] == "certificate" && item["template"]["id"] == first));
    assert!(!files["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["doc"] == "internal" && item["version"] == 2));
    let after = t.call(&reader, "GET", &issued_query, vec![], &[]);
    assert_eq!(issued.body, after.body);
    assert_eq!(patch(&mut t, "Certificate", &cert, json!({"stage": "Draft"})).0, 200);
    assert_eq!(patch(&mut t, "Certificate", &cert, json!({"stage": "Issued"})).0, 200);
    let (_, current) = t.json(&reader, "GET", &format!("{url}?format=json"), Value::Null);
    assert!(current["doc"].get("template").is_none());
    let doc = mcp(&mut t, &reader, "get_document_data", json!({"entity": "Certificate", "id": cert, "document": "certificate"}));
    assert!(doc["doc"].get("template").is_none());
    assert!(!doc.to_string().contains(&next));
    let (_, current) = t.json(&admin, "GET", &format!("{url}?format=json"), Value::Null);
    assert_eq!(current["doc"]["template"]["id"], next);
    assert_eq!(t.call(&reader, "GET", &issued_query, vec![], &[]).body, issued.body);
}

#[test]
fn documents_template_image_paths_control_issue_and_access_after_replacement() {
    let contract = CONTRACT
        .replacen(
            "      description: { type: text }",
            "      description: { type: text }\n      group: { type: ref, entity: Group }",
            1,
        )
        .replacen(
            "      active: { type: bool }",
            "      active: { type: bool }\n      badge: { type: file }\n    access:\n      - { roles: [manager], allow: [all] }",
            1,
        );
    let mut t = workspace(&contract);
    let admin = t.admin.clone();
    let reader = t.sales.clone();
    let cert = certificate(&mut t);
    let group = create(&mut t, "Group", json!({}));
    let uploaded = t.call(
        &admin,
        "POST",
        "/api/v1/files",
        include_bytes!("../tests-fixtures/pal.png").to_vec(),
        &[("X-Filename", "badge.png"), ("Content-Type", "image/png")],
    );
    assert_eq!(uploaded.status, 201);
    let file: Value = serde_json::from_slice(&uploaded.body).unwrap();
    assert_eq!(patch(&mut t, "Group", &group, json!({"badge": file["id"]})).0, 200);
    assert_eq!(patch(&mut t, "Certificate", &cert, json!({"group": group})).0, 200);
    let first = design(&mut t, "certificate", 1, "layout: [{ image: { field: group.badge } }]");
    publish(&mut t, &first);
    let url = path(&cert);
    let (_, projected) = t.json(&reader, "GET", &format!("{url}?format=json"), Value::Null);
    assert!(projected["record"].get("group.badge").is_none());
    let (status, denied) = t.json(
        &reader,
        "PATCH",
        &format!("/api/v1/records/Certificate/{cert}"),
        json!({"stage": "Issued"}),
    );
    assert_eq!(status, 403, "{denied}");
    assert!(denied["error"]["message"].as_str().unwrap().contains("would leave out"));
    assert_eq!(patch(&mut t, "Certificate", &cert, json!({"stage": "Issued"})).0, 200);
    let kept = t.call(&admin, "GET", &format!("{url}?version=1&format=pdf"), vec![], &[]);
    assert_eq!(kept.status, 200);
    assert!(String::from_utf8_lossy(&kept.body).contains("/Subtype /Image"));

    let next = design(&mut t, "certificate", 2, "layout: [{ text: Replacement }]");
    publish(&mut t, &next);
    assert_eq!(t.json(&reader, "GET", &format!("{url}?version=1&format=json"), Value::Null).0, 403);
    assert_eq!(
        t.call(&admin, "GET", &format!("{url}?version=1&format=pdf"), vec![], &[]).body,
        kept.body
    );
}

#[test]
fn documents_template_preview_replaces_seal_and_marks_every_page_on_rest_and_mcp() {
    let mut t = workspace(CONTRACT);
    let cert = certificate(&mut t);
    let admin = t.admin.clone();
    let reader = t.sales.clone();
    let source =
        "layout:\n  - header: { logo: seal, title: 'First {name}' }\n  - page_break\n  - image: { asset: seal, width: 30mm }\n  - text: Second";
    let draft = design(&mut t, "certificate", 3, source);
    let current = design(&mut t, "certificate", 2, source);
    publish(&mut t, &current);
    let (status, uploaded) = t.upload_asset(&admin, "seal", include_bytes!("../tests-fixtures/pal.png").to_vec());
    assert!(status < 300, "{uploaded}");
    let url = path(&cert);
    let preview = html(&mut t, &admin, &format!("{url}?template={draft}"));
    assert_eq!(preview.matches("keelson-asset-placeholder").count(), 2);
    assert!(preview.contains("Official seal") && preview.contains("position: fixed") && !preview.contains("data:image"));
    let pdf = t.call(&admin, "GET", &format!("{url}?template={draft}&format=pdf"), vec![], &[]);
    assert_eq!(pdf.status, 200);
    assert!(T::header(&pdf, "Keelson-Warnings").contains("Official seal"));
    let parsed = lopdf::Document::load_mem(&pdf.body).unwrap();
    assert_eq!(parsed.get_pages().len(), 2);
    for page in 1..=2 {
        let words = crate::layout_tests::page_text(&parsed, page);
        assert!(words.contains("DRAFT") && words.contains("Official seal"), "{words}");
    }
    assert!(!String::from_utf8_lossy(&pdf.body).contains("/Subtype /Image"));
    let active = t.call(&admin, "GET", &format!("{url}?template={current}&format=pdf"), vec![], &[]);
    assert_eq!(active.status, 200);
    assert!(String::from_utf8_lossy(&active.body).contains("/Subtype /Image"));
    let (_, assets) = t.json(&admin, "GET", "/api/v1/assets", Value::Null);
    let seal = assets["items"].as_array().unwrap().iter().find(|a| a["name"] == "seal").unwrap();
    assert_eq!(seal["used_by"], json!(["Certificate.certificate"]));
    let ids = documents::prefetch_file_ids(&t.s.app.db, &t.s.app.contract, "/api/v1/records/Certificate/x");
    assert_eq!(ids.len(), 1);

    let request = |template: &str, version: Option<i64>| {
        let mut args = json!({"entity": "Certificate", "id": cert, "document": "certificate", "template": template});
        if let Some(version) = version {
            args["version"] = json!(version);
        }
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "get_document", "arguments": args}})
    };
    let (_, out) = t.json(&admin, "POST", "/mcp", request(&draft, None));
    let content = &out["result"]["content"];
    assert_eq!(content[1]["resource"]["mimeType"], "application/pdf", "{out}");
    let meta: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(meta["draft"], true);
    assert!(meta["warnings"].to_string().contains("Official seal"));
    for (key, version, error) in [(&reader, None, "not_found"), (&admin, Some(1), "invalid_document_template")] {
        let (_, out) = t.json(key, "POST", "/mcp", request(&draft, version));
        assert_eq!(out["result"]["isError"], true, "{out}");
        assert!(out.to_string().contains(error), "{out}");
    }
}

#[test]
fn documents_template_asset_uses_require_read_access_to_the_record_and_source() {
    let record_access = "    access:\n      - { roles: [manager], allow: [all] }\n";
    let readable_record = CONTRACT.replace(record_access, &format!("{record_access}      - {{ roles: [sales], allow: [read] }}\n"));
    for contract in [CONTRACT.to_owned(),
        readable_record.replace("source: { type: text }", "source: { type: text, read: [manager] }"),
        readable_record.replace("      - { roles: [sales], allow: [read, update] }\n", ""),
    ] {
        let mut t = workspace(&contract);
        let sales = t.sales.clone();
        let manager = t.manager.clone();
        let id = design(&mut t, "certificate", 1, "layout: [{ image: { asset: seal }, when: 'false' }]");
        publish(&mut t, &id);
        for (actor, used_by) in [(&sales, json!([])), (&manager, json!(["Certificate.certificate"]))] {
            let (status, assets) = t.json(actor, "GET", "/api/v1/assets", Value::Null);
            assert_eq!(status, 200, "{assets}");
            let seal = assets["items"].as_array().unwrap().iter().find(|asset| asset["name"] == "seal").unwrap();
            assert_eq!(seal["used_by"], used_by);
        }
    }
}

#[test]
fn documents_template_change_validate_propose_approve_and_rebase_use_live_rows() {
    keelson_core::cases::set_scratch(crate::scratch_db);
    let mut t = workspace(CONTRACT);
    let admin = t.admin.clone();
    let builder = builder(&t);
    keelson_core::users::create_first_admin(&t.s.app.db, "root", "test password long").unwrap();
    let hidden = CONTRACT.replace("description: { type: text }", "description: { type: text, read: [manager] }");
    let removed = CONTRACT.replace("      description: { type: text }\n", "");
    let pending = changes::propose(&t.s.app.db, &t.s.app.contract, &hidden, "Hide description", "root", "test").unwrap();
    let id = design(&mut t, "certificate", 1, "layout: [{ text: '{description}' }]");
    publish(&mut t, &id);
    let changes_selection = hidden.replacen("where: \"eligible\"", "where: \"false\"", 1);
    for contract in [&hidden, &removed, &changes_selection] {
        for path in ["/api/v1/changes/validate", "/api/v1/changes"] {
            invalid(
                t.json(&admin, "POST", path, json!({"contract": contract})),
                "contract",
                &[&id, "description"],
            );
            let (status, response) = t.json(&builder, "POST", path, json!({"contract": contract}));
            assert_eq!(status, if path.ends_with("validate") { 200 } else { 201 }, "{response}");
            let report = if status == 200 { &response } else { &response["report"] };
            assert!(report["impact"].to_string().contains("checked at the owner's approval"), "{report}");
            assert!(!report.to_string().contains(&id), "{report}");
        }
    }
    for tool in ["validate_change", "propose_change"] {
        let response = mcp(&mut t, &builder, tool, json!({
            "edits": [{"old": "description: { type: text }", "new": "description: { type: text, read: [manager] }"}],
            "base_version": 1, "summary": "Review visibility"
        }));
        assert!(response.get("error").is_none(), "{response}");
        assert!(!response.to_string().contains(&id), "{response}");
    }
    let change_id = pending["id"].as_str().unwrap();
    let error = changes::approve(&t.s.app.db, &t.s.app.contract_path, change_id, "root").unwrap_err();
    assert_eq!(error.0, 422);
    assert!(error.2.contains(&id));
    assert_eq!(changes::current_version(&t.s.app.db), 1);
    let updated = CONTRACT.replace("name: certificates", "name: updated");
    let proposal = changes::propose(&t.s.app.db, &t.s.app.contract, &updated, "Rename", "root", "test").unwrap();
    let (_, live) = changes::approve(&t.s.app.db, &t.s.app.contract_path, proposal["id"].as_str().unwrap(), "root").unwrap();
    t.s.app.contract = live;
    let rebase = changes::prepare_rebase(&t.s.app.db, change_id).unwrap().unwrap();
    assert!(changes::commit_rebase(&t.s.app.db, rebase).unwrap());
    let stale = changes::get(&t.s.app.db, change_id).unwrap();
    assert_eq!(stale["status"], "stale", "{stale}");
    assert!(stale["note"].as_str().unwrap().contains(&id), "{stale}");
    for (path, list) in [
        (format!("/api/v1/changes/{change_id}?contract=0"), false),
        ("/api/v1/changes?report=1".into(), true),
        ("/api/v1/changes".into(), true),
    ] {
        for (key, can_read) in [(&builder, false), (&admin, true)] {
            let (status, value) = t.json(key, "GET", &path, Value::Null);
            assert_eq!(status, 200, "{value}");
            let change = if list {
                value["items"].as_array().unwrap().iter().find(|c| c["id"] == change_id).unwrap()
            } else {
                &value
            };
            let note = change["note"].as_str().unwrap();
            if can_read {
                assert!(note.contains(&id) && note.contains("description"), "{note}");
            } else {
                assert_eq!(note, CHANGE_ERROR);
            }
        }
    }
    assert_eq!(mcp(&mut t, &builder, "get_change", json!({"id": change_id}))["note"], CHANGE_ERROR);
    let list = mcp(&mut t, &builder, "list_changes", json!({"limit": 10}));
    assert!(list["items"].as_array().unwrap().iter().any(|c| c["id"] == change_id && c["note"] == CHANGE_ERROR), "{list}");
    let notice: String = t.s.app.db.query_row(
        "SELECT body FROM _notifications WHERE id = ?1", params![format!("{change_id}-stale-root")], |r| r.get(0)
    ).unwrap();
    assert!(notice.contains(CHANGE_ERROR) && !notice.contains(&id) && !notice.contains("{description}"), "{notice}");
    let notifications = keelson_core::push::list(&t.s.app.db, &who("root", &[]), "").unwrap();
    assert!(notifications["items"].as_array().unwrap().iter().any(|n| n["body"] == notice), "{notifications}");
}

#[test]
fn documents_template_proposal_defers_unreadable_live_sources_regardless_of_layout() {
    for source_hidden in [false, true] {
        let contract = if source_hidden {
            CONTRACT.replace("source: { type: text }", "source: { type: text, read: [manager] }")
                .replace("    access:\n      - { roles: [manager], allow: [all] }\n", "    access:\n      - { roles: [manager], allow: [all] }\n      - { roles: [sales], allow: [read] }\n")
        } else {
            CONTRACT.to_owned()
        };
        let mut t = workspace(&contract);
        let sales = builder(&t);
        let manager = keelson_core::auth::create(&t.s.app.db, "design-reviewer", keelson_core::auth::Scope::Build, &["manager".into()]).unwrap();
        let admin = t.admin.clone();
        let id = design(&mut t, "certificate", 1, "layout: [{ text: '{name}' }]");
        publish(&mut t, &id);
        let proposed = json!({"contract": contract.replace("      description: { type: text }\n", "")});
        let (status, safe) = t.json(&sales, "POST", "/api/v1/changes/validate", proposed.clone());
        assert_eq!(status, 200, "{safe}");
        assert_eq!(patch(&mut t, "Design", &id, json!({"source": "layout: [{ text: '{description}' }]"})).0, 200);
        assert_eq!(t.json(&sales, "POST", "/api/v1/changes/validate", proposed.clone()), (200, safe.clone()));
        let (status, change) = t.json(&sales, "POST", "/api/v1/changes", proposed.clone());
        assert_eq!(status, 201, "{change}");
        assert_eq!(change["report"], safe);
        assert!(safe["impact"].to_string().contains("checked at the owner's approval"));
        invalid(t.json(&manager, "POST", "/api/v1/changes", proposed), "contract", &[&id, "description"]);
        let approval = format!("/api/v1/changes/{}/approve", change["id"].as_str().unwrap());
        invalid(t.json(&admin, "POST", &approval, json!({})), "contract", &[&id, "description"]);
    }
}

#[test]
fn documents_template_proposal_defers_a_changed_selector_over_hidden_rows() {
    keelson_core::cases::set_scratch(crate::scratch_db);
    let contract = CONTRACT.replace("automations:", r#"
  Vault:
    fields:
      layout_yaml: { type: text, read: [manager] }
      private_switch: { type: bool, read: [manager] }
    access:
      - { roles: [manager], allow: [all] }
automations:"#);
    let mut t = workspace(&contract);
    let builder = builder(&t);
    let admin = t.admin.clone();
    let private_id = create(&mut t, "Vault", json!({
        "layout_yaml": "layout: [{ classified_block: yes }, { text: '{classified_field}' }]", "private_switch": true
    }));
    let old = r#"layout_from: { entity: Design, source: source, where: "eligible", sort: -rank }"#;
    let args = |where_clause| {
        let new = format!(r#"layout_from: {{ entity: Vault, source: layout_yaml, where: "{where_clause}", sort: id }}"#);
        json!({"base_version": 1, "edits": [{"old": old, "new": new}], "summary": "Change template binding"})
    };
    let tests = [args("private_switch"), args("!private_switch")];
    let restricted: Vec<Value> = tests.iter().map(|body| {
        let (status, response) = t.json(&builder, "POST", "/api/v1/changes/validate", body.clone());
        assert_eq!(status, 200, "{response}");
        assert!(response["impact"].to_string().contains("checked at the owner's approval"), "{response}");
        for secret in [&private_id, "classified_block", "classified_field", "layout_yaml", "private_switch"] {
            assert!(!response.to_string().contains(secret), "{response}");
        }
        assert_eq!(mcp(&mut t, &builder, "validate_change", body.clone()), response);
        response
    }).collect();
    assert_eq!(restricted[0], restricted[1]);
    for body in &tests {
        let yaml = changes::proposed_text(&t.s.app.db, body.as_object().unwrap()).unwrap();
        assert_eq!(changes::validate(&t.s.app.db, &t.s.app.contract, &yaml, false).unwrap(), restricted[0]);
        assert_eq!(changes::validate_with_tests(&t.s.app.db, &t.s.app.contract, &yaml, None, false).unwrap(), restricted[0]);
    }
    invalid(t.json(&admin, "POST", "/api/v1/changes/validate", tests[0].clone()), "contract", &[&private_id, "classified_block", "classified_field"]);
    assert_eq!(t.json(&admin, "POST", "/api/v1/changes/validate", tests[1].clone()).0, 200);
    let (status, proposed) = t.json(&builder, "POST", "/api/v1/changes", tests[0].clone());
    assert_eq!(status, 201, "{proposed}");
    assert_eq!(proposed["report"], restricted[0]);
    let other = mcp(&mut t, &builder, "propose_change", tests[1].clone());
    assert_eq!(other["report"], restricted[1]);
    let ids = [proposed["id"].as_str().unwrap(), other["id"].as_str().unwrap()];
    let review = |t: &mut T, id| t.json(&admin, "GET", &format!("/api/v1/changes/{id}?contract=0"), Value::Null).1;
    let full = review(&mut t, ids[0]);
    assert!(full["report"]["impact"].to_string().contains(&private_id), "{full}");
    let full = review(&mut t, ids[1]);
    assert!(full["report"]["impact"].to_string().contains("passed the layout_from check"), "{full}");
    let approve = format!("/api/v1/changes/{}/approve", proposed["id"].as_str().unwrap());
    assert_eq!(t.json(&builder, "POST", &approve, json!({})).0, 403);
    invalid(t.json(&admin, "POST", &approve, json!({})), "contract", &[&private_id, "classified_block", "classified_field"]);

    let yaml = contract.replace("name: certificates", "name: certificates revised");
    let prior = changes::propose(&t.s.app.db, &t.s.app.contract, &yaml, "Rename app", "root", "test").unwrap();
    let (_, live) = changes::approve(&t.s.app.db, &t.s.app.contract_path, prior["id"].as_str().unwrap(), "root").unwrap();
    t.s.app.contract = live;
    for id in ids {
        let db = &t.s.app.db;
        let ready = changes::prepare_rebase(db, id).unwrap().unwrap();
        assert!(changes::commit_rebase(db, ready).unwrap());
        let change = changes::change_for(changes::get(db, id).unwrap(), false);
        assert_eq!(change["status"], "proposed", "{change}");
        assert_eq!(change["report"]["rebased"], json!({"from": 1, "to": 2}), "{change}");
        assert!(!change["report"].to_string().contains(&private_id), "{change}");
    }
    let full = review(&mut t, ids[0]);
    assert!(full["report"]["impact"].to_string().contains(&private_id), "{full}");
    let full = review(&mut t, ids[1]);
    assert!(full["report"]["impact"].to_string().contains("passed the layout_from check"), "{full}");
}

#[test]
fn documents_template_case_diagnostics_are_private_in_proposal_reports() {
    keelson_core::cases::set_scratch(crate::scratch_db);
    let mut t = workspace(CONTRACT);
    let builder = builder(&t);
    let admin = t.admin.clone();
    let case = json!({
        "name": "Invalid layout in scratch workspace",
        "given": {"Design": [{"id": "private-case-template", "stage": "Published", "kind": "certificate", "source": "layout: [{ text: '{private_case_field}' }]"}]},
        "when": {"create": {"entity": "Certificate", "data": {"name": "Exhibit"}}},
        "expect": {"count": {"Certificate": 1}}
    });
    let proposed = CONTRACT.replace("name: certificates", "name: exhibit certificates");
    let (status, change) = t.json(&builder, "POST", "/api/v1/changes", json!({"contract": proposed, "cases": [case]}));
    assert_eq!(status, 201, "{change}");
    let id = change["id"].as_str().unwrap();
    for (key, allowed) in [(&builder, false), (&admin, true)] {
        let (_, stored) = t.json(key, "GET", &format!("/api/v1/changes/{id}?contract=0"), Value::Null);
        let result = &stored["report"]["tests"]["results"][0];
        assert_eq!(result["passed"], false, "{result}");
        if allowed {
            assert!(result.to_string().contains("private-case-template") && result.to_string().contains("private_case_field"), "{result}");
        } else {
            assert_eq!(result["failures"], json!([WRITE_ERROR]));
            assert!(!result.to_string().contains("private-case-template") && !result.to_string().contains("private_case_field"), "{result}");
        }
    }
}

#[test]
fn documents_template_write_errors_combine_readable_and_hidden_rows() {
    let contract = CONTRACT.replace(
        "    lifecycle:\n      field: stage\n      initial: Draft\n      states: [Draft, Published, Retired]",
        concat!(
            "      - { roles: [sales], allow: [read], where: \"priority == 1 || group.active == true\" }\n",
            "    lifecycle:\n      field: stage\n      initial: Draft\n      states: [Draft, Published, Retired]"
        ),
    );
    for no_undo in [false, true] {
        let mut t = workspace_on(&contract, |d| std::rc::Rc::new(crate::filestore::LocalDir { dir: d.join("files") }), no_undo);
        let admin = t.admin.clone();
        let reader = t.sales.clone();
        let group = create(&mut t, "Group", json!({"active": false}));
        let templates = ["reader_field", "private_field_a", "private_field_b"].into_iter().enumerate().map(|(i, field)| {
            let id = design(&mut t, "linked", (i + 1) as i32, &format!("layout: [{{ text: '{{{field}}}' }}]"));
            assert_eq!(patch(&mut t, "Design", &id, json!({"group": group})).0, 200);
            id
        }).collect::<Vec<_>>();
        let path = format!("/api/v1/records/Group/{group}");
        let active = json!({"active": true});
        let full = [&templates[0][..], &templates[1], &templates[2], "reader_field", "private_field_a", "private_field_b"];
        invalid(t.json(&admin, "PATCH", &path, active.clone()), "source", &full);
        let mixed = |(status, out): (u16, Value)| {
            assert_eq!(status, 422, "{out}");
            let message = out["error"]["message"].as_str().unwrap();
            assert_eq!(out["error"]["field"], Value::Null);
            assert_eq!(message.lines().filter(|line| *line == WRITE_ERROR).count(), 1, "{message}");
            assert!(message.contains(&templates[0]) && message.contains("reader_field"), "{message}");
            for secret in [&templates[1][..], &templates[2], "private_field_a", "private_field_b", "\"source\""] {
                assert!(!out.to_string().contains(secret), "{out}");
            }
        };
        mixed(t.json(&reader, "PATCH", &path, active.clone()));
        if !no_undo {
            let batch = json!({"operations": [{"method": "PATCH", "path": path, "body": active}]});
            invalid(t.json(&admin, "POST", "/api/v1/batch", batch.clone()), "source", &full);
            mixed(t.json(&reader, "POST", "/api/v1/batch", batch));
        }
        assert_eq!(t.json(&reader, "GET", &path, Value::Null).1["active"], false);
    }
}

#[test]
fn documents_template_delete_merge_and_run_respect_hidden_source() {
    let contract = CONTRACT
        .replace("source: { type: text }", "source: { type: text, read: [manager] }")
        .replace(
            "    access:\n      - { roles: [manager], allow: [all] }\n",
            "    access:\n      - { roles: [manager], allow: [all] }\n      - { roles: [sales], allow: [read, update, delete] }\n",
        )
        .replace("merge:\n      roles: [manager]", "merge:\n      roles: [manager, sales]")
        .replace("run_as: manager", "run_as: sales");
    let mut t = workspace(&contract);
    let sales = t.sales.clone();
    let manager = t.manager.clone();
    let winner = design(&mut t, "certificate", 2, "layout: [{ text: Valid }]");
    let runner_up = design(&mut t, "certificate", 1, "layout: [{ text: Also valid }]");
    publish(&mut t, &winner);
    publish(&mut t, &runner_up);
    t.s.app.db.execute(
        "UPDATE Design SET data = ?1 WHERE id = ?2",
        params![json!({"kind": "certificate", "priority": 1, "stage": "Published", "source": "layout: [{ text: '{delete_private_field}' }]"}).to_string(), runner_up],
    ).unwrap();
    let record = format!("/api/v1/records/Design/{winner}");
    invalid(t.json(&manager, "DELETE", &record, Value::Null), "source", &[&runner_up, "delete_private_field"]);
    redacted(t.json(&sales, "DELETE", &record, Value::Null), WRITE_ERROR, &[&runner_up, "delete_private_field", "\"source\""]);

    let bad = design(&mut t, "certificate", 3, "layout: [{ text: '{merge_private_field}' }]");
    let without = design(&mut t, "certificate", 2, "layout: [{ text: Fine }]");
    let db = &t.s.app.db;
    let merge = |role| {
        let actor = who(role, &[role]);
        let (_, plan) = keelson_core::merge::run(db, &t.s.app.contract, &actor, "Design", &bad, &json!({"drop": without}).to_string()).unwrap();
        let (status, code, message, field) = keelson_core::merge::run(
            db, &t.s.app.contract, &actor, "Design", &bad, &json!({"drop": without, "confirm_token": plan["confirm_token"]}).to_string(),
        ).unwrap_err();
        (status, json!({"error": {"code": code, "message": message, "field": field}}))
    };
    invalid(merge("manager"), "source", &[&bad, "merge_private_field"]);
    redacted(merge("sales"), WRITE_ERROR, &[&bad, "merge_private_field", "\"source\""]);
    assert_eq!(patch(&mut t, "Design", &bad, json!({"trigger": true})).0, 200);
    keelson_core::automations::run::run_due(&t.s.app, 20, 500);
    let error: String = t.s.app.db.query_row(
        "SELECT error FROM _automation_runs WHERE automation = 'publish_design' AND status = 'failed'", params![], |row| row.get(0),
    ).unwrap();
    assert_eq!(error, WRITE_ERROR);
}

#[test]
fn documents_template_worker_prepare_redacts_render_errors() {
    let mut t = workspace_on(
        CONTRACT, |d| std::rc::Rc::new(crate::filestore::LocalDir { dir: d.join("files") }), true,
    );
    let cert = certificate(&mut t);
    let id = design(&mut t, "certificate", 1, "layout: [{ image: { asset: seal } }]");
    publish(&mut t, &id);
    let record = format!("/api/v1/records/Certificate/{cert}");
    let admin = t.admin.clone();
    let sales = t.sales.clone();
    let body = json!({"stage": "Issued"});
    let (status, value) = t.json(&admin, "PATCH", &record, body.clone());
    assert_eq!(status, 422, "{value}");
    assert!(value.to_string().contains(&id) && value.to_string().contains("has not been uploaded"), "{value}");
    redacted(t.json(&sales, "PATCH", &record, body), WRITE_ERROR, &[&id, "seal", "has not been uploaded"]);
}

#[test]
fn documents_template_selector_errors_do_not_expose_the_record() {
    let mut t = workspace(&CONTRACT.replace("where: \"eligible\"", "where: \"eligible && 1 / priority > 0\""));
    let cert = certificate(&mut t);
    let id = design(&mut t, "certificate", 1, "layout: [{ text: 'Private YAML {name}' }]");
    publish(&mut t, &id);
    t.s.app.db.execute(
        "UPDATE Design SET data = ?1 WHERE id = ?2",
        params![json!({"stage": "Published", "kind": "certificate", "priority": 0, "source": "layout: [{ text: 'Private YAML {name}' }]"}).to_string(), id],
    ).unwrap();
    let admin = t.admin.clone();
    let reader = t.sales.clone();
    let doc = format!("{}?format=json", path(&cert));
    invalid(t.json(&admin, "GET", &doc, Value::Null), "source", &[&id, "layout_from.where", "division by zero"]);
    redacted(t.json(&reader, "GET", &doc, Value::Null), DRAW_ERROR, &[&id, "Private YAML", "layout_from.where", "division by zero", "\"source\""]);
    let record = format!("/api/v1/records/Certificate/{cert}");
    invalid(t.json(&admin, "PATCH", &record, json!({"name": "Updated"})), "source", &[&id, "layout_from.where", "division by zero"]);
    redacted(t.json(&reader, "PATCH", &record, json!({"name": "Updated"})), WRITE_ERROR, &[&id, "Private YAML", "layout_from.where", "division by zero", "\"source\""]);
}

#[test]
fn documents_template_batch_automation_merge_and_import_refuse() {
    let mut t = workspace(CONTRACT);
    let admin = t.admin.clone();
    keelson_core::users::create_first_admin(&t.s.app.db, "root", "test password long").unwrap();
    let bad = design(&mut t, "certificate", 1, "layout: [{ text: '{staff_note}' }]");
    let record = format!("/api/v1/records/Design/{bad}");
    invalid(
        t.json(
            &admin,
            "POST",
            "/api/v1/batch",
            json!({"operations": [
                {"method": "PATCH", "path": record, "body": {"name": "Changed"}},
                {"method": "PATCH", "path": record, "body": {"stage": "Published"}}
            ]}),
        ),
        "source",
        &["staff_note"],
    );
    let (_, unchanged) = t.json(&admin, "GET", &record, Value::Null);
    assert_eq!(unchanged["name"], "Design source");
    assert_eq!(patch(&mut t, "Design", &bad, json!({"trigger": true})).0, 200);
    keelson_core::automations::run::run_due(&t.s.app, 20, 500);
    let result: (String, Option<String>) =
        t.s.app
            .db
            .query_row(
                "SELECT status, error FROM _automation_runs WHERE automation = 'publish_design'",
                params![],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
    assert_eq!(result.0, "failed");
    assert!(result.1.unwrap().contains("staff_note"));
    let alerts = keelson_core::push::list(&t.s.app.db, &who("root", &[]), "").unwrap();
    let alert = alerts["items"].as_array().unwrap().iter().find(|n| n["url"] == "#/Automations").unwrap();
    let body = alert["body"].as_str().unwrap();
    assert!(body.contains(WRITE_ERROR) && !body.contains("staff_note") && !body.contains(&bad), "{body}");

    let other = design(&mut t, "certificate", 1, "layout: [{ text: Fine }]");
    let db = &t.s.app.db;
    let contract = &t.s.app.contract;
    let actor = who("editor", &["manager"]);
    let (_, plan) = keelson_core::merge::run(db, contract, &actor, "Design", &bad, &json!({"drop": other}).to_string()).unwrap();
    let err = keelson_core::merge::run(
        db,
        contract,
        &actor,
        "Design",
        &bad,
        &json!({"drop": other, "confirm_token": plan["confirm_token"]}).to_string(),
    )
    .unwrap_err();
    assert_eq!((err.0, err.3.as_deref()), (422, Some("source")));
    assert!(keelson_core::get_one(db, "Design", &other).is_ok());
    let imported = json!({"entity":"Design", "id":"direct-import", "data": {"stage":"Published", "kind":"certificate", "source":"layout: [{ text: '{staff_note}' }]"}});
    let errors = import::run(db, contract, None, &|_| unreachable!(), &imported.to_string(), &Default::default()).unwrap_err();
    assert!(errors.join("\n").contains("staff_note"));
    assert!(keelson_core::get_one(db, "Design", "direct-import").is_err());
    let imported = json!({"entity":"Certificate", "id":"file-import", "data": {"stage":"Issued", "name":"Archive"}, "documents":{"certificate":{"final":true}}});
    let selected = design(&mut t, "certificate", 8, "layout: [{ text: 'Imported {name}' }]");
    publish(&mut t, &selected);
    import::run(
        &t.s.app.db,
        &t.s.app.contract,
        None,
        &|_| unreachable!(),
        &imported.to_string(),
        &Default::default(),
    )
    .unwrap();
    let (_, data) = t.json(
        &admin,
        "GET",
        "/api/v1/documents/Certificate/file-import/certificate?format=json",
        Value::Null,
    );
    assert_eq!(data["doc"]["template"]["id"], selected);
}

#[test]
fn documents_template_checks_create_and_linked_computed_changes_before_sql() {
    let mut t = workspace_on(
        CONTRACT,
        |d| std::rc::Rc::new(crate::filestore::LocalDir { dir: d.join("files") }),
        true,
    );
    let key = t.admin.clone();
    invalid(
        t.json(
            &key,
            "POST",
            "/api/v1/records/Design",
            json!({"kind": "immediate", "source": "layout: ["}),
        ),
        "source",
        &["YAML"],
    );
    let group = create(&mut t, "Group", json!({"active": false}));
    let draft = design(&mut t, "linked", 1, "layout: [{ text: '{staff_note}' }]");
    assert_eq!(patch(&mut t, "Design", &draft, json!({"group": group})).0, 200);
    invalid(
        patch(&mut t, "Group", &group, json!({"active": true})),
        "source",
        &[&draft, "staff_note"],
    );
    let (_, data) = t.json(&key, "GET", &format!("/api/v1/records/Group/{group}"), Value::Null);
    assert_eq!(data["active"], false);
    assert_eq!(
        patch(&mut t, "Design", &draft, json!({"source": "layout: [{ text: Valid }]"})).0,
        200
    );
    assert_eq!(patch(&mut t, "Group", &group, json!({"active": true})).0, 200);
    let cert = certificate(&mut t);
    assert!(html(&mut t, &key, &path(&cert)).contains("Valid"));
}

#[test]
fn documents_template_postgres_migrates_a_kept_version() {
    let Some((db, contract)) = crate::test_support::pg(CONTRACT) else {
        return;
    };
    db.execute("ALTER TABLE _documents DROP COLUMN template_ref", params![]).unwrap();
    documents::migrate(&db);
    documents::migrate(&db);
    let root = crate::test_support::root();
    documents::set_store(None);
    let (_, cert) = keelson_core::handle(
        &db,
        &contract,
        &root,
        "POST",
        "/api/v1/records/Certificate",
        r#"{"name":"Example"}"#,
    )
    .unwrap();
    let source = json!({"kind": "immediate", "source": "layout: [{ text: Example }]"});
    let (_, template) = keelson_core::handle(&db, &contract, &root, "POST", "/api/v1/records/Design", &source.to_string()).unwrap();
    let id = cert["id"].as_str().unwrap();
    keelson_core::handle(
        &db,
        &contract,
        &root,
        "PATCH",
        &format!("/api/v1/records/Certificate/{id}"),
        r#"{"stage":"Issued"}"#,
    )
    .unwrap();
    let list = documents::list(&db, &contract, &root, "Certificate", id).unwrap();
    let item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|doc| doc["name"] == "certificate")
        .unwrap();
    assert_eq!(item["versions"][0]["template"]["id"], template["id"]);
}

#[test]
fn documents_template_restore_and_existing_database_migration() {
    let mut t = workspace(KEPT_ROLLUP_CONTRACT);
    let db = &t.s.app.db;
    db.execute("ALTER TABLE _documents DROP COLUMN template_ref", params![]).unwrap();
    documents::migrate(db);
    documents::migrate(db);
    assert!(db
        .prepare("SELECT template_ref FROM _documents")
        .unwrap()
        .query_map(params![], |_| Ok(()))
        .is_ok());

    let good = create(&mut t, "Design", json!({"source": "layout: [{ text: Good }]"}));
    create(&mut t, "Vote", json!({"design": good}));
    // A backup from before the kept values were built still contains its vote.
    t.s.app.db.execute_batch("DROP TABLE _rollup_values; DROP TABLE _rollup_defs;").unwrap();
    let dir = &t.dir;
    let backup = |t: &T, name: &str| {
        let source = dir.join(format!("{name}-snapshot"));
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("contract.yaml"), KEPT_ROLLUP_CONTRACT).unwrap();
        t.s.app.db.backup_to(source.join("keelson.db").to_str().unwrap()).unwrap();
        let mut zipped = Vec::new();
        crate::backup::archive(&source, &mut zipped, "certificates", "2026-12-01T00:00:00Z", 1).unwrap();
        let file = dir.join(name);
        crate::backup::encrypt(zipped.as_slice(), std::fs::File::create(&file).unwrap(), &[7; 32]).unwrap();
        file
    };
    let filename = backup(&t, "good.kbak");
    crate::backup::restore(&filename, &[7; 32], &dir.join("restored")).unwrap();
    let restored_db = crate::backends::open(dir.join("restored/keelson.db").to_str().unwrap()).unwrap();
    assert_eq!(keelson_core::stored_rollups::read(&restored_db, "Design", &good, "votes"), 1_000_000);
    let bad = json!({"source": "layout: ["});
    t.s.app
        .db
        .execute("UPDATE Design SET data = ?1 WHERE id = ?2", params![bad.to_string(), good])
        .unwrap();
    let filename = backup(&t, "bad.kbak");
    let output = dir.join("refused");
    let err = crate::backup::restore(&filename, &[7; 32], &output).unwrap_err();
    assert!(err.to_string().contains(&good) && !output.exists(), "{err}");
}
