use crate::test_support::*;
use keelson_core::{access, check_contract, listing, views};
use serde_json::{json, Value};
fn ids(v: &Value) -> std::collections::BTreeSet<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}
const CONTRACT: &str = include_str!("view_contract.yaml");
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        listing::set_strategy(listing::Strategy::Auto);
        views::set_record_cap(views::RECORD_CAP);
        keelson_core::set_time(None);
    }
}
fn fixture() -> (keelson_core::db::Db, Value) {
    let (db, c) = open(CONTRACT);
    keelson_core::set_time(Some(1_795_982_400_000));
    for (id, owner) in [("c1", "a"), ("c2", "b")] {
        insert_raw(
            &db,
            "Customer",
            id,
            Some("2026-01-01"),
            Some("2026-01-01"),
            &json!({"name": format!("Customer {id}"), "owner": owner}).to_string(),
        );
    }
    for (i, status, currency, value, owner, at) in [
        (
            0,
            json!("OPEN"),
            "MYR",
            json!(0.1),
            "a",
            "2026-10-31T16:30:00Z",
        ),
        (
            1,
            json!("OPEN"),
            "MYR",
            json!(0.2),
            "a",
            "2026-10-31T15:30:00Z",
        ),
        (
            2,
            json!("OPEN"),
            "MYR",
            Value::Null,
            "b",
            "2026-11-01T00:00:00Z",
        ),
        (
            3,
            Value::Null,
            "SGD",
            json!(1.235),
            "a",
            "2026-11-01T00:00:00Z",
        ),
        (
            4,
            json!("LOST"),
            "MYR",
            json!(100),
            "a",
            "2026-11-01T00:00:00Z",
        ),
        (
            5,
            json!("WON"),
            "SGD",
            json!(9),
            "b",
            "2026-11-01T00:00:00Z",
        ),
    ] {
        insert_raw(&db,"Deal",&format!("d{i}"),Some(at),Some(at),&json!({"status":status,"currency":currency,"value":value,"owner":owner,"closed_at":at,"due":"2026-11-01","secret":i,"customer":if i%2==0 {"c1"} else {"c2"},"flag":true}).to_string());
    }
    (db, c)
}
#[test]
fn view_validation_errors() {
    let base: Value = serde_yaml::from_str(CONTRACT).unwrap();
    assert!(check_contract(&base).is_empty());
    for (key, val, needle) in [
        ("other", json!(1), "unknown key"),
        ("on", json!("Missing"), "entity"),
        ("where", json!("status =="), "where:"),
        ("where", json!("bogus == 1"), "own field"),
        ("where", json!("customer.name == 'A'"), "own field"),
        ("group_by", json!(["bogus"]), "group_by"),
        ("group_by", json!(["file"]), "group_by"),
        ("group_by", json!(["month(status)"]), "group_by"),
        ("group_by", json!(["day(customer.name)"]), "group_by"),
        ("measures", json!({}), "at least one"),
        ("measures", json!({"x":"avg(value)"}), "count()"),
        ("measures", json!({"x":"sum(status)"}), "count()"),
        ("measures", json!({"x":"sum(customer.value)"}), "own field"),
        ("measures", json!({"Bad":"count()"}), "measure `Bad`"),
        ("date", json!("status"), "date:"),
        ("filters", json!(["doubled"]), "stored"),
        ("filters", json!(["value"]), "stored"),
        ("filters", json!(["closed_at"]), "stored"),
        ("sort", json!("bogus"), "sort:"),
        ("limit", json!(0), "1..1000"),
        ("limit", json!(1001), "1..1000"),
        ("limit", json!(1.5), "1..1000"),
        ("group_by", json!("status"), "list"),
        ("filters", json!([1]), "list"),
    ] {
        let mut c = base.clone();
        c["views"]["pipeline"][key] = val;
        let errors = check_contract(&c);
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("views.pipeline:") && e.contains(needle)),
            "{key}: {errors:?}"
        );
    }
    for name in ["Bad", "1bad", "bad-name", ""] {
        let mut c = base.clone();
        c["views"][name] = json!({"on":"Deal","measures":{"n":"count()"}});
        assert!(check_contract(&c)
            .iter()
            .any(|e| e.contains("name must match")));
    }
}
#[test]
fn view_currency_validation() {
    let mut c: Value = serde_yaml::from_str(CONTRACT).unwrap();
    c["views"]["pipeline"]["group_by"] = json!(["status"]);
    for (condition, valid) in [
        ("currency == 'MYR'", true),
        ("status == 'OPEN' && (currency == 'MYR' && flag)", true),
        ("currency == 'MYR' || currency == 'SGD'", false),
        ("!(currency == 'MYR')", false),
        ("currency in ['MYR']", false),
        ("status == 'currency == MYR'", false),
    ] {
        c["views"]["pipeline"]["where"] = json!(condition);
        let errs = check_contract(&c);
        assert_eq!(errs.is_empty(), valid, "{condition}: {errs:?}");
        if !valid {
            assert!(errs.iter().any(|s| s == "views.pipeline: value adds up value in different currencies: add currency to group_by"));
        }
    }
    c["entities"]["Deal"]["fields"]["value"]["currency"] = json!("MYR");
    assert!(check_contract(&c).is_empty());
}
#[test]
fn view_groups_sums_empty_sort_and_totals() {
    let _reset = Reset;
    let (db, mut c) = fixture();
    // Include the null status explicitly: null != LOST is not true in the expression language.
    c["views"]["pipeline"]["where"] = json!("true");
    let out = views::run(&db, &c, &root(), "pipeline", &json!({})).unwrap();
    let rows = out["rows"].as_array().unwrap();
    let open = rows.iter().find(|r| r["status"] == "OPEN").unwrap();
    assert_eq!(open["value"], json!(0.3));
    assert_eq!(open["value_empty"], 1);
    assert_eq!(open["deals"], 3);
    assert_eq!(open["deals_empty"], 0);
    let null = rows.iter().find(|r| r["status"].is_null()).unwrap();
    assert_eq!(null["value"], 1.24);
    assert!(rows.last().unwrap()["status"].is_null());
    assert_eq!(out["records"], 6);
    let totals = views::run(&db, &c, &root(), "totals", &json!({})).unwrap();
    assert_eq!(totals["rows"][0]["deals"], 6);
    assert_eq!(totals["rows"][0]["doubled_empty"], 1);
    c["views"]["pipeline"]["sort"] = json!("-value");
    c["views"]["pipeline"]["limit"] = json!(1);
    let out = views::run(&db, &c, &root(), "pipeline", &json!({})).unwrap();
    assert_eq!(out["rows"][0]["value"], 100.0);
    assert_eq!(out["groups_total"], 4);
    assert_eq!(out["truncated"], true);
    c["views"]["totals"]["where"] = json!("false");
    let out = views::run(&db, &c, &root(), "totals", &json!({})).unwrap();
    assert_eq!(
        out["rows"],
        json!([{"deals":0,"deals_empty":0,"doubled":0.0,"doubled_empty":0}])
    );
}
#[test]
fn view_timezone_clock_and_drill() {
    let _reset = Reset;
    let (db, c) = fixture();
    let out = views::run(
        &db,
        &c,
        &root(),
        "monthly",
        &json!({"from":"2026-11-01","to":"2026-11-01"}),
    )
    .unwrap();
    assert_eq!(out["records"], 5);
    assert_eq!(out["timezone"], "+08:00");
    assert_eq!(out["date"]["field"], "closed_at");
    for r in out["rows"].as_array().unwrap() {
        assert_eq!(r["month(closed_at)"], "2026-11");
        assert_eq!(r["day(closed_at)"], "2026-11-01");
        assert_eq!(r["day(due)"], "2026-11-01");
        let group = json!({"month(closed_at)":r["month(closed_at)"],"day(closed_at)":r["day(closed_at)"],"day(due)":r["day(due)"],"currency":r["currency"]});
        let drill = views::run(
            &db,
            &c,
            &root(),
            "monthly",
            &json!({"from":"2026-11-01","to":"2026-11-01","group":group}),
        )
        .unwrap();
        assert_eq!(
            drill["records"].as_array().unwrap().len() as u64,
            r["deals"].as_u64().unwrap()
        );
        let expected = if r["currency"] == "MYR" {
            json!(["d0", "d2", "d4"])
        } else {
            json!(["d3", "d5"])
        };
        // records made in the same moment: the order among them is not part of this test
        let mut got: Vec<String> = drill["records"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        got.sort();
        assert_eq!(json!(got), expected);
        assert_eq!(drill["truncated"], false);
    }
    let oct = views::run(&db, &c, &root(), "monthly", &json!({"to":"2026-10-31"})).unwrap();
    assert_eq!(oct["rows"][0]["month(closed_at)"], "2026-10");
    assert_eq!(oct["records"], 1);
}
#[test]
fn view_access_reference_strategies_and_definitions() {
    let _reset = Reset;
    let (db, c) = fixture();
    for actor in [
        root(),
        who("a", &["boss"]),
        who("a", &["own"]),
        who("b", &["own"]),
        who("a", &["none"]),
    ] {
        if actor.roles == ["none"] {
            assert!(views::list(&c, &actor).is_empty());
            assert_eq!(
                views::run(&db, &c, &actor, "pipeline", &json!({}))
                    .unwrap_err()
                    .0,
                404
            );
            continue;
        }
        let reference =
            listing::reference(&db, &c, &actor, "Deal", &c["entities"]["Deal"], "").unwrap();
        let expected: Vec<_> = reference["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| {
                let x = keelson_expr::parse("status != 'LOST'").unwrap();
                keelson_expr::eval(&x, &keelson_engine::bindings(&c["entities"]["Deal"], r)).ok()
                    == Some(json!(true))
                    && r["closed_at"].as_str().unwrap() >= "2026-10-31T16:00:00Z"
            })
            .map(|r| r["id"].clone())
            .collect();
        // `as_of` is the time of each run (milliseconds): compare everything else
        let run = |actor: &keelson_core::auth::Actor| {
            let mut v =
                views::run(&db, &c, actor, "pipeline", &json!({"from":"2026-11-01"})).unwrap();
            v.as_object_mut().unwrap().remove("as_of");
            v
        };
        let auto = run(&actor);
        assert_eq!(auto["records"].as_u64().unwrap(), expected.len() as u64);
        for strategy in [
            listing::Strategy::Reference,
            listing::Strategy::CorruptAccess,
            listing::Strategy::Auto,
        ] {
            listing::set_strategy(strategy);
            assert_eq!(run(&actor), auto);
        }
        if actor.roles == ["own"] {
            for name in [
                "secret_where",
                "secret_group",
                "secret_date",
                "secret_filter",
                "secret_sort",
                "secret_default_sort",
            ] {
                assert_eq!(
                    views::run(&db, &c, &actor, name, &json!({})).unwrap_err().0,
                    404
                );
                assert!(!views::list(&c, &actor).iter().any(|v| v["name"] == name));
                assert!(access::contract_for(&c, &actor)["views"]
                    .get(name)
                    .is_none());
            }
            assert!(auto["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r.get("secret").is_none() && r.get("secret_empty").is_none()));
            assert_eq!(
                auto["measures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|m| m["name"] == "secret")
                    .unwrap()["hidden"],
                true
            );
            assert!(
                access::contract_for(&c, &actor)["views"]["pipeline"]["measures"]
                    .get("secret")
                    .is_none()
            );
        }
    }
}
#[test]
fn view_ref_labels_are_access_checked() {
    let _reset = Reset;
    let (db, c) = fixture();
    let out = views::run(&db, &c, &who("a", &["own"]), "customers", &json!({})).unwrap();
    let rows = out["rows"].as_array().unwrap();
    assert_eq!(
        rows.iter().find(|r| r["customer"] == "c1").unwrap()["customer_label"],
        "Customer c1"
    );
    assert!(rows
        .iter()
        .find(|r| r["customer"] == "c2")
        .unwrap()
        .get("customer_label")
        .is_none());
}
#[test]
fn view_cap_arguments_and_rest() {
    let _reset = Reset;
    let (db, c) = fixture();
    for args in [
        json!({"nope":1}),
        json!({"group":{}}),
        json!({"from":"nonsense"}),
        json!({"owner":{}}),
        json!({"group":{"status":"OPEN","currency":"MYR","extra":0}}),
    ] {
        assert_eq!(
            views::run(&db, &c, &root(), "pipeline", &args)
                .unwrap_err()
                .0,
            400
        );
    }
    assert_eq!(
        views::run(&db, &c, &root(), "totals", &json!({"from":"2026-01-01"}))
            .unwrap_err()
            .0,
        400
    );
    for query in ["group=x&group.status=OPEN", "group.status=OPEN&group=x"] {
        assert_eq!(
            keelson_core::handle(
                &db,
                &c,
                &root(),
                "GET",
                &format!("/api/v1/views/pipeline?{query}"),
                ""
            )
            .unwrap_err()
            .0,
            400
        );
    }
    views::set_record_cap(2);
    let err = views::run(&db, &c, &root(), "pipeline", &json!({})).unwrap_err();
    assert_eq!(err.0, 422);
    assert_eq!(err.1, "too_many_records");
    assert!(err.2.contains("reads 6 records"));
    assert!(views::run(&db, &c, &root(), "pipeline", &json!({"to":"2026-10-31"})).is_ok());
    views::set_record_cap(views::RECORD_CAP);
    let out = keelson_core::handle(
        &db,
        &c,
        &root(),
        "GET",
        "/api/v1/views/pipeline?owner=a&group.status=OPEN&group.currency=MYR",
        "",
    )
    .unwrap()
    .1;
    assert_eq!(ids(&out["records"]), ids(&json!(["d0", "d1"])));
    assert_eq!(out["truncated"], false);
    let out = keelson_core::handle(&db, &c, &who("a", &["own"]), "GET", "/api/v1/views", "")
        .unwrap()
        .1;
    assert_eq!(out["items"].as_array().unwrap().len(), 4);
}
#[test]
fn view_drill_truncation() {
    let _reset = Reset;
    let (db, c) = open(CONTRACT);
    for i in 0..501 {
        insert_raw(
            &db,
            "Deal",
            &format!("d{i:03}"),
            Some("2026-01-01"),
            Some("2026-01-01"),
            "{}",
        );
    }
    let out = views::run(&db, &c, &root(), "totals", &json!({"group":{}})).unwrap();
    assert_eq!(out["records"].as_array().unwrap().len(), 500);
    assert_eq!(out["truncated"], true);
}
#[test]
fn view_mcp_meta_and_openapi() {
    let _reset = Reset;
    let (db, c) = fixture();
    let mut app = keelson_core::App {
        db,
        contract: c,
        contract_path: String::new(),
        throttle: keelson_core::users::Throttle::default(),
        files: None,
    };
    let actor = who("a", &["own"]);
    let call = |app: &mut keelson_core::App, name: &str, args: Value| {
        let out=keelson_core::mcp::handle(app,&actor,&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
        assert_ne!(out["result"]["isError"], true, "{out}");
        serde_json::from_str::<Value>(out["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let definitions = call(&mut app, "describe_app", json!({}));
    assert!(definitions["views"].get("secret_where").is_none());
    assert!(definitions["views"]["pipeline"]["measures"]
        .get("secret")
        .is_none());
    let discovery = call(&mut app, "list_views", json!({}));
    assert_eq!(discovery["items"].as_array().unwrap().len(), 4);
    let out = call(
        &mut app,
        "run_view",
        json!({"name":"pipeline","filters":{"owner":"a","flag":true}}),
    );
    let direct = views::run(
        &app.db,
        &app.contract,
        &actor,
        "pipeline",
        &json!({"owner":"a","flag":true}),
    )
    .unwrap();
    assert_eq!(out, direct);
    let out = call(
        &mut app,
        "run_view",
        json!({"name":"pipeline","group":{"status":"OPEN","currency":"MYR"}}),
    );
    assert_eq!(ids(&out["records"]), ids(&json!(["d0", "d1"])));
    let tools = keelson_core::mcp::handle(
        &mut app,
        &actor,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .unwrap();
    for name in ["list_views", "run_view", "summarize"] {
        let tool = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == name)
            .unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
    let spec = json!({"entity":"Deal","group_by":["currency"],"measures":{"n":"count()","value":"sum(value)"}});
    let summary = call(&mut app, "summarize", spec.clone());
    let rest = keelson_core::handle(
        &app.db,
        &app.contract,
        &actor,
        "POST",
        "/api/v1/summarize",
        &spec.to_string(),
    )
    .unwrap()
    .1;
    assert_eq!(summary["rows"], rest["rows"]);
    assert_eq!(summary["records"], 4);
    let api = keelson_core::openapi::build(&app.contract, "http://localhost", 1);
    assert_eq!(
        api["paths"]["/api/v1/summarize"]["post"]["operationId"],
        "summarize"
    );
    assert_eq!(
        api["paths"]["/api/v1/views"]["get"]["operationId"],
        "listViews"
    );
    assert_eq!(
        api["paths"]["/api/v1/views/{name}"]["get"]["operationId"],
        "runView"
    );
}
#[test]
fn view_where_errors_null_buckets_and_metadata_fields() {
    let _reset = Reset;
    let (db, mut c) = fixture();
    c["views"]["totals"]["where"] = json!("value / 0 > 1");
    assert_eq!(
        views::run(&db, &c, &root(), "totals", &json!({})).unwrap()["records"],
        0
    );
    c["views"]["totals"]["where"] = json!("doubled");
    assert_eq!(
        views::run(&db, &c, &root(), "totals", &json!({})).unwrap()["records"],
        0
    );
    c["views"]["totals"]["where"] = json!("created_at < now()");
    c["views"]["totals"]["date"] = json!("updated_at");
    c["views"]["totals"]["group_by"] = json!(["month(created_at)", "day(updated_at)"]);
    assert!(check_contract(&c).is_empty());
    let out = views::run(&db, &c, &root(), "totals", &json!({"from":"2026-11-01"})).unwrap();
    assert_eq!(out["records"], 5);
    assert_eq!(out["rows"][0]["month(created_at)"], "2026-11");
    insert_raw(
        &db,
        "Deal",
        "empty",
        Some("2026-01-01"),
        Some("2026-01-01"),
        "{}",
    );
    c["views"]["totals"]["group_by"] = json!(["month(closed_at)", "day(due)"]);
    c["views"]["totals"]["where"] = json!("true");
    let out = views::run(&db, &c, &root(), "totals", &json!({})).unwrap();
    let row = out["rows"].as_array().unwrap().last().unwrap();
    assert_eq!(row["month(closed_at)"], Value::Null);
    assert_eq!(row["deals"], 1);
    let drill = views::run(
        &db,
        &c,
        &root(),
        "totals",
        &json!({"group":{"month(closed_at)":null,"day(due)":null}}),
    )
    .unwrap();
    assert_eq!(drill["records"], json!(["empty"]));
}

#[test]
fn view_summarize_ops_validation_and_currency() {
    let _reset = Reset;
    let (db, c) = fixture();
    let base = json!({"entity":"Deal","group_by":[],"measures":{"n":"count()"}});
    for (filter, n) in [
        (json!({"field":"status","op":"eq","value":"OPEN"}), 3),
        (
            json!({"field":"status","op":"in","value":["OPEN","WON"]}),
            4,
        ),
        (
            json!({"field":"closed_at","op":"from","value":"2026-11-01"}),
            5,
        ),
        (
            json!({"field":"closed_at","op":"to","value":"2026-10-31"}),
            1,
        ),
        (json!({"field":"status","op":"is_null","value":true}), 1),
        (json!({"field":"flag","op":"eq","value":true}), 6),
        (json!({"field":"value","op":"from","value":9}), 2),
    ] {
        let mut spec = base.clone();
        spec["filters"] = json!([filter]);
        let out = views::summarize(&db, &c, &root(), &spec).unwrap();
        assert_eq!(out["records"], n, "{spec}");
        let list = listing::list(
            &db,
            &c,
            &root(),
            "Deal",
            &c["entities"]["Deal"],
            out["rows"][0]["list_filter"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(list["total"], n);
    }
    let actor = who("a", &["own"]);
    for key in ["filters", "group_by", "measures"] {
        let mut messages = vec![];
        for f in ["secret", "unknown"] {
            let mut spec = base.clone();
            spec[key] = match key {
                "filters" => json!([{"field":f,"op":"eq","value":1}]),
                "group_by" => json!([f]),
                _ => json!({"n":format!("sum({f})")}),
            };
            let e = views::summarize(&db, &c, &actor, &spec).unwrap_err();
            assert_eq!((e.0, e.1), (400, "unknown_filter"));
            messages.push(e.2.replace(f, "FIELD"));
        }
        assert_eq!(messages[0], messages[1]);
    }
    assert_eq!(
        views::summarize(&db, &c, &who("a", &["none"]), &base)
            .unwrap_err()
            .0,
        404
    );
    let mut spec = base.clone();
    spec["measures"] = json!({"n":"count()","value":"sum(value)"});
    assert!(views::summarize(&db, &c, &root(), &spec)
        .unwrap_err()
        .2
        .contains("currencies"));
    spec["filters"] = json!([{"field":"currency","op":"eq","value":"MYR"}]);
    assert_eq!(
        views::summarize(&db, &c, &root(), &spec).unwrap()["rows"][0]["value"],
        100.3
    );
    for filter in [
        json!({"field":"status","op":"in","value":[]}),
        json!({"field":"status","op":"in","value":vec!["OPEN";51]}),
        json!({"field":"status","op":"in","value":[{}]}),
        json!({"field":"status","op":"in","value":["OPEN,WON"]}),
        json!({"field":"status","op":"is_null","value":false}),
        json!({"field":"status","op":"eq","value":{}}),
        json!({"field":"status","op":"where","value":"true"}),
    ] {
        let mut invalid = base.clone();
        invalid["filters"] = json!([filter]);
        assert_eq!(
            views::summarize(&db, &c, &root(), &invalid).unwrap_err().0,
            400
        );
    }
    for (key, value) in [
        ("where", json!("true")),
        ("limit", json!(0)),
        ("sort", json!("unknown")),
        ("measures", json!({"n":"avg(value)"})),
        ("group_by", json!(["month(status)"])),
    ] {
        let mut invalid = base.clone();
        invalid[key] = value;
        assert_eq!(
            views::summarize(&db, &c, &root(), &invalid).unwrap_err().0,
            400
        );
    }
    views::set_record_cap(2);
    assert_eq!(
        views::summarize(&db, &c, &root(), &base).unwrap_err().1,
        "too_many_records"
    );
    let mut narrow = base;
    narrow["filters"] = json!([{"field":"closed_at","op":"to","value":"2026-10-31"}]);
    assert_eq!(
        views::summarize(&db, &c, &root(), &narrow).unwrap()["records"],
        1
    );
}

#[test]
fn view_summarize_list_filters_and_named_parity() {
    let _reset = Reset;
    let (db, mut c) = fixture();
    insert_raw(
        &db,
        "Deal",
        "empty",
        Some("2026-01-01"),
        Some("2026-01-01"),
        "{}",
    );
    for groups in [
        json!(["status", "currency"]),
        json!(["month(closed_at)", "currency"]),
        json!(["day(closed_at)", "currency"]),
        json!(["customer", "currency"]),
    ] {
        let mut spec = json!({"entity":"Deal","group_by":groups,"measures":{"n":"count()","value":"sum(value)"},"sort":"-n"});
        c["views"]["equivalent"] =
            json!({"on":"Deal","group_by":groups,"measures":spec["measures"],"sort":"-n"});
        for filters in [
            json!([]),
            json!([{"field":"closed_at","op":"from","value":"2026-11-01"},{"field":"closed_at","op":"to","value":"2026-11-01"}]),
        ] {
            spec["filters"] = filters.clone();
            for actor in [root(), who("a", &["own"])] {
                let out = views::summarize(&db, &c, &actor, &spec).unwrap();
                for r in out["rows"].as_array().unwrap() {
                    let list = listing::list(
                        &db,
                        &c,
                        &actor,
                        "Deal",
                        &c["entities"]["Deal"],
                        r["list_filter"].as_str().unwrap(),
                    )
                    .unwrap();
                    assert_eq!(list["total"], r["n"], "{r}");
                }
                if filters == json!([]) {
                    let mut rows = out["rows"].clone();
                    for r in rows.as_array_mut().unwrap() {
                        r.as_object_mut().unwrap().remove("list_filter");
                    }
                    assert_eq!(
                        rows,
                        views::run(&db, &c, &actor, "equivalent", &json!({})).unwrap()["rows"]
                    );
                }
                for strategy in [
                    listing::Strategy::Reference,
                    listing::Strategy::CorruptAccess,
                    listing::Strategy::Auto,
                ] {
                    listing::set_strategy(strategy);
                    assert_eq!(
                        views::summarize(&db, &c, &actor, &spec).unwrap()["rows"],
                        out["rows"]
                    );
                }
            }
        }
    }
    let spec = json!({"entity":"Deal","group_by":["status"],"measures":{"n":"count()"},"limit":1});
    let out = views::summarize(&db, &c, &root(), &spec).unwrap();
    assert_eq!(out["truncated"], true);
    assert_eq!(out["groups_total"], 4);
}

#[test]
fn view_change_review_per_role() {
    let (db, c) = fixture();
    let mut old = c.clone();
    old.as_object_mut().unwrap().remove("views");
    let report = keelson_core::changes::report(&db, &old, &c);
    let lines = report["changes"].as_array().unwrap();
    assert!(lines
        .iter()
        .any(|l| l["kind"] == "view_added" && l["text"] == "Add view pipeline on Deal"));
    for text in [
        "Role boss gets the whole view for view pipeline",
        "Role own gets the view without measures secret for view pipeline",
        "Role none gets nothing (withheld) for view pipeline",
    ] {
        assert!(
            lines
                .iter()
                .any(|l| l["kind"] == "access_changed" && l["text"] == text),
            "{report}"
        );
    }
    let mut changed = c.clone();
    changed["views"]["pipeline"]["label"] = json!("Pipeline");
    changed["views"].as_object_mut().unwrap().remove("totals");
    let r = keelson_core::changes::report(&db, &c, &changed);
    assert!(r["changes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["kind"] == "view_changed"));
    assert!(r["changes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["kind"] == "view_removed"));
}

#[test]
fn view_case_expectations_and_validation() {
    keelson_core::cases::set_scratch(crate::scratch_db);
    let c: Value = serde_yaml::from_str(CONTRACT).unwrap();
    let mut case = json!({"name":"view totals", "given":{"Deal":[{"id":"d1","owner":"a","value":10},{"id":"d2","owner":"b","value":20}]},"when":{"view":{"name":"totals","as":{"user":"a","roles":["own"]}}},"expect":{"view":{"rows":[{"deals":1,"doubled":"20.0"}],"records":1}}});
    let r = keelson_core::cases::run(&c, &case);
    assert_eq!(r["passed"], true, "{r}");
    case["expect"]["view"]["rows"][0]["deals"] = json!(2);
    let r = keelson_core::cases::run(&c, &case);
    assert_eq!(r["passed"], false, "{r}");
    case["when"]["view"]["name"] = json!("secret_where");
    case["expect"] = json!({"refused":"not_found"});
    let r = keelson_core::cases::run(&c, &case);
    assert_eq!(r["passed"], true, "{r}");
    for (key, value) in [
        ("name", json!("unknown")),
        ("from", json!("invalid")),
        ("filters", json!([])),
        ("group", json!({"unknown":1})),
        ("as", json!({"user":"a","roles":["unknown"]})),
    ] {
        let mut invalid = case.clone();
        invalid["when"]["view"][key] = value;
        assert!(
            !keelson_core::cases::check(&c, &invalid).is_empty(),
            "{invalid}"
        );
    }
}
