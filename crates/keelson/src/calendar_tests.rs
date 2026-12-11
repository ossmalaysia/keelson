use crate::test_support::{insert_raw, open, root, who};
use keelson_core::{auth::Actor, cases, check_contract, db::Db, views, App};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: {timezone: "+08:00"}
roles:
  manager: {title: Manager}
  staff: {title: Staff}
  viewer: {title: Viewer}
  blocked: {title: Blocked}
entities:
  Job:
    label: title
    fields:
      title: {type: text}
      owner: {type: text}
      state: {type: enum, values: [HELD, OPEN]}
      private_state: {type: enum, values: [SECRET], read: [manager]}
      attachment: {type: file}
      parent: {type: ref, entity: Job}
    computed:
      caption: {type: text, expr: title}
    access:
      - {roles: [manager], allow: [read]}
      - {roles: [staff], allow: [read], where: "owner == user.name"}
  Entry:
    fields:
      starts_at: {type: datetime}
      ends_at: {type: datetime}
      starts_on: {type: date}
      ends_on: {type: date}
      kind: {type: enum, values: [CALL, VISIT]}
      state: {type: text}
      owner: {type: text}
      resource: {type: ref, entity: Job}
      project: {type: ref, entity: Job}
      private_project: {type: ref, entity: Job, read: [manager]}
      private_kind: {type: text, read: [manager]}
      attachment: {type: file}
      active: {type: bool}
    computed:
      display_kind: {type: text, expr: kind}
    access:
      - {roles: [manager, viewer], allow: [read]}
      - {roles: [staff], allow: [read], where: "owner == user.name"}
views:
  schedule:
    label: Schedule
    on: Entry
    where: "state == 'ACTIVE'"
    layout: calendar
    calendar:
      date: starts_at
      end: ends_at
      lane: resource
      colour_by: [project.state, kind]
      label: [project.title, resource, kind]
    filters: [resource, kind, active]
  totals:
    on: Entry
    measures: {n: "count()"}
"#;

const CLOCK: u64 = 1_796_056_200_000; // December 1 at 00:30 in +08:00.
const STAMP: &str = "2026-11-30T16:00:00Z";

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        keelson_core::set_time(None);
        views::set_record_cap(views::RECORD_CAP);
    }
}

fn put(db: &Db, entity: &str, id: &str, row: Value) {
    insert_raw(db, entity, id, Some(STAMP), Some(STAMP), &row.to_string());
}

fn entry(db: &Db, id: &str, fields: Value) {
    let mut row = json!({"starts_at": STAMP, "owner": "a", "state": "ACTIVE", "kind": "CALL"});
    row.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    put(db, "Entry", id, row);
}

fn run(db: &Db, c: &Value, actor: &Actor, args: Value) -> Value {
    views::run(db, c, actor, "schedule", &args).unwrap()
}

fn row_ids(v: &Value) -> Vec<&str> {
    v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect()
}

fn app(db: Db, contract: Value) -> App {
    App {
        db,
        contract,
        contract_path: String::new(),
        throttle: Default::default(),
        files: None,
    }
}

fn get(app: &mut App, actor: &Actor, path: &str) -> Value {
    keelson_core::route(app, actor, "GET", path, "").unwrap().1
}

