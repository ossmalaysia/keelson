use crate::test_support::{open, root, who};
use keelson_core::auth::{Actor, Scope};
use keelson_core::{changes, mcp, params, route, App};
use serde_json::{json, Value};

const CONTRACT: &str = "app: { name: Changes }\nentities:\n  Deal:\n    fields: { name: { type: text } }\n    invariants: [{id: named, expr: 'name != null', message: Give the deal a name}]\n";
const OLD: &str = "old/one?draft#";
const FINDING: &str = "Private finding; they stay as they are but cannot be saved until fixed";

fn fixture() -> App {
    let (db, contract) = open(CONTRACT);
    changes::ensure(&db).unwrap();
    changes::record_version(&db, CONTRACT, "root", None, "first").unwrap();
    let report = json!({"class": "breaking", "impact": [FINDING], "already_true": [FINDING],
        "tests": {"passed": 76, "failed": 1, "results": [{"name": "Example", "passed": false, "failures": ["Expected a deal"]}]}});
    let add = |id: &str, status: &str, at: &str, report: Value| {
        db.execute("INSERT INTO _changes (id, status, summary, yaml, base_version, report, created_by, surface, created_at, cases)
            VALUES (?1, ?2, ?1, ?3, 1, ?4, 'builder', 'mcp', ?5, '[{\"name\":\"Example\"}]')",
            params![id, status, CONTRACT, report.to_string(), at]).unwrap();
    };
    add(OLD, "proposed", "2026-01-01", report);
    add("new", "proposed", "2026-02-01", json!({"class": "additive", "already_true": []}));
    for n in 0..28 {
        add(&format!("applied-{n:02}"), "applied", "2026-03-01", json!({"class": "additive", "tests": {"not_run": "No scratch database"}}));
    }
    changes::record_version(&db, CONTRACT, "root", Some("applied-27"), "applied").unwrap();
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

fn builder() -> Actor {
    Actor { scope: Scope::Build, ..who("builder", &[]) }
}

fn get(app: &mut App, actor: &Actor, suffix: &str) -> Value {
    let (status, v) = route(app, actor, "GET", &format!("/api/v1/changes{suffix}"), "").unwrap();
    assert_eq!(status, 200, "{v}");
    v
}

fn ids(page: &Value) -> Vec<&str> {
    page["items"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect()
}

#[test]
fn changes_list_pages_are_light_and_stable() {
    keelson_core::cases::set_scratch(crate::scratch_db);
    let mut app = fixture();
    let a = builder();
    let first = get(&mut app, &a, "");
    assert_eq!(first["limit"], 25);
    assert_eq!(first["offset"], 0);
    assert_eq!(first["total"], 30);
    assert_eq!(first["next_offset"], 25);
    let second = get(&mut app, &a, "?limit=25&offset=25");
    assert_eq!(second["offset"], 25);
    assert_eq!(second["total"], 30);
    assert!(second.get("next_offset").is_none());
    let expected: Vec<String> = ["new".into(), OLD.into()].into_iter().chain((0..28).rev().map(|n| format!("applied-{n:02}"))).collect();
    assert_eq!(ids(&first).len(), 25);
    assert_eq!(ids(&first).into_iter().chain(ids(&second)).collect::<Vec<_>>(), expected);
    assert_eq!(first["items"][0]["tests"], Value::Null);
    assert_eq!(first["items"][1], json!({"id": OLD, "status": "proposed", "summary": OLD, "base_version": 1,
        "created_by": "builder", "surface": "mcp", "created_at": "2026-01-01", "decided_by": null, "decided_at": null,
        "note": null, "version": null, "class": "breaking", "tests": {"passed": 76, "failed": 1}, "updating": true}));
    assert_eq!(first["items"][2]["version"], 2);
    assert_eq!(first["items"][2]["tests"], Value::Null);
    for c in first["items"].as_array().unwrap().iter().chain(second["items"].as_array().unwrap()) {
        for key in ["report", "contract", "cases", "yaml"] {
            assert!(c.get(key).is_none(), "{key} in {c}");
        }
    }
    assert_eq!(get(&mut app, &a, "?limit=0")["limit"], 1);
    assert_eq!(get(&mut app, &a, "?limit=201")["limit"], 200);
    let past = get(&mut app, &a, "?offset=99");
    assert_eq!(past, json!({"items": [], "total": 30, "limit": 25, "offset": 99}));
}

#[test]
fn changes_list_reports_are_redacted_for_the_viewer() {
    let mut app = fixture();
    let a = builder();
    let light = get(&mut app, &a, "?limit=1&offset=1");
    assert_eq!(ids(&light), [OLD]);
    assert_eq!(light["next_offset"], 2);
    assert!(!light.to_string().contains(FINDING));
    let page = "?report=1&limit=1&offset=1";
    let full = get(&mut app, &a, page);
    assert_eq!(ids(&full), [OLD]);
    assert_eq!(full["next_offset"], 2);
    let c = &full["items"][0];
    assert_eq!(c["report"]["tests"]["results"][0]["name"], "Example");
    for key in ["version", "class", "tests", "contract", "cases"] {
        assert!(c.get(key).is_none(), "{key} in {c}");
    }
    let id = format!("/{}", keelson_core::path_encode(OLD));
    let detail = get(&mut app, &a, &id);
    assert_eq!(detail["contract"], CONTRACT);
    assert_eq!(detail["cases"][0]["name"], "Example");
    let brief = get(&mut app, &a, &format!("{id}?contract=0"));
    assert_eq!(brief, *c);
    for report in [&c["report"], &detail["report"], &brief["report"]] {
        assert!(!report.to_string().contains(FINDING), "{report}");
        assert!(report["impact"][0].as_str().unwrap().contains("admins only"));
    }
    assert_eq!(get(&mut app, &root(), page)["items"][0]["report"]["impact"][0], FINDING);
    assert_eq!(get(&mut app, &root(), &id)["report"]["impact"][0], FINDING);
}

#[test]
fn changes_list_surfaces_bad_queries_and_database_errors() {
    let mut app = fixture();
    let a = builder();
    for (query, code, field) in [("limit=bad", "bad_request", "limit"), ("offset=-1", "bad_request", "offset"),
        ("report=bad", "bad_request", "report"), ("q=Deal", "unknown_filter", "q")] {
        let err = route(&mut app, &a, "GET", &format!("/api/v1/changes?{query}"), "").unwrap_err();
        assert_eq!((err.0, err.1, err.3.as_deref()), (400, code, Some(field)));
    }
    for suffix in ["", "?report=1", "/new", "/new?contract=0"] {
        let err = route(&mut app, &who("reader", &[]), "GET", &format!("/api/v1/changes{suffix}"), "").unwrap_err();
        assert_eq!(err.0, 403);
    }
    app.db.execute_batch("DROP TABLE _contract_versions").unwrap();
    assert_eq!(route(&mut app, &a, "GET", "/api/v1/changes", "").unwrap_err().1, "db_error");
    app.db.execute_batch("DROP TABLE _changes").unwrap();
    assert_eq!(route(&mut app, &a, "GET", "/api/v1/changes?report=1", "").unwrap_err().1, "db_error");
}

#[test]
fn changes_list_plan_uses_both_indexes() {
    let app = fixture();
    let sql = format!("EXPLAIN QUERY PLAN {}", changes::list_sql(false));
    let mut st = app.db.prepare(&sql).unwrap();
    let plan = st.query_map(params![25, 5], |r| r.get::<_, String>(3)).unwrap().collect::<Result<Vec<_>, _>>().unwrap().join("\n");
    eprintln!("{plan}");
    assert!(plan.contains("SCAN _changes USING INDEX _changes_list_order"), "{plan}");
    assert!(plan.contains("SEARCH _contract_versions USING COVERING INDEX _contract_versions_change (change_id=?)"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE") && !plan.contains("SCAN _contract_versions"), "{plan}");
}

#[test]
fn changes_list_mcp_keeps_reports_and_can_read_one_change() {
    let mut app = fixture();
    let a = builder();
    let call = |app: &mut App, name: &str, args: Option<Value>| -> Value {
        let mut p = json!({"name": name});
        if let Some(args) = args { p["arguments"] = args; }
        let r = mcp::handle(app, &a, &json!({"id": 1, "method": "tools/call", "params": p})).unwrap();
        assert_eq!(r["result"]["isError"], false, "{r}");
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let full = call(&mut app, "list_changes", None);
    assert_eq!(full["limit"], 200);
    assert_eq!(full["items"][1]["report"]["class"], "breaking");
    assert_eq!(call(&mut app, "list_changes", Some(json!({"limit": null, "offset": null}))), full);
    for args in [json!({"limit": 1}), json!({"offset": 1})] {
        let page = call(&mut app, "list_changes", Some(args));
        assert!(page["items"][0].get("report").is_none());
        assert!(page["items"][0]["class"].is_string());
    }
    let brief = call(&mut app, "get_change", Some(json!({"id": OLD})));
    assert_eq!(brief, full["items"][1]);
    let detail = call(&mut app, "get_change", Some(json!({"id": OLD, "contract": true})));
    assert_eq!(detail["contract"], CONTRACT);
    assert_eq!(detail["cases"][0]["name"], "Example");
    assert_eq!(detail["report"], brief["report"]);
    for (actor, allowed) in [(&a, true), (&who("reader", &[]), false)] {
        let r = mcp::handle(&mut app, actor, &json!({"id": 1, "method": "tools/list"})).unwrap();
        let tools = r["result"]["tools"].as_array().unwrap();
        for name in ["list_changes", "get_change"] {
            let tool = tools.iter().find(|t| t["name"] == name);
            assert_eq!(tool.is_some(), allowed, "{name}");
            if let Some(tool) = tool { assert_eq!(tool["annotations"]["readOnlyHint"], true); }
        }
    }
}
