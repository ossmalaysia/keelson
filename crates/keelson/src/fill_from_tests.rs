use crate::documents_tests::{workspace, workspace_on, T};
use crate::test_support::{insert_raw, pg, root};
use keelson_core::{changes, import, route, App};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { name: Street works notices }
roles:
  sales: { title: Notice writer }
  manager: { title: Works manager }
entities:
  Notice:
    fields:
      site: { type: ref, entity: Site }
      wording: { type: ref, entity: Wording }
      audience: { type: text, default: Residents }
      fee: { type: money, default: 1234.5 }
      message: { type: text, label: Message, required: true, fill_from: wording.message }
      short: { type: text, fill_from: wording.short }
      secret: { type: text, read: [] }
    computed:
      secret_alias: { type: text, expr: "secret + '!'" }
    invariants:
      - { expr: "message != 'Forbidden'", message: Choose other wording }
    access:
      - { roles: [sales, manager], allow: [read, create, update] }
  Wording:
    fields:
      message: { type: text }
      short: { type: text }
      site: { type: ref, entity: Site }
      usable: { type: bool }
    create_from:
      new_notice:
        create: Notice
        fill: { wording: id, site: site }
  Site:
    fields:
      name: { type: text }
      visible: { type: bool }
      region: { type: ref, entity: Region }
      staff_note: { type: text, read: [manager] }
      secret: { type: text, read: [] }
    computed:
      caption: { type: text, expr: "upper(name)" }
      indirect: { type: text, expr: "secret + '!'" }
    access:
      - { roles: [sales], allow: [read] }
      - { roles: [manager], allow: [read] }
  Region:
    fields:
      name: { type: text }
      visible: { type: bool }
    access:
      - { roles: [sales], allow: [read] }
      - { roles: [manager], allow: [read] }
automations:
  post_notice:
    when: { entity: Wording, changed: [usable] }
    run_as: manager
    if: 'usable == true'
    do:
      - create: { entity: Notice, data: { wording: id, site: site } }
"#;

const NOTICES: &str = "/api/v1/records/Notice";
const WORDING: &str = "/api/v1/records/Wording";
const WHEN: &str = "2026-12-10T00:00:00Z";

fn sample(t: &T) {
    let db = &t.s.app.db;
    for (id, visible) in [("north", true), ("closed", false)] {
        insert_raw(db, "Region", id, Some(WHEN), Some(WHEN), &json!({"name": "North", "visible": visible}).to_string());
    }
    for (id, region, visible) in [("park", "north", true), ("closed", "north", false), ("border", "closed", true)] {
        insert_raw(db, "Site", id, Some(WHEN), Some(WHEN), &json!({
            "name": "Park {audience}", "region": region, "visible": visible, "staff_note": "classified note", "secret": "sealed note"
        }).to_string());
    }
    wording(t, "works", "**{audience}**: {site.caption} ({site.id}) in {site.region.name|lower}\n\nFee {fee|money}. {{literal}}", "{audience}");
}

fn wording(t: &T, id: &str, message: &str, short: &str) {
    insert_raw(&t.s.app.db, "Wording", id, Some(WHEN), Some(WHEN), &json!({
        "site": "park", "message": message, "short": short
    }).to_string());
}

fn mcp(t: &mut T, key: &str, name: &str, arguments: Value) -> (bool, Value) {
    let (status, r) = t.json(key, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}}));
    assert_eq!(status, 200, "{r}");
    let content = r["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{r}"));
    (r["result"]["isError"] == true, serde_json::from_str(content).unwrap_or_else(|_| json!(content)))
}

#[test]
fn fill_from_rest_and_mcp_create_with_defaults_formats_escaping_and_own_words() {
    let mut t = workspace(CONTRACT);
    sample(&t);
    let key = t.sales.clone();
    let (code, meta) = t.json(&key, "GET", "/api/v1/meta", Value::Null);
    assert_eq!(code, 200);
    assert_eq!(meta["entities"]["Notice"]["fields"]["message"]["fill_from"], "wording.message");
    let (code, made) = t.json(&key, "POST", NOTICES, json!({"wording": "works", "site": "park", "message": "   "}));
    assert_eq!(code, 201, "{made}");
    assert_eq!(made["message"], "**Residents**: PARK {AUDIENCE} (park) in north\n\nFee 1,234.50. {literal}");
    assert_eq!(made["short"], "Residents");
    let (error, made) = mcp(&mut t, &key, "create_record", json!({"entity": "Notice", "data": {"wording": "works", "message": "  My {own} words  "}}));
    assert!(!error, "{made}");
    assert_eq!(made["message"], "  My {own} words  ");
    let path = format!("{NOTICES}/{}", made["id"].as_str().unwrap());
    let (code, edited) = t.json(&key, "PATCH", &path, json!({"short": "", "site": "closed"}));
    assert_eq!(code, 200, "{edited}");
    assert_eq!(edited["short"], "");
    let (code, denied) = t.json(&key, "PATCH", &path, json!({"message": ""}));
    assert_eq!(code, 422, "{denied}");
    assert_eq!(denied["error"]["code"], "required");
}