fn mcp(app: &mut App, actor: &Actor, tool: &str, arguments: Value) -> Value {
    let out = keelson_core::mcp::handle(app, actor, &json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}
    })).unwrap();
    assert_ne!(out["result"]["isError"], true, "{out}");
    serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn calendar_validation_and_summary_compatibility() {
    let (db, base) = open(CONTRACT);
    for (path, value, error) in [
        ("/layout", None, "calendar requires layout"),
        ("/layout", Some(json!("table")), "layout must be calendar"),
        ("/layout", Some(json!(null)), "layout must be calendar"),
        ("/calendar", None, "requires a calendar map"),
        ("/calendar", Some(json!([])), "requires a calendar map"),
        ("/group_by", Some(json!([])), "group_by is not allowed"),
        ("/measures", Some(json!({})), "measures is not allowed"),
        ("/sort", Some(json!("kind")), "sort is not allowed"),
        (
            "/date",
            Some(json!("starts_on")),
            "date must equal calendar.date",
        ),
        ("/calendar/extra", Some(json!(true)), "unknown key `extra`"),
        ("/calendar/date", None, "calendar.date"),
        ("/calendar/date", Some(json!("kind")), "calendar.date"),
        (
            "/calendar/date",
            Some(json!("project.starts_at")),
            "calendar.date",
        ),
        ("/calendar/end", Some(json!("resource")), "calendar.end"),
        (
            "/calendar/lane",
            Some(json!("display_kind")),
            "calendar.lane",
        ),
        ("/calendar/lane", Some(json!("starts_at")), "calendar.lane"),
        ("/calendar/lane", Some(json!("attachment")), "calendar.lane"),
        (
            "/calendar/colour_by",
            Some(json!("project")),
            "calendar.colour_by",
        ),
        ("/calendar/label", Some(json!([])), "list of 1 to 3 paths"),
        (
            "/calendar/label",
            Some(json!(["kind", "kind", "kind", "kind"])),
            "list of 1 to 3 paths",
        ),
        ("/calendar/label", Some(json!([1])), "list of 1 to 3 paths"),
        ("/calendar/label", Some(json!("")), "calendar.label"),
        (
            "/calendar/label",
            Some(json!("attachment")),
            "calendar.label",
        ),
        (
            "/calendar/label",
            Some(json!("kind.title")),
            "calendar.label",
        ),
        (
            "/calendar/label",
            Some(json!("project.caption")),
            "calendar.label",
        ),
        (
            "/calendar/label",
            Some(json!("project.attachment")),
            "calendar.label",
        ),
        (
            "/calendar/label",
            Some(json!("project.parent")),
            "calendar.label",
        ),
        (
            "/calendar/label",
            Some(json!("project.parent.title")),
            "calendar.label",
        ),
        (
            "/calendar/label",
            Some(json!("project.missing")),
            "calendar.label",
        ),
        ("/limit", Some(json!(0)), "limit must be 1..1000"),
        ("/limit", Some(json!(1001)), "limit must be 1..1000"),
        ("/limit", Some(json!(1.5)), "limit must be 1..1000"),
    ] {
        let mut c = base.clone();
        let (parent, key) = path.rsplit_once('/').unwrap();
        let fields = c["views"]["schedule"]
            .pointer_mut(parent)
            .unwrap()
            .as_object_mut()
            .unwrap();
        if let Some(value) = value {
            fields.insert(key.into(), value);
        } else {
            fields.remove(key);
        }
        let errors = check_contract(&c);
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("views.schedule:") && e.contains(error)),
            "{path}: {errors:?}"
        );
    }
    let mut c = base.clone();
    c["views"]["schedule"]["date"] = json!("starts_at");
    c["views"]["schedule"]["calendar"]["label"] = json!("display_kind");
    assert!(check_contract(&c).is_empty());
    c["views"]["totals"]
        .as_object_mut()
        .unwrap()
        .remove("measures");
    assert!(check_contract(&c)
        .iter()
        .any(|e| e.starts_with("views.totals: measures")));
    assert_eq!(
        views::list(&base, &root())
            .into_iter()
            .find(|v| v["name"] == "totals")
            .unwrap(),
        json!({
            "name": "totals", "label": "totals", "description": null, "on": "Entry", "date": null,
            "filters": [], "group_by": [], "measures": [{"name": "n", "of": "count()"}]
        })
    );
    let totals = views::run(&db, &base, &root(), "totals", &json!({})).unwrap();
    assert_eq!(totals["rows"], json!([{"n": 0, "n_empty": 0}]));
    assert!(totals.get("layout").is_none());
    assert!(totals.get("calendar").is_none());
    for (key, value) in [
        ("layout", json!("calendar")),
        ("calendar", json!({"date": "starts_at"})),
    ] {
        let mut spec = json!({"entity": "Entry", "group_by": [], "measures": {"n": "count()"}});
        spec[key] = value;
        assert_eq!(
            views::summarize(&db, &base, &root(), &spec).unwrap_err().0,
            400
        );
    }
}

#[test]
fn calendar_uses_local_clock_and_inclusive_bounds() {
    let _reset = Reset;
    let (db, c) = open(CONTRACT);
    keelson_core::set_time(Some(CLOCK));
    entry(&db, "before", json!({"starts_at": "2026-11-30T15:59:59Z"}));
    entry(
        &db,
        "first",
        json!({"starts_at": STAMP, "ends_at": "2026-12-01T16:00:00Z"}),
    );
    entry(&db, "last", json!({"starts_at": "2026-12-31T15:59:59Z"}));
    entry(&db, "after", json!({"starts_at": "2026-12-31T16:00:00Z"}));
    let out = run(&db, &c, &root(), json!({}));
    assert_eq!(
        out["date"],
        json!({"field": "starts_at", "from": "2026-12-01", "to": "2026-12-31"})
    );
    assert_eq!(out["timezone"], "+08:00");
    assert_eq!(out["as_of"], "2026-11-30T16:30:00.000Z");
    assert_eq!(out["limit"], 500);
    assert_eq!(row_ids(&out), ["first", "last"]);
    assert_eq!(
        out["rows"][0],
        json!({
            "id": "first", "date": STAMP, "end": "2026-12-01T16:00:00Z", "day": "2026-12-01",
            "end_day": "2026-12-02", "colour": "CALL", "colour_field": "kind", "lane": null,
            "lane_label": null, "label": "CALL", "label_field": "kind"
        })
    );
    let out = run(
        &db,
        &c,
        &root(),
        json!({"from": "2026-12-01", "to": "2026-12-01"}),
    );
    assert_eq!(row_ids(&out), ["first"]);
    for args in [
        json!({"from": "2026-12-01"}),
        json!({"to": "2026-12-01"}),
        json!({"from": "2026-12-02", "to": "2026-12-01"}),
        json!({"from": "2026-12-01T00:00:00Z", "to": "2026-12-01"}),
        json!({"from": "2026-12-1", "to": "2026-12-01"}),
        json!({"from": "2026-02-29", "to": "2026-12-01"}),
        json!({"from": null, "to": "2026-12-01"}),
        json!({"group": {}}),
        json!({"unknown": true}),
        json!({"kind": ["CALL"]}),
    ] {
        assert_eq!(
            views::run(&db, &c, &root(), "schedule", &args)
                .unwrap_err()
                .0,
            400,
            "{args}"
        );
    }
}