#[test]
fn fill_from_when_uses_defaults_and_only_fills_on_true() {
    let option = json!({"from": "wording.short", "when": "use_wording"});
    let contract = CONTRACT.replace("      short: { type: text, fill_from: wording.short }",
        "      use_wording: { type: bool, default: true }\n      short: { type: text, fill_from: { from: wording.short, when: use_wording } }\n      plain: { type: text, fill_from: { from: wording.short } }");
    let mut t = workspace(&contract);
    sample(&t);
    let key = t.sales.clone();
    let (_, meta) = t.json(&key, "GET", "/api/v1/meta", Value::Null);
    assert_eq!(meta["entities"]["Notice"]["fields"]["short"]["fill_from"], option);
    let api = keelson_core::openapi::build(&t.s.app.contract, "http://localhost", 1);
    let props = &api["components"]["schemas"]["NoticeInput"]["properties"];
    assert_eq!(props["short"]["x-fill-from"], option);
    assert!(props["short"]["description"].as_str().unwrap().contains("`use_wording` is true"));
    assert_eq!(props["message"]["x-fill-from"], "wording.message");
    assert_eq!(props["plain"]["x-fill-from"], json!({"from": "wording.short"}));
    for (data, expected) in [
        (json!({"wording": "works", "message": "Own"}), json!("Residents")),
        (json!({"wording": "works", "message": "Own", "use_wording": false}), Value::Null),
        (json!({"wording": "works", "message": "Own", "use_wording": null}), Value::Null),
        (json!({"wording": "works", "message": "Own", "short": "Own subject"}), json!("Own subject")),
    ] {
        let (code, made) = t.json(&key, "POST", NOTICES, data);
        assert_eq!(code, 201, "{made}");
        assert_eq!(made["short"], expected);
        assert_eq!(made["plain"], "Residents");
    }
}

#[test]
fn fill_from_when_refuses_unreadable_fields_and_linked_records() {
    let expected = json!({"code": "not_allowed", "field": "short", "message": "The wording cannot be filled because a record or field it needs is unavailable"});
    for condition in ["site.visible", "can_use_site"] {
        let contract = CONTRACT.replace("fill_from: wording.short }", &format!("fill_from: {{ from: wording.short, when: '{condition}' }} }}"))
            .replace("- { roles: [sales], allow: [read] }", "- { roles: [sales], allow: [read], where: 'visible == true' }")
            .replace("      secret_alias:", "      can_use_site: { type: bool, expr: 'site.visible' }\n      secret_alias:")
            .replace("- { roles: [sales, manager], allow: [read, create, update] }",
                "- { roles: [sales], allow: [read, create, update], where: 'site.visible == true' }\n      - { roles: [manager], allow: [read, create, update] }");
        let mut t = workspace(&contract);
        sample(&t);
        let key = t.sales.clone();
        let (code, made) = t.json(&key, "POST", NOTICES, json!({"wording": "works", "message": "Own", "site": "park"}));
        assert_eq!(code, 201, "{made}");
        assert_eq!(made["short"], "Residents");
        let (code, denied) = t.json(&key, "POST", NOTICES, json!({"wording": "works", "message": "Own", "site": "closed"}));
        assert_eq!(code, 403, "{denied}");
        assert_eq!(denied["error"], expected);
    }

    let contract = CONTRACT.replace("fill_from: wording.short }", "fill_from: { from: wording.short, when: \"secret != ''\" }, read: [] }");
    let mut t = workspace(&contract);
    sample(&t);
    let admin = t.admin.clone();
    let (code, secret) = t.json(&admin, "POST", NOTICES, json!({"wording": "works", "message": "Own", "secret": "sealed"}));
    assert_eq!(code, 403, "{secret}");
    assert_eq!(secret["error"], expected);
}

#[test]
fn fill_from_when_validates_expressions_keys_and_copy_leaks() {
    let base = changes::parse_and_check(CONTRACT).unwrap();
    for (option, expected) in [
        (json!({"from": "wording.short", "when": "audience =="}), "does not parse"),
        (json!({"from": "wording.short", "when": "absent"}), "`absent` is not a field"),
        (json!({"from": "wording.short", "when": "site.absent"}), "`absent` is not a field"),
        (json!({"from": "wording.short", "when": "bogus()"}), "unknown function `bogus`"),
        (json!({"from": "wording.short", "when": false}), "`when` must be an expression string"),
        (json!({"from": "wording.short", "unless": "audience == ''"}), "unknown key `unless`"),
        (json!({"from": "wording.short", "when": "secret_alias != ''"}), "can read the filled field but cannot always read `secret_alias`"),
        (json!({"from": "wording.short", "when": "site.staff_note != ''"}), "can read the filled field but cannot always read `site.staff_note`"),
    ] {
        let mut contract = base.clone();
        contract["entities"]["Notice"]["fields"]["short"]["fill_from"] = option;
        let errors = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap_err();
        assert!(errors.iter().any(|e| e.contains(".short.fill_from") && e.contains(expected)), "{errors:?}");
    }
}

#[test]
fn fill_from_reports_all_unresolved_blanks_and_keeps_required_and_invariants() {
    let mut t = workspace(CONTRACT);
    sample(&t);
    wording(&t, "broken", "{unknown} {site.name} {site.name} {audience|or:fallback} {fee|lines:2-3}", "{missing}");
    wording(&t, "empty", "", "");
    wording(&t, "forbidden", "Forbidden", "");
    let key = t.sales.clone();
    let data = json!({"wording": "broken", "audience": " "});
    let (code, result) = t.json(&key, "POST", NOTICES, data.clone());
    assert_eq!(code, 422, "{result}");
    assert_eq!(result["error"]["field"], "message");
    let reason = result["error"]["message"].as_str().unwrap();
    for blank in ["{unknown}", "{site.name}", "{audience|or:fallback}", "{fee|lines:2-3}", "{missing}"] {
        assert_eq!(reason.matches(blank).count(), 1, "{reason}");
    }
    let (error, result) = mcp(&mut t, &key, "create_record", json!({"entity": "Notice", "data": data}));
    assert!(error && result.to_string().contains("{missing}"), "{result}");
    for (data, error) in [(json!({}), "required"), (json!({"wording": "empty"}), "required"), (json!({"wording": "forbidden"}), "invariant_failed")] {
        let (code, result) = t.json(&key, "POST", NOTICES, data);
        assert_eq!((code, result["error"]["code"].as_str()), (422, Some(error)), "{result}");
    }
    let (_, items) = t.json(&key, "GET", NOTICES, Value::Null);
    assert_eq!(items["total"], 0);
}

#[test]
fn fill_from_refuses_unreadable_values_and_secrets_without_disclosing_them() {
    let mut t = workspace(CONTRACT);
    sample(&t);
    wording(&t, "staff", "{site.staff_note}", "");
    wording(&t, "sealed", "{site.secret}", "");
    wording(&t, "via_computed", "{site.indirect}", "");
    wording(&t, "own_computed", "{secret_alias}", "");
    let key = t.sales.clone();
    let admin = t.admin.clone();
    let manager = t.manager.clone();
    let message = "The wording cannot be filled because a record or field it needs is unavailable";
    for (actor, source, site) in [(&key, "staff", "park"), (&manager, "staff", "park"),
        (&admin, "sealed", "park"), (&admin, "via_computed", "park"), (&admin, "own_computed", "park"), (&key, "missing-record", "park")] {
        let (code, result) = t.json(actor, "POST", NOTICES, json!({"wording": source, "site": site}));
        assert_eq!(code, 403, "{result}");
        assert_eq!(result["error"]["message"], message);
        assert_eq!(result["error"]["field"], "message");
    }
    let (error, result) = mcp(&mut t, &key, "create_record", json!({"entity": "Notice", "data": {"wording": "staff", "site": "park"}}));
    assert!(error && result.to_string().contains(message), "{result}");
    let (code, own) = t.json(&key, "POST", NOTICES, json!({"wording": "staff", "site": "park", "message": "My words"}));
    assert_eq!(code, 201, "{own}");
}