#[test]
fn calendar_overlap_where_filters_and_combined_cap() {
    let _reset = Reset;
    let (db, mut c) = open(CONTRACT);
    c["views"]["schedule"]["calendar"]["date"] = json!("starts_on");
    c["views"]["schedule"]["calendar"]["end"] = json!("ends_on");
    c["views"]["schedule"]["calendar"]["lane"] = json!("active");
    for (id, start, end, state, active) in [
        ("overlap", "2026-11-30", "2026-12-01", "ACTIVE", true),
        ("before", "2026-11-29", "2026-11-30", "ACTIVE", true),
        ("backwards", "2026-12-01", "2026-11-30", "ACTIVE", false),
        ("inactive", "2026-12-01", "2026-12-01", "CLOSED", true),
    ] {
        entry(
            &db,
            id,
            json!({"starts_on": start, "ends_on": end, "state": state, "active": active}),
        );
    }
    let args = json!({"from": "2026-12-01", "to": "2026-12-01"});
    let out = run(&db, &c, &root(), args.clone());
    assert_eq!(row_ids(&out), ["overlap", "backwards"]);
    assert_eq!(out["rows"][0]["end_day"], "2026-12-01");
    assert_eq!(out["rows"][1]["end"], Value::Null);
    assert_eq!(out["rows"][1]["end_day"], "2026-12-01");
    assert_eq!(out["rows"][1]["lane"], false);
    assert_eq!(out["rows"][1]["lane_label"], false);
    assert_eq!(out["records"], 2);
    let mut filtered = args.clone();
    filtered["active"] = json!(true);
    filtered["kind"] = json!("CALL");
    let out = run(&db, &c, &root(), filtered);
    assert_eq!(row_ids(&out), ["overlap"]);
    assert_eq!(
        out["filters_applied"],
        json!({"active": true, "kind": "CALL"})
    );
    views::set_record_cap(2);
    let err = views::run(&db, &c, &root(), "schedule", &args).unwrap_err();
    assert_eq!((err.0, err.1), (422, "too_many_records"));
    assert!(err.2.contains("reads 3 records"), "{err:?}");
    views::set_record_cap(views::RECORD_CAP);
    for condition in ["kind", "1 / 0 > 0", "starts_on < ends_on && null"] {
        c["views"]["schedule"]["where"] = json!(condition);
        assert_eq!(
            run(&db, &c, &root(), args.clone())["records"],
            0,
            "{condition}"
        );
    }
}

#[test]
fn calendar_sorts_date_end_lane_label_and_id_before_limiting() {
    let _reset = Reset;
    let (db, mut c) = open(CONTRACT);
    keelson_core::set_time(Some(CLOCK));
    put(&db, "Job", "a", json!({"title": "Zulu"}));
    put(&db, "Job", "z", json!({"title": "Alpha"}));
    for (id, date, end, lane) in [
        ("a-day", "2026-12-01T16:00:00Z", "2026-12-02T00:00:00Z", "z"),
        ("b-end", STAMP, "2026-12-02T00:00:00Z", "z"),
        ("c-lane", STAMP, "2026-12-01T00:00:00Z", "a"),
        ("e-id", STAMP, "2026-12-01T00:00:00Z", "z"),
        ("d-first", STAMP, "2026-12-01T00:00:00Z", "z"),
    ] {
        entry(
            &db,
            id,
            json!({"starts_at": date, "ends_at": end, "resource": lane}),
        );
    }
    let out = run(&db, &c, &root(), json!({}));
    assert_eq!(
        row_ids(&out),
        ["d-first", "e-id", "c-lane", "b-end", "a-day"]
    );
    c["views"]["schedule"]["limit"] = json!(2);
    let out = run(&db, &c, &root(), json!({}));
    assert_eq!(row_ids(&out), ["d-first", "e-id"]);
    assert_eq!(out["rows"][0]["lane"], "z");
    assert_eq!(out["rows"][0]["lane_label"], "Alpha");
    assert_eq!(out["rows"][0]["label"], "Alpha");
    assert_eq!(out["rows"][0]["label_field"], "resource");
    assert_eq!(out["records"], 5);
    assert_eq!(out["limit"], 2);
    assert_eq!(out["truncated"], true);
}

#[test]
fn calendar_batches_links_and_keeps_legend_with_no_rows() {
    let _reset = Reset;
    let (db, c) = open(CONTRACT);
    keelson_core::set_time(Some(CLOCK));
    for i in 0..55 {
        let job = if i == 0 {
            "job,00".to_string()
        } else {
            format!("job{i:02}")
        };
        put(
            &db,
            "Job",
            &job,
            json!({"title": format!("Title {i}"), "state": "HELD"}),
        );
        entry(&db, &format!("entry{i:02}"), json!({"project": job}));
    }
    let out = run(&db, &c, &root(), json!({}));
    assert_eq!(out["records"], 55);
    for (i, row) in out["rows"].as_array().unwrap().iter().enumerate() {
        assert_eq!(row["label"], format!("Title {i}"));
        assert_eq!(row["label_field"], "project.title");
        assert_eq!(row["colour"], "HELD");
        assert_eq!(row["colour_field"], "project.state");
    }
    let empty = run(&db, &c, &root(), json!({"kind": "VISIT"}));
    assert_eq!(empty["rows"], json!([]));
    assert_eq!(empty["colours"], out["colours"]);
    assert_eq!(
        empty["colours"],
        json!([
            {"field": "project.state", "value": "HELD", "index": 0},
            {"field": "project.state", "value": "OPEN", "index": 1},
            {"field": "kind", "value": "CALL", "index": 2},
            {"field": "kind", "value": "VISIT", "index": 3}
        ])
    );
}