#[test]
fn fill_from_refuses_blanks_through_a_link_with_a_narrower_read_rule() {
    let contract = CONTRACT.replace("- { roles: [sales], allow: [read] }", "- { roles: [sales], allow: [read], where: 'visible == true' }");
    let mut t = workspace(&contract);
    sample(&t);
    let manager = t.manager.clone();
    for site in ["park", "closed", "border"] {
        let (code, result) = t.json(&manager, "POST", NOTICES, json!({"wording": "works", "site": site}));
        assert_eq!(code, 403, "{result}");
        assert_eq!(result["error"], json!({"code": "not_allowed", "field": "message",
            "message": "The wording cannot be filled because a record or field it needs is unavailable"}));
    }
    let (_, items) = t.json(&manager, "GET", NOTICES, Value::Null);
    assert_eq!(items["total"], 0);
}

#[test]
fn fill_from_applies_source_and_destination_access_to_the_create() {
    let contract = CONTRACT.replace("- { roles: [sales, manager], allow: [read, create, update] }", "- { roles: [sales], allow: [read, create, update], where: 'wording.usable == true' }\n      - { roles: [manager], allow: [read, create, update] }")
        .replace("    create_from:", "    access:\n      - { roles: [sales], allow: [read], where: 'usable == true' }\n      - { roles: [manager], allow: [all] }\n    create_from:");
    let mut t = workspace(contract.split_once("\nautomations:").unwrap().0);
    sample(&t);
    let key = t.sales.clone();
    let (code, result) = t.json(&key, "POST", NOTICES, json!({"wording": "works", "site": "park"}));
    assert_eq!(code, 403, "{result}");
    assert_eq!(result["error"]["message"], "The wording cannot be filled because a record or field it needs is unavailable");

    let contract = CONTRACT.replace("short: { type: text, fill_from: wording.short }", "short: { type: text, fill_from: wording.short, read: [manager] }")
        .replace("short: { type: text }", "short: { type: text, read: [manager] }");
    let mut t = workspace(&contract);
    sample(&t);
    let key = t.sales.clone();
    let (code, result) = t.json(&key, "POST", NOTICES, json!({"wording": "works", "site": "park"}));
    assert_eq!(code, 403, "{result}");
    assert_eq!(result["error"]["field"], "short");
    assert_eq!(result["error"]["message"], "The wording cannot be filled because a record or field it needs is unavailable");

    let contract = CONTRACT.replace("fill_from: wording.short }", "fill_from: wording.short, write: [manager] }");
    let mut t = workspace(&contract);
    sample(&t);
    let key = t.sales.clone();
    let (code, result) = t.json(&key, "POST", NOTICES, json!({"wording": "works", "site": "park"}));
    assert_eq!(code, 403, "{result}");
    assert_eq!(result["error"]["code"], "field_not_allowed");
    assert_eq!(result["error"]["field"], "short");

    let contract = CONTRACT.replace("- { roles: [sales, manager], allow: [read, create, update] }", "- { roles: [sales], allow: [read, create, update], where: \"message == 'Open'\" }\n      - { roles: [manager], allow: [all] }");
    let mut t = workspace(&contract);
    wording(&t, "let_in", "Open", "");
    let key = t.sales.clone();
    let (code, result) = t.json(&key, "POST", NOTICES, json!({"wording": "let_in"}));
    assert_eq!(code, 201, "{result}");
    assert_eq!(result["message"], "Open");
}