#[test]
fn calendar_link_access_and_fallback() {
    let _reset = Reset;
    let (db, mut c) = open(CONTRACT);
    keelson_core::set_time(Some(CLOCK));
    put(
        &db,
        "Job",
        "j1",
        json!({"title": "Mine", "owner": "a", "state": "HELD"}),
    );
    put(
        &db,
        "Job",
        "j2",
        json!({"title": "Other", "owner": "b", "state": "OPEN"}),
    );
    put(&db, "Job", "j3", json!({"title": "", "owner": "a"}));
    entry(&db, "e1", json!({"project": "j1", "resource": "j1"}));
    entry(&db, "e2", json!({"project": "j2", "resource": "j2"}));
    entry(&db, "e3", json!({"project": "j3"}));
    entry(&db, "e4", json!({"owner": "b"}));
    let staff = who("a", &["staff"]);
    let out = run(&db, &c, &staff, json!({}));
    assert_eq!(row_ids(&out), ["e1", "e2", "e3"]);
    assert_eq!(out["rows"][0]["label"], "Mine");
    assert_eq!(out["rows"][0]["colour"], "HELD");
    assert_eq!(out["rows"][1]["lane"], "j2");
    assert_eq!(out["rows"][1]["lane_label"], Value::Null);
    for r in &out["rows"].as_array().unwrap()[1..] {
        assert_eq!(r["label"], "CALL");
        assert_eq!(r["label_field"], "kind");
        assert_eq!(r["colour_field"], "kind");
    }
    assert_eq!(
        out["calendar"]["colour_by"],
        json!(["project.state", "kind"])
    );
    let viewer = run(&db, &c, &who("a", &["viewer"]), json!({}));
    assert_eq!(viewer["calendar"]["colour_by"], json!(["kind"]));
    assert_eq!(viewer["calendar"]["label"], json!(["kind"]));
    assert_eq!(
        viewer["colours"][0],
        json!({"field": "kind", "value": "CALL", "index": 0})
    );
    assert_eq!(viewer["rows"][0]["lane_label"], Value::Null);
    c["views"]["schedule"]["calendar"]["label"] = json!("project.title");
    c["views"]["schedule"]["calendar"]["colour_by"] = json!("project.state");
    let out = run(&db, &c, &staff, json!({"resource": "j2"}));
    assert_eq!(row_ids(&out), ["e2"]);
    for key in ["colour", "colour_field", "label", "label_field"] {
        assert_eq!(out["rows"][0][key], Value::Null);
    }
    let out = run(&db, &c, &who("a", &["viewer"]), json!({}));
    assert!(out["calendar"].get("label").is_none());
    assert!(out["calendar"].get("colour_by").is_none());
}

#[test]
fn calendar_batches_lane_and_event_labels_through_links() {
    let _reset = Reset;
    let (db, mut c) = open(CONTRACT);
    keelson_core::set_time(Some(CLOCK));
    c["entities"]["Job"]["label"] = json!("{title} / {parent.title}");
    c["views"]["schedule"]["calendar"]["label"] = json!(["project", "resource", "kind"]);
    for i in 0..105 {
        let parent = format!("parent,{i:03}");
        let lane = format!("lane,{i:03}");
        let project = format!("project,{i:03}");
        put(&db, "Job", &parent, json!({"title": format!("Group {i:03}")}));
        put(&db, "Job", &lane, json!({"title": "Lane", "parent": parent}));
        put(&db, "Job", &project, json!({"title": "Project", "parent": parent, "state": "HELD"}));
        entry(&db, &format!("entry{i:03}"), json!({"resource": lane, "project": project}));
    }
    entry(&db, "lane-only", json!({"resource": "lane,000"}));

    let before = db.reads().queries;
    let out = run(&db, &c, &who("a", &["manager"]), json!({}));
    let queries = db.reads().queries - before;
    assert!(queries < 30, "calendar used {queries} queries");
    assert_eq!(out["records"], 106);
    for row in out["rows"].as_array().unwrap() {
        if row["id"] == "lane-only" {
            assert_eq!(row["label"], "Lane / Group 000");
            assert_eq!(row["label_field"], "resource");
            continue;
        }
        let i = row["id"].as_str().unwrap().strip_prefix("entry").unwrap();
        assert_eq!(row["lane_label"], format!("Lane / Group {i}"));
        assert_eq!(row["label"], format!("Project / Group {i}"));
        assert_eq!(row["label_field"], "project");
        assert_eq!(row["colour"], "HELD");
    }
}

#[test]
fn calendar_falls_back_when_any_linked_label_part_is_unreadable() {
    let _reset = Reset;
    let (db, mut c) = open(CONTRACT);
    keelson_core::set_time(Some(CLOCK));
    c["entities"]["Job"]["label"] = json!("{title} / {parent.title}");
    c["views"]["schedule"]["calendar"]["label"] = json!(["project", "resource", "kind"]);
    put(&db, "Job", "group", json!({"title": "Closed group", "owner": "b"}));
    put(&db, "Job", "job", json!({"title": "Visible job", "owner": "a", "parent": "group"}));
    entry(&db, "e1", json!({"project": "job", "resource": "job"}));

    let fallback = |c: &Value, actor: &Actor| {
        let out = run(&db, c, actor, json!({}));
        assert_eq!(out["calendar"]["label"], json!(["kind"]));
        assert_eq!(out["rows"][0]["lane"], "job");
        assert_eq!(out["rows"][0]["lane_label"], Value::Null);
        assert_eq!(out["rows"][0]["label"], "CALL");
        assert_eq!(out["rows"][0]["label_field"], "kind");
    };
    // Staff may read the job, but the group record belongs to someone else.
    fallback(&c, &who("a", &["staff"]));

    let manager = who("a", &["manager"]);
    c["entities"]["Job"]["fields"]["parent"]["read"] = json!(["viewer"]);
    fallback(&c, &manager);

    c["entities"]["Job"]["fields"]["parent"].as_object_mut().unwrap().remove("read");
    c["entities"]["Job"]["label"] = json!("{title} / {parent.private_state}");
    c["entities"]["Job"]["fields"]["private_state"]["read"] = json!(["viewer"]);
    fallback(&c, &manager);
}