#[test]
fn fill_from_batch_create_from_and_automation_trial_use_normal_creates() {
    let mut t = workspace(CONTRACT);
    sample(&t);
    let key = t.manager.clone();
    let (code, action) = t.json(&key, "GET", &format!("{WORDING}/works/create_from/new_notice"), Value::Null);
    assert_eq!(code, 200, "{action}");
    let (code, batch) = t.json(&key, "POST", "/api/v1/batch", action["batch"].clone());
    assert_eq!(code, 200, "{batch}");
    assert_eq!(batch["results"][0]["body"]["short"], "Residents");

    let admin = t.admin.clone();
    insert_raw(&t.s.app.db, "Wording", "trial", Some(WHEN), Some(WHEN), r#"{"message":"Trial for {audience}","usable":true}"#);
    let (code, dry_run) = t.json(&admin, "POST", "/api/v1/automations/post_notice/try", json!({"record": "trial"}));
    assert_eq!(code, 200, "{dry_run}");
    assert_eq!(dry_run["status"], "done", "{dry_run}");
    let (_, found) = t.json(&key, "GET", NOTICES, Value::Null);
    assert_eq!(found["total"], 1);

    let (code, changed) = t.json(&admin, "PATCH", &format!("{WORDING}/works"), json!({"usable": true}));
    assert_eq!(code, 200, "{changed}");
    assert_eq!(keelson_core::automations::run_due(&t.s.app, 100, 60_000).ran, 1);
    let (_, found) = t.json(&key, "GET", NOTICES, Value::Null);
    assert_eq!(found["total"], 2, "{found}");
    assert!(found["items"].as_array().unwrap().iter().all(|n| n["short"] == "Residents"));
}

#[test]
fn fill_from_does_not_run_during_import() {
    let mut t = workspace(CONTRACT);
    sample(&t);
    let line = r#"{"entity":"Notice","id":"old","data":{"wording":"works","site":"park","message":"Old {audience}"}}"#;
    let db = &t.s.app.db;
    let contract = &t.s.app.contract;
    let report = import::run(db, contract, None, &|_| unreachable!(), line, &import::Options::default()).unwrap();
    assert_eq!(report.created["Notice"], 1);
    let key = t.sales.clone();
    let (_, found) = t.json(&key, "GET", &format!("{NOTICES}/old"), Value::Null);
    assert_eq!(found["message"], "Old {audience}");
    assert!(found["short"].is_null());
}

#[test]
fn fill_from_uses_shared_worker_style_write_path_and_postgres_when_configured() {
    let mut t = workspace_on(CONTRACT, |d| std::rc::Rc::new(crate::filestore::LocalDir { dir: d.join("files") }), true);
    sample(&t);
    let key = t.sales.clone();
    let (code, out) = t.json(&key, "POST", NOTICES, json!({"wording": "works", "site": "park"}));
    assert_eq!(code, 201, "{out}");
    assert_eq!(out["short"], "Residents");
    let Some((db, contract)) = pg(CONTRACT) else { return };
    insert_raw(&db, "Wording", "hello", Some(WHEN), Some(WHEN), r#"{"message":"Hello {audience}"}"#);
    let mut app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    let (code, out) = route(&mut app, &root(), "POST", NOTICES, r#"{"wording":"hello"}"#).unwrap();
    assert_eq!(code, 201);
    assert_eq!(out["message"], "Hello Residents");
}

#[test]
fn fill_from_checks_contract_shape_static_copy_leaks_and_validate_requests() {
    let base = changes::parse_and_check(CONTRACT).unwrap();
    let typed = [json!({"type":"number"}), json!({"type":"text","to":"text","compute":"'text'"}),
        json!({"type":"text","numbering":{"pattern":"{seq}"}}), json!({"type":"text","write":[]})];
    let mut invalid = Vec::new();
    for mut target in typed {
        target["fill_from"] = json!("wording.message");
        let mut c = base.clone();
        c["entities"]["Notice"]["fields"]["message"] = target;
        invalid.push(c);
    }
    for source in [json!(5), json!("wording"), json!("wording.message.text"), json!("absent.message"), json!("audience.message"), json!("wording.absent"), json!("wording.usable")] {
        let mut c = base.clone();
        c["entities"]["Notice"]["fields"]["message"]["fill_from"] = source;
        invalid.push(c);
    }
    let mut computed = base.clone();
    computed["entities"]["Notice"]["computed"]["extra"] = json!({"type": "text", "expr": "message", "fill_from": "wording.message"});
    invalid.push(computed);
    let mut leak = base.clone();
    leak["entities"]["Wording"]["fields"]["message"]["read"] = json!(["manager"]);
    let bad = serde_yaml::to_string(&leak).unwrap();
    assert!(changes::parse_and_check(&bad).unwrap_err().iter().any(|e| e.contains("can read the filled field")));
    invalid.push(leak);
    for contract in invalid {
        let errors = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap_err();
        assert!(errors.iter().any(|e| e.contains(".fill_from:")), "{errors:?}");
    }
    let mut t = workspace(CONTRACT);
    let key = t.builder.clone();
    let (code, result) = t.json(&key, "POST", "/api/v1/changes/validate", json!({"contract": bad}));
    assert_eq!(code, 422, "{result}");
    assert!(result.to_string().contains("fill_from"), "{result}");
}