#[test]
fn calendar_redacts_discovery_meta_and_run_and_withholds_hidden_sources() {
    let _reset = Reset;
    let (db, mut c) = open(CONTRACT);
    keelson_core::set_time(Some(CLOCK));
    c["views"]["schedule"]["calendar"]["colour_by"] = json!([
        "project.private_state",
        "private_project.state",
        "private_kind"
    ]);
    c["views"]["schedule"]["calendar"]["label"] = json!(["project.private_state", "display_kind"]);
    entry(&db, "e1", json!({}));
    let mut app = app(db, c);
    let actor = who("a", &["staff"]);
    let listed = mcp(&mut app, &actor, "list_views", json!({}));
    let meta = get(&mut app, &actor, "/api/v1/meta");
    let run = get(&mut app, &actor, "/api/v1/views/schedule");
    let discovery = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "schedule")
        .unwrap();
    assert_eq!(discovery["date"], "starts_at");
    assert_eq!(discovery["layout"], "calendar");
    assert_eq!(discovery["measures"], json!([]));
    assert_eq!(discovery["group_by"], json!([]));
    for def in [
        &discovery["calendar"],
        &meta["views"]["schedule"]["calendar"],
        &run["calendar"],
    ] {
        assert!(def.get("colour_by").is_none());
        assert_eq!(def["label"], json!(["display_kind"]));
    }
    for value in [&listed, &meta, &run] {
        let s = value.to_string();
        for hidden in ["private_state", "private_project", "private_kind"] {
            assert!(!s.contains(hidden), "{hidden}: {s}");
        }
    }
    assert_eq!(run["rows"][0]["label"], "CALL");
    assert_eq!(run["colours"], json!([]));
    assert_eq!(mcp(&mut app, &actor, "describe_app", json!({})), meta);

    let original = app.contract.clone();
    let mut assert_withheld = |field: Option<&str>, actor: &Actor| {
        app.contract = original.clone();
        if let Some(f) = field {
            app.contract["entities"]["Entry"]["fields"][f]["read"] = json!(["manager"]);
        }
        let err =
            keelson_core::route(&mut app, actor, "GET", "/api/v1/views/schedule", "").unwrap_err();
        assert_eq!((err.0, err.1), (404, "not_found"), "{field:?}");
        let list = mcp(&mut app, actor, "list_views", json!({}));
        assert!(!list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "schedule"));
        assert!(get(&mut app, actor, "/api/v1/meta")["views"]
            .get("schedule")
            .is_none());
    };
    for field in ["starts_at", "ends_at", "resource", "state", "kind"] {
        assert_withheld(Some(field), &actor);
    }
    assert_withheld(None, &who("a", &["blocked"]));
}

#[test]
fn calendar_rest_mcp_and_contract_case() {
    let _reset = Reset;
    let (db, c) = open(CONTRACT);
    keelson_core::set_time(Some(CLOCK));
    entry(&db, "e1", json!({}));
    let mut app = app(db, c);
    let actor = who("a", &["staff"]);
    let rest = get(
        &mut app,
        &actor,
        "/api/v1/views/schedule?from=2026-12-01&to=2026-12-01&kind=CALL",
    );
    let mcp = mcp(
        &mut app,
        &actor,
        "run_view",
        json!({
            "name": "schedule", "from": "2026-12-01", "to": "2026-12-01", "filters": {"kind": "CALL"}
        }),
    );
    assert_eq!(rest, mcp);
    assert_eq!(rest["records"], 1);

    cases::set_scratch(crate::scratch_db);
    let case = json!({
        "name": "calendar by date", "given": {"Entry": [
            {"id": "e1", "starts_at": STAMP, "state": "ACTIVE", "owner": "a", "kind": "CALL"}
        ]},
        "when": {"view": {"name": "schedule", "as": {"user": "a", "roles": ["staff"]},
                           "from": "2026-12-01", "to": "2026-12-01"}},
        "expect": {"view": {"rows": [{"day": "2026-12-01", "label": "CALL"}], "records": 1}}
    });
    assert!(cases::check(&app.contract, &case).is_empty());
    let result = cases::run(&app.contract, &case);
    assert_eq!(result["passed"], true, "{result}");
}

#[test]
fn calendar_contract_cases_check_the_same_bounds_and_group_as_the_view() {
    let (db, c) = open(CONTRACT);
    for args in [
        json!({"from": STAMP, "to": "2026-12-01"}),
        json!({"from": "2026-12-01"}),
        json!({"from": "2026-12-02", "to": "2026-12-01"}),
        json!({"group": {}}),
    ] {
        let result = views::run(&db, &c, &root(), "schedule", &args).unwrap_err();
        let mut action = args;
        action["name"] = json!("schedule");
        let case = json!({"name": "check calendar arguments", "when": {"view": action}, "expect": {"view": {"records": 0}}});
        assert_eq!(cases::check(&c, &case), [format!("when[0].view: {}", result.2)]);
    }
}
