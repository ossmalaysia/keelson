//! Related records on a record's page (related.rs): sections run through the
//! ordinary list as the viewer, the parent's access, withheld sections,
//! paging, the contract checks, change review and the MCP and REST doors.
use crate::test_support::*;
use keelson_core::auth::Actor;
use keelson_core::{changes, listing, related};
use serde_json::{json, Value};

const CONTRACT: &str = include_str!("related_contract.yaml");

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        listing::set_strategy(listing::Strategy::Auto);
        keelson_core::views::set_record_cap(keelson_core::views::RECORD_CAP);
    }
}

/// Customers c1 (owner a) and c2 (owner b); twelve deals on c1 with mixed
/// owners, statuses and values, three on c2, one note on c1.
fn fixture() -> (keelson_core::db::Db, Value) {
    let (db, c) = open(CONTRACT);
    for (id, owner) in [("c1", "a"), ("c2", "b")] {
        insert_raw(&db, "Customer", id, Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"name": format!("Customer {id}"), "owner": owner}).to_string());
    }
    let statuses = ["OPEN", "WON", "LOST"];
    for i in 0..15 {
        let customer = if i < 12 { "c1" } else { "c2" };
        let data = json!({"title": format!("Deal {i}"), "status": statuses[i % 3], "value": (i * 7) % 23, "cost": i, "owner": if i % 4 == 0 { "b" } else { "a" }, "customer": customer, "backer": customer});
        let at = format!("2026-02-{:02}T00:00:00.000Z", i + 1);
        insert_raw(&db, "Deal", &format!("d{i:02}"), Some(&at), Some(&at), &data.to_string());
    }
    insert_raw(&db, "Note", "n1", Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"customer": "c1", "body": "hello"}).to_string());
    (db, c)
}

fn app(db: keelson_core::db::Db, c: Value) -> keelson_core::App {
    keelson_core::App { db, contract: c, contract_path: String::new(), throttle: keelson_core::users::Throttle::default(), files: None }
}

fn get(app: &mut keelson_core::App, actor: &Actor, path: &str) -> Result<Value, (u16, String)> {
    keelson_core::route(app, actor, "GET", path, "").map(|(_, v)| v).map_err(|(code, kind, _, _)| (code, kind.to_string()))
}

fn mcp(app: &mut keelson_core::App, actor: &Actor, name: &str, args: Value) -> Result<Value, String> {
    let out = keelson_core::mcp::handle(app, actor, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
    let text = out["result"]["content"][0]["text"].as_str().unwrap().to_string();
    if out["result"]["isError"] == true { Err(text) } else { Ok(serde_json::from_str(&text).unwrap()) }
}

fn names(all: &Value) -> Vec<String> {
    all["sections"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_string()).collect()
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn ids(v: &Value) -> Vec<String> {
    v["items"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect()
}

#[test]
fn related_needs_the_parent_record_readable_on_every_door() {
    let _reset = Reset;
    let (db, c) = fixture();
    let mut app = app(db, c);
    let a = who("a", &["own"]);
    // c2 belongs to b: for a it does not exist, not an empty page
    for path in ["/api/v1/records/Customer/c2/related", "/api/v1/records/Customer/c2/related/deals", "/api/v1/records/Customer/nope/related"] {
        assert_eq!(get(&mut app, &a, path).unwrap_err(), (404, "not_found".into()), "{path}");
    }
    let err = mcp(&mut app, &a, "related", json!({"entity": "Customer", "id": "c2"})).unwrap_err();
    assert!(err.contains("not_found"), "{err}");
    let err = mcp(&mut app, &a, "related", json!({"entity": "Customer", "id": "c2", "section": "deals"})).unwrap_err();
    assert!(err.contains("not_found"), "{err}");
    assert_eq!(get(&mut app, &a, "/api/v1/records/Nope/c1/related").unwrap_err().0, 404);
    // and their own customer answers
    assert_eq!(get(&mut app, &a, "/api/v1/records/Customer/c1/related").unwrap()["id"], "c1");
}

#[test]
fn related_withholds_sections_that_name_what_the_viewer_cannot_read() {
    let _reset = Reset;
    let (db, c) = fixture();
    let mut app = app(db, c);
    let boss = who("boss", &["boss"]);
    let clerk = who("clerk", &["clerk"]);
    let all = get(&mut app, &boss, "/api/v1/records/Customer/c1/related").unwrap();
    assert_eq!(names(&all), ["deals", "open", "big", "costly", "by_cost", "backed", "notes", "story", "memos", "mail"]);
    let all = get(&mut app, &clerk, "/api/v1/records/Customer/c1/related").unwrap();
    // costly filters on cost, by_cost sorts on it, backed links by a hidden field, notes is an unreadable entity,
    // memos' only source shows a hidden field
    assert_eq!(names(&all), ["deals", "open", "big", "story", "mail"]);
    for s in all["sections"].as_array().unwrap() {
        for r in s["items"].as_array().unwrap() {
            assert!(r.get("cost").is_none() && r.get("backer").is_none(), "{r}");
        }
    }
    for section in ["costly", "by_cost", "backed", "notes", "memos"] {
        assert_eq!(get(&mut app, &clerk, &format!("/api/v1/records/Customer/c1/related/{section}")).unwrap_err(), (404, "not_found".into()), "{section}");
        assert!(mcp(&mut app, &clerk, "related", json!({"entity": "Customer", "id": "c1", "section": section})).unwrap_err().contains("not_found"));
    }
    // and the contract they are served leaves them out
    let meta = get(&mut app, &clerk, "/api/v1/meta").unwrap();
    let served: Vec<&String> = meta["entities"]["Customer"]["related"].as_object().unwrap().keys().collect();
    assert_eq!(served, ["deals", "open", "big", "story", "mail"]);
    assert_eq!(meta["entities"]["Customer"]["related"]["big"]["title"], "big");
    assert_eq!(meta["entities"]["Customer"]["related"]["deals"]["limit"], 5);
    assert_eq!(meta["entities"]["Customer"]["related"]["deals"]["kind"], "list");
    let described = mcp(&mut app, &clerk, "describe_app", json!({})).unwrap();
    assert!(described["entities"]["Customer"]["related"].get("costly").is_none());
    let meta = get(&mut app, &boss, "/api/v1/meta").unwrap();
    assert!(meta["entities"]["Customer"]["related"].get("costly").is_some());
    // an unknown section is the same 404
    assert_eq!(get(&mut app, &boss, "/api/v1/records/Customer/c1/related/nope").unwrap_err().0, 404);
}

#[test]
fn related_sections_equal_the_plain_list_for_every_role() {
    let _reset = Reset;
    let (db, c) = fixture();
    let mut app = app(db, c);
    let e = app.contract["entities"]["Deal"].clone();
    for actor in [root(), who("boss", &["boss"]), who("a", &["own"]), who("clerk", &["clerk"])] {
        let all = get(&mut app, &actor, "/api/v1/records/Customer/c1/related").unwrap();
        let first = |name: &str| all["sections"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap().clone();
        // first page on the record's page: the section's own limit
        let list = listing::list(&app.db, &app.contract, &actor, "Deal", &e, "customer=c1&sort=-created_at&limit=5&offset=0&labels=1").unwrap();
        let deals = first("deals");
        assert_eq!((&deals["items"], &deals["total"], &deals["_labels"]), (&list["items"], &list["total"], &list["_labels"]), "{}", actor.name);
        assert_eq!(deals["next_offset"], list["next_offset"]);
        let list = listing::list(&app.db, &app.contract, &actor, "Deal", &e, "customer=c1&status=OPEN&owner.in=a,b&sort=-value&limit=3&offset=0&labels=1").unwrap();
        assert_eq!(first("open")["items"], list["items"], "{}", actor.name);
        assert_eq!(first("open")["total"], list["total"]);
        // page by page through one section: every row once, in the list's order
        let whole = listing::list(&app.db, &app.contract, &actor, "Deal", &e, "customer=c1&sort=-created_at").unwrap();
        let mut seen = vec![];
        let mut offset = 0;
        loop {
            let page = get(&mut app, &actor, &format!("/api/v1/records/Customer/c1/related/deals?limit=4&offset={offset}")).unwrap();
            assert_eq!(page["total"], whole["total"]);
            seen.extend(ids(&page));
            match page["next_offset"].as_u64() {
                Some(n) => offset = n as usize,
                None => break,
            }
        }
        assert_eq!(seen, ids(&whole), "{}", actor.name);
        // a `where` lists cannot say is applied to the list's own rows
        let whole = listing::list(&app.db, &app.contract, &actor, "Deal", &e, "customer=c1&sort=value").unwrap();
        let want: Vec<Value> = whole["items"].as_array().unwrap().iter().filter(|r| r["value"].as_f64().unwrap() > 10.0).cloned().collect();
        let big = get(&mut app, &actor, "/api/v1/records/Customer/c1/related/big?limit=100").unwrap();
        assert_eq!(big["items"], json!(want), "{}", actor.name);
        assert_eq!(big["total"], want.len());
        let page = get(&mut app, &actor, "/api/v1/records/Customer/c1/related/big?limit=2&offset=1").unwrap();
        assert_eq!(page["items"], json!(want.iter().skip(1).take(2).collect::<Vec<_>>()));
    }
    // a person who reads only their own deals gets only those
    let a = who("a", &["own"]);
    let page = get(&mut app, &a, "/api/v1/records/Customer/c1/related/deals?limit=100").unwrap();
    assert!(page["items"].as_array().unwrap().iter().all(|r| r["owner"] == "a"));
    assert_eq!(page["total"], 9);
}

#[test]
fn related_takes_the_fast_list_path_for_filters_it_can_say() {
    let _reset = Reset;
    let (db, c) = fixture();
    let mut app = app(db, c);
    for actor in [root(), who("a", &["own"])] {
        listing::path_counts();
        listing::disagreement_fallbacks();
        get(&mut app, &actor, "/api/v1/records/Customer/c1/related/open").unwrap();
        let paths = listing::path_counts();
        assert!(paths[0] >= 1 && paths[1] == 0, "{}: {paths:?}", actor.name);
        assert_eq!(listing::disagreement_fallbacks(), 0);
    }
}

#[test]
fn related_paging_arguments() {
    let _reset = Reset;
    let (db, c) = fixture();
    let mut app = app(db, c);
    let boss = who("boss", &["boss"]);
    let page = get(&mut app, &boss, "/api/v1/records/Customer/c1/related/deals").unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 12);
    assert_eq!((page["name"].as_str(), page["title"].as_str(), page["kind"].as_str(), page["entity"].as_str(), page["via"].as_str()), (Some("deals"), Some("Deals"), Some("list"), Some("Deal"), Some("customer")));
    let page = get(&mut app, &boss, "/api/v1/records/Customer/c1/related/deals?limit=1000").unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 12);
    let page = get(&mut app, &boss, "/api/v1/records/Customer/c1/related/deals?limit=0").unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    for bad in ["deals?status=OPEN", "deals?sort=cost", "deals?limit=x", "deals?fields=cost"] {
        assert_eq!(get(&mut app, &boss, &format!("/api/v1/records/Customer/c1/related/{bad}")).unwrap_err(), (400, "bad_request".into()), "{bad}");
    }
    assert_eq!(get(&mut app, &boss, "/api/v1/records/Customer/c1/related?limit=2").unwrap_err().0, 400);
    assert!(mcp(&mut app, &boss, "related", json!({"entity": "Customer", "id": "c1", "limit": 2})).is_err());
    // MCP gives what REST gives
    let rest = get(&mut app, &boss, "/api/v1/records/Customer/c1/related/deals?limit=3&offset=3").unwrap();
    assert_eq!(mcp(&mut app, &boss, "related", json!({"entity": "Customer", "id": "c1", "section": "deals", "limit": 3, "offset": 3})).unwrap(), rest);
    let rest = get(&mut app, &boss, "/api/v1/records/Customer/c1/related").unwrap();
    assert_eq!(mcp(&mut app, &boss, "related", json!({"entity": "Customer", "id": "c1"})).unwrap(), rest);
    let tools = keelson_core::mcp::handle(&mut app, &boss, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap();
    let tool = tools["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "related").unwrap().clone();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    let api = keelson_core::openapi::build(&app.contract, "http://localhost", 1);
    assert_eq!(api["paths"]["/api/v1/records/{entity}/{id}/related"]["get"]["operationId"], "relatedSections");
    assert_eq!(api["paths"]["/api/v1/records/{entity}/{id}/related/{section}"]["get"]["operationId"], "relatedSection");
}

fn refused(yaml: &str) -> String {
    changes::parse_and_check(yaml).unwrap_err().join("; ")
}

fn with(section: &str) -> String {
    CONTRACT.replace("      deals: {title: Deals, entity: Deal, via: customer}\n", &format!("      deals: {section}\n"))
}

#[test]
fn related_contract_checks() {
    assert!(changes::parse_and_check(CONTRACT).is_ok());
    // via: a ref of the listed entity that points at this entity
    assert!(refused(&with("{entity: Deal, via: title}")).contains("Customer.related.deals.via: must be a ref field of Deal that points to Customer"));
    assert!(refused(&with("{entity: Note, via: nope}")).contains("related.deals.via"));
    let other = CONTRACT.replace("      customer: {type: ref, entity: Customer}\n      body", "      customer: {type: ref, entity: Deal}\n      body");
    assert!(refused(&other).contains("Customer.related.notes.via: must be a ref field of Note that points to Customer"));
    // fields exist
    assert!(refused(&with("{entity: Deal, via: customer, where: \"nope == 'x'\"}")).contains("`nope` is not a field of Deal"));
    assert!(refused(&with("{entity: Deal, via: customer, where: \"customer.name == 'x'\"}")).contains("`customer.name` is not a field of Deal"));
    assert!(refused(&with("{entity: Deal, via: customer, sort: -nope}")).contains("related.deals.sort: `nope` is not a field"));
    assert!(refused(&with("{entity: Nope, via: customer}")).contains("related.deals.entity: must name an entity"));
    // the expression compiles
    assert!(refused(&with("{entity: Deal, via: customer, where: \"status ==\"}")).contains("related.deals.where: expression"));
    assert!(refused(&with("{entity: Deal, via: customer, where: \"nofun(status)\"}")).contains("unknown function `nofun`"));
    // names and keys
    assert!(refused(&with("{entity: Deal, via: customer, colour: red}")).contains("unknown key `colour`"));
    assert!(refused(&with("{entity: Deal, via: customer, limit: 0}")).contains("limit: must be a whole number from 1 to 100"));
    assert!(refused(&with("{entity: Deal, via: customer, limit: 101}")).contains("limit"));
    let bad_name = CONTRACT.replace("      deals: {title", "      Deals: {title");
    assert!(refused(&bad_name).contains("a section name must match"));
    let twice = CONTRACT.replace("      notes: {entity: Note, via: customer}\n", "      notes: {entity: Note, via: customer}\n      deals: {entity: Deal, via: customer}\n");
    assert!(refused(&twice).contains("Customer.related: two sections are named `deals`"), "{}", refused(&twice));
    // a `where` on a computed value is allowed, with a warning
    let c = changes::parse_and_check(&with("{entity: Deal, via: customer, where: \"doubled > 4\"}")).unwrap();
    let w: Vec<String> = related::warnings(&c).into_iter().filter(|w| w.starts_with("Customer.related.deals")).collect();
    assert_eq!(w.len(), 1);
    assert!(w[0].contains("computed value doubled"), "{w:?}");
    // so is any `where` the database cannot run (big: `value > 10`)
    // and a timeline source whose `at` has no index (story's Deal.closed_at)
    let w = related::warnings(&changes::parse_and_check(CONTRACT).unwrap());
    for want in ["Customer.related.big: `where` is more than", "Customer.related.costly: `where` is more than", "Customer.related.story: `where` is more than", "Customer.related.story: Deal.closed_at has no index (add `index: true`)"] {
        assert!(w.iter().any(|l| l.starts_with(want)), "{want}: {w:?}");
    }
    assert_eq!(w.len(), 4);
    let plain = CONTRACT.replace("      big: {entity: Deal, via: customer, where: \"value > 10\", sort: value}\n", "").replace("      costly: {entity: Deal, via: customer, where: \"cost > 1\"}\n", "");
    assert!(related::warnings(&changes::parse_and_check(&plain).unwrap()).iter().all(|l| l.starts_with("Customer.related.story")));
    // a link or a filtered field named like a word of the list's query
    let labels = CONTRACT.replace("      backer: {type: ref, entity: Customer, read: [boss]}\n", "      backer: {type: ref, entity: Customer, read: [boss]}\n      labels: {type: ref, entity: Customer}\n");
    assert!(changes::parse_and_check(&labels).is_ok());
    let by_labels = labels.replace("      backed: {entity: Deal, via: backer}\n", "      backed: {entity: Deal, via: labels}\n");
    assert!(refused(&by_labels).contains("Customer.related.backed.via: a link named `labels` cannot be listed by"), "{}", refused(&by_labels));
}

#[test]
fn related_change_review_names_sections_and_who_sees_them() {
    let (db, old) = fixture();
    let new = changes::parse_and_check(&CONTRACT.replace("      notes: {entity: Note, via: customer}\n", "      notes: {entity: Note, via: customer, limit: 2}\n      won: {entity: Deal, via: customer, where: \"status == 'WON'\"}\n").replace("      backed: {entity: Deal, via: backer}\n", "")).unwrap();
    let rep = changes::report(&db, &old, &new);
    let texts: Vec<&str> = rep["changes"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap()).collect();
    for want in [
        "Change related section notes on Customer (Note by customer)",
        "Role boss gets the section for related section notes on Customer",
        "Role clerk gets nothing (withheld) for related section notes on Customer",
        "Add related section won on Customer (Deal by customer)",
        "Role own gets the section for related section won on Customer",
        "Remove related section backed from Customer",
    ] {
        assert!(texts.contains(&want), "{want} not in {texts:#?}");
    }
    assert!(!texts.iter().any(|t| t.contains("section deals")));
    let computed = changes::parse_and_check(&with("{entity: Deal, via: customer, where: \"doubled > 4\"}")).unwrap();
    let rep = changes::report(&db, &old, &computed);
    assert!(rep["impact"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("doubled")));
}

#[test]
fn related_where_on_a_field_named_like_a_list_word_is_still_applied() {
    let _reset = Reset;
    let yaml = CONTRACT
        .replace("      backer: {type: ref, entity: Customer, read: [boss]}\n", "      backer: {type: ref, entity: Customer, read: [boss]}\n      labels: {type: text}\n")
        .replace("      notes: {entity: Note, via: customer}\n", "      notes: {entity: Note, via: customer}\n      vip: {entity: Deal, via: customer, where: \"labels == 'vip'\"}\n");
    let (db, c) = open(&yaml);
    insert_raw(&db, "Customer", "c1", Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"name": "c1", "owner": "a"}).to_string());
    for (id, labels) in [("d1", "vip"), ("d2", "other"), ("d3", "vip")] {
        insert_raw(&db, "Deal", id, Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"customer": "c1", "labels": labels, "owner": "a"}).to_string());
    }
    let mut app = app(db, c);
    let page = get(&mut app, &root(), "/api/v1/records/Customer/c1/related/vip").unwrap();
    assert_eq!((page["total"].as_u64(), ids(&page).len()), (Some(2), 2));
    assert!(page["items"].as_array().unwrap().iter().all(|r| r["labels"] == "vip"));
}

// ---- timelines

/// The fixture plus, on c1: mail (three at the same moment, one with no `at`
/// and one with an empty one), visits by date (two on the day that moment
/// begins in +08:00, one with no day), closed deals and a memo.
fn story_fixture() -> (keelson_core::db::Db, Value) {
    let (db, c) = fixture();
    let stamp = Some("2026-01-01T00:00:00.000Z");
    for (id, at, owner, dir) in [("m01", json!("2026-03-01T16:00:00Z"), "a", "IN"), ("m02", json!("2026-03-01T16:00:00Z"), "b", "OUT"), ("m03", json!("2026-03-01T16:00:00Z"), "a", "IN"), ("m04", json!("2026-03-05T10:00:00Z"), "a", "OUT"), ("m05", Value::Null, "a", "IN"), ("m06", json!(""), "a", "IN"), ("m07", json!("2026-02-20T00:00:00Z"), "b", "IN")] {
        insert_raw(&db, "Mail", id, stamp, stamp, &json!({"customer": "c1", "at": at, "subject": format!("Subject {id}"), "preview": "text", "direction": dir, "owner": owner}).to_string());
    }
    insert_raw(&db, "Mail", "m08", stamp, stamp, &json!({"customer": "c2", "at": "2026-03-06T00:00:00Z", "subject": "other", "owner": "b"}).to_string());
    for (id, day) in [("v01", json!("2026-03-02")), ("v02", json!("2026-03-02")), ("v03", json!("2026-02-28")), ("v04", Value::Null)] {
        insert_raw(&db, "Visit", id, stamp, stamp, &json!({"customer": "c1", "day": day, "note": format!("Visit {id}")}).to_string());
    }
    for (id, status, at, owner) in [("d20", "WON", "2026-03-01T16:00:00Z", "a"), ("d21", "LOST", "2026-03-03T00:00:00Z", "b"), ("d22", "OPEN", "2026-03-04T00:00:00Z", "a")] {
        insert_raw(&db, "Deal", id, stamp, stamp, &json!({"title": format!("Deal {id}"), "status": status, "value": 1, "owner": owner, "customer": "c1", "closed_at": at}).to_string());
    }
    insert_raw(&db, "Memo", "me1", stamp, stamp, &json!({"customer": "c1", "at": "2026-03-02T00:00:00Z", "secret": "s"}).to_string());
    (db, c)
}

/// Every item of a timeline, page by page, checking each page's totals.
fn walk(app: &mut keelson_core::App, actor: &Actor, section: &str, limit: usize) -> (Vec<String>, Value) {
    let mut seen = vec![];
    let mut cursor: Option<String> = None;
    let mut first = Value::Null;
    loop {
        let mut path = format!("/api/v1/records/Customer/c1/related/{section}?limit={limit}");
        if let Some(c) = &cursor {
            path.push_str(&format!("&cursor={}", enc(c)));
        }
        let page = get(app, actor, &path).unwrap();
        assert!(page["items"].as_array().unwrap().len() <= limit);
        if first.is_null() {
            first = page.clone();
        } else {
            // counts come with the first page only
            assert!(page.get("total").is_none() && page.get("left_out").is_none(), "{page}");
        }
        seen.extend(page["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_string()));
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
        assert!(seen.len() < 1000);
    }
    (seen, first)
}

fn moment(v: &str) -> String {
    let v = if v.len() == 10 { format!("{v}T00:00:00+08:00") } else { v.to_string() };
    keelson_expr::normalize_datetime(&v).unwrap()
}

/// What the timeline must hold, from the plain lists of each source the
/// person may see: records with `at`, newest moment first, then entity and id
/// from last to first.
fn expected(app: &keelson_core::App, actor: &Actor, sources: &[(&str, &str, &str)]) -> Vec<String> {
    let mut all = vec![];
    for (ent, at, filter) in sources {
        let e = &app.contract["entities"][*ent];
        let rows = listing::list(&app.db, &app.contract, actor, ent, e, &format!("customer=c1{filter}")).unwrap();
        for r in rows["items"].as_array().unwrap() {
            if let Some(v) = r[*at].as_str().filter(|v| !v.is_empty()) {
                all.push((moment(v), ent.to_string(), r["id"].as_str().unwrap().to_string()));
            }
        }
    }
    all.sort_by(|a, b| b.cmp(a));
    all.into_iter().map(|(.., id)| id).collect()
}

#[test]
fn related_timeline_merges_sources_newest_first_with_a_defined_order_for_dates() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    let mut app = app(db, c);
    let boss = who("boss", &["boss"]);
    // a date is that day at 00:00 in +08:00: 2026-03-02 meets the mail sent at
    // 2026-03-01T16:00:00Z; on one moment, entity names and then ids run from last to first
    let want = ["m04", "d21", "me1", "v02", "v01", "m03", "m02", "m01", "d20", "v03", "m07"];
    for limit in [1, 2, 3, 4, 100] {
        let (seen, first) = walk(&mut app, &boss, "story", limit);
        assert_eq!(seen, want, "limit {limit}");
        // m05 and m06 have no `at`, v04 no day, and 8 closed deals of the fixture no closed_at
        assert_eq!((first["total"].as_u64(), first["left_out"].as_u64()), (Some(11), Some(11)));
        assert_eq!(first["sources"], json!(["Mail", "Visit", "Deal", "Memo"]));
    }
    let page = get(&mut app, &boss, "/api/v1/records/Customer/c1/related/story?limit=1").unwrap();
    assert_eq!(page["items"][0], json!({"entity": "Mail", "id": "m04", "at": "2026-03-05T10:00:00Z", "title": "Subject m04", "text": "text", "direction": "OUT"}));
    assert_eq!((page["kind"].as_str(), page["title"].as_str()), (Some("timeline"), Some("Story")));
    // on the record's page: the section's own limit
    let all = get(&mut app, &boss, "/api/v1/records/Customer/c1/related").unwrap();
    let story = all["sections"].as_array().unwrap().iter().find(|s| s["name"] == "story").unwrap().clone();
    assert_eq!(ids(&story), want[..4]);
    assert!(story["next_cursor"].is_string());
}

#[test]
fn related_timeline_per_role_equals_the_lists_and_drops_hidden_sources() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    let mut app = app(db, c);
    let deals = ("Deal", "closed_at", "&status.in=WON,LOST");
    for (actor, sources) in [
        (root(), vec![("Mail", "at", ""), ("Visit", "day", ""), deals, ("Memo", "at", "")]),
        (who("boss", &["boss"]), vec![("Mail", "at", ""), ("Visit", "day", ""), deals, ("Memo", "at", "")]),
        // the memo's title is a field the clerk may not read: that source is left out, the others stay
        (who("clerk", &["clerk"]), vec![("Mail", "at", ""), ("Visit", "day", ""), deals]),
        // a reads only their own mail and deals, and no memos
        (who("a", &["own"]), vec![("Mail", "at", ""), ("Visit", "day", ""), deals]),
    ] {
        let want = expected(&app, &actor, &sources);
        for limit in [1, 3, 100] {
            let (seen, first) = walk(&mut app, &actor, "story", limit);
            assert_eq!(seen, want, "{} limit {limit}", actor.name);
            assert_eq!(first["total"], want.len());
            let names: Vec<&str> = sources.iter().map(|s| s.0).collect();
            assert_eq!(first["sources"], json!(names));
            if !names.contains(&"Memo") {
                assert!(first["items"].as_array().unwrap().iter().all(|i| i["entity"] != "Memo" && i["title"] != "s"));
            }
        }
        let meta = get(&mut app, &actor, "/api/v1/meta").unwrap();
        let served: Vec<&str> = meta["entities"]["Customer"]["related"]["story"]["timeline"].as_array().unwrap().iter().map(|s| s["entity"].as_str().unwrap()).collect();
        assert_eq!(served, sources.iter().map(|s| s.0).collect::<Vec<_>>(), "{}", actor.name);
        assert_eq!(meta["entities"]["Customer"]["related"]["story"]["kind"], "timeline");
    }
    let a = who("a", &["own"]);
    let (seen, first) = walk(&mut app, &a, "story", 100);
    assert!(!seen.contains(&"m02".to_string()) && !seen.contains(&"d21".to_string()));
    // left out: a's own mail without `at` (m05, m06), v04, and a's closed deals without closed_at
    assert_eq!(first["left_out"], 2 + 1 + 6);
}

#[test]
fn related_timeline_cursor_neither_repeats_nor_drops_while_records_are_added() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    let mut app = app(db, c);
    let boss = who("boss", &["boss"]);
    for limit in [1, 2, 3] {
        let first = get(&mut app, &boss, &format!("/api/v1/records/Customer/c1/related/story?limit={limit}")).unwrap();
        let mut seen = ids(&first);
        // newer records arrive, some at the very moment a page ended on
        let stamp = Some("2026-01-01T00:00:00.000Z");
        insert_raw(&app.db, "Mail", &format!("m9{limit}"), stamp, stamp, &json!({"customer": "c1", "at": "2026-04-01T00:00:00Z", "subject": "new"}).to_string());
        insert_raw(&app.db, "Visit", &format!("v9{limit}"), stamp, stamp, &json!({"customer": "c1", "day": "2026-04-02", "note": "new"}).to_string());
        insert_raw(&app.db, "Mail", &format!("m0{limit}x"), stamp, stamp, &json!({"customer": "c1", "at": "2026-03-01T16:00:00Z", "subject": "late"}).to_string());
        let mut cursor = first["next_cursor"].as_str().map(String::from);
        while let Some(cur) = cursor {
            let page = get(&mut app, &boss, &format!("/api/v1/records/Customer/c1/related/story?limit={limit}&cursor={}", enc(&cur))).unwrap();
            seen.extend(ids(&page));
            cursor = page["next_cursor"].as_str().map(String::from);
        }
        // the newer ones are before the cursor and never come; the late mail is
        // older than the first page's end and comes once, in its place
        let now = expected(&app, &boss, &[("Mail", "at", ""), ("Visit", "day", ""), ("Deal", "closed_at", "&status.in=WON,LOST"), ("Memo", "at", "")]);
        let want: Vec<String> = now.into_iter().filter(|id| !id.starts_with("m9") && !id.starts_with("v9")).collect();
        assert!(want.contains(&format!("m0{limit}x")) && want.len() == 12);
        assert_eq!(seen, want, "limit {limit}");
        // reset for the next walk
        app.db.execute("DELETE FROM \"Mail\" WHERE json_extract(data, '$.subject') IN ('new', 'late')", keelson_core::params![]).unwrap();
        app.db.execute("DELETE FROM \"Visit\" WHERE json_extract(data, '$.note') = 'new'", keelson_core::params![]).unwrap();
    }
}

#[test]
fn related_timeline_takes_the_fast_list_path() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    let mut app = app(db, c);
    for actor in [root(), who("a", &["own"])] {
        listing::path_counts();
        listing::disagreement_fallbacks();
        let page = get(&mut app, &actor, "/api/v1/records/Customer/c1/related/mail?limit=2").unwrap();
        let cur = page["next_cursor"].as_str().unwrap().to_string();
        get(&mut app, &actor, &format!("/api/v1/records/Customer/c1/related/mail?limit=2&cursor={}", enc(&cur))).unwrap();
        let paths = listing::path_counts();
        assert!(paths[0] >= 2 && paths[1] == 0 && paths[2] == 0, "{}: {paths:?}", actor.name);
        assert_eq!(listing::disagreement_fallbacks(), 0);
    }
}

#[test]
fn related_timeline_arguments_and_withheld_timelines() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    let mut app = app(db, c);
    let boss = who("boss", &["boss"]);
    for bad in ["story?offset=2", "story?cursor=nope", "story?cursor=%5B1%2C2%2C3%5D", "story?cursor=%5B%22a%22%2C%22Mail%22%5D", "deals?cursor=x"] {
        assert_eq!(get(&mut app, &boss, &format!("/api/v1/records/Customer/c1/related/{bad}")).unwrap_err(), (400, "bad_request".into()), "{bad}");
    }
    let clerk = who("clerk", &["clerk"]);
    assert_eq!(get(&mut app, &clerk, "/api/v1/records/Customer/c1/related/memos").unwrap_err(), (404, "not_found".into()));
    // MCP pages a timeline by cursor like REST
    let first = get(&mut app, &boss, "/api/v1/records/Customer/c1/related/story?limit=2").unwrap();
    let cur = first["next_cursor"].as_str().unwrap();
    let rest = get(&mut app, &boss, &format!("/api/v1/records/Customer/c1/related/story?limit=2&cursor={}", enc(&cur))).unwrap();
    assert_eq!(mcp(&mut app, &boss, "related", json!({"entity": "Customer", "id": "c1", "section": "story", "limit": 2, "cursor": cur})).unwrap(), rest);
    assert_eq!(ids(&rest), ["me1", "v02"]);
}

fn with_story(source: &str) -> String {
    CONTRACT.replace("          - {entity: Memo, via: customer, at: at, title: secret}\n      memos:", &format!("          - {source}\n      memos:"))
}

#[test]
fn related_timeline_contract_checks() {
    assert!(refused(&with_story("{entity: Memo, via: customer, at: secret}")).contains("story.timeline[3].at: must be a date or datetime field of Memo; `secret` is not"));
    assert!(refused(&with_story("{entity: Memo, via: customer, at: created_at}")).contains("timeline[3].at: must be a date or datetime field"));
    assert!(refused(&with_story("{entity: Mail, via: customer, at: at}")).contains("timeline[3].entity: Mail is already a source of this timeline"));
    assert!(refused(&with_story("{entity: Memo, via: customer, at: at, direction: secret}")).contains("timeline[3].direction: must be an enum field of Memo"));
    assert!(refused(&with_story("{entity: Memo, via: customer, at: at, title: nope}")).contains("timeline[3].title: must be a field of Memo"));
    assert!(refused(&with_story("{entity: Memo, via: customer, at: at, sort: -at}")).contains("timeline[3]: unknown key `sort`"));
    assert!(refused(&with_story("{entity: Memo, via: at, at: at}")).contains("timeline[3].via: must be a ref field of Memo that points to Customer"));
    assert!(refused(&with_story("{entity: Memo, via: customer, at: at, where: \"secret ==\"}")).contains("timeline[3].where: expression"));
    let empty = CONTRACT.replace("      memos:\n        timeline:\n          - {entity: Memo, via: customer, at: at, title: secret}\n", "      memos:\n        timeline: []\n");
    assert!(refused(&empty).contains("memos.timeline: must be a list of 1 to 10 sources"));
    let sorted = CONTRACT.replace("      memos:\n        timeline:", "      memos:\n        sort: -at\n        timeline:");
    assert!(refused(&sorted).contains("Customer.related.memos: unknown key `sort` (use title, timeline, limit)"));
}

#[test]
fn related_timeline_change_review_names_sources_each_role_loses() {
    let (db, old) = story_fixture();
    let new = changes::parse_and_check(&CONTRACT.replace("      mail:\n        timeline:", "      mail2:\n        timeline:\n          - {entity: Memo, via: customer, at: at, title: secret}\n          - {entity: Mail, via: customer, at: at}\n      mail:\n        timeline:")).unwrap();
    let rep = changes::report(&db, &old, &new);
    let texts: Vec<&str> = rep["changes"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap()).collect();
    for want in ["Add related section mail2 on Customer (timeline of Memo, Mail)", "Role clerk gets the timeline without Memo for related section mail2 on Customer", "Role boss gets the section for related section mail2 on Customer"] {
        assert!(texts.contains(&want), "{want} not in {texts:#?}");
    }
}

/// Keyset pages (listing::Seek) agree with the reference implementation, on
/// the SQL path (an indexed sort field) and the narrowed one, both ways, for
/// every role, with ties, empty values and odd ids.
#[test]
fn related_seek_lists_agree_with_the_reference() {
    let _reset = Reset;
    let (db, c) = fixture();
    seek_agrees(db, c, true);
}

/// The same on PostgreSQL (`KEELSON_TEST_POSTGRES`); skipped without one.
#[test]
fn related_seek_lists_agree_with_the_reference_on_postgres() {
    let _reset = Reset;
    let Some((db, c)) = pg(CONTRACT) else { return };
    for (id, owner) in [("c1", "a"), ("c2", "b")] {
        insert_raw(&db, "Customer", id, Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"name": id, "owner": owner}).to_string());
    }
    for i in 0..15 {
        insert_raw(&db, "Deal", &format!("d{i:02}"), Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"value": (i * 7) % 5, "cost": i, "owner": if i % 2 == 0 { "a" } else { "b" }, "customer": "c1"}).to_string());
    }
    seek_agrees(db, c, false);
}

fn seek_agrees(db: keelson_core::db::Db, c: Value, both_paths: bool) {
    let mut r = rng(7);
    let ats = [json!("2026-03-01T16:00:00Z"), json!("2026-03-02T00:00:00Z"), json!("2026-03-03T00:00:00Z"), Value::Null, json!("")];
    let odd = ["m", "M", "m_1", "m%2", "z", "a b", "é", "0"];
    for i in 0..60 {
        let id = format!("{}{i}", r.pick(&odd));
        let data = json!({"customer": if r.chance(80) { "c1" } else { "c2" }, "at": r.pick(&ats), "subject": r.pick(&["x", "y", "", "z"]), "owner": r.pick(&["a", "b"])});
        insert_raw(&db, "Mail", &id, Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &data.to_string());
    }
    let mail = &c["entities"]["Mail"];
    let deal = &c["entities"]["Deal"];
    listing::path_counts();
    for actor in [root(), who("a", &["own"]), who("clerk", &["clerk"])] {
        for (ent, e, query) in [("Mail", mail, "customer=c1&sort=-at"), ("Mail", mail, "sort=at"), ("Mail", mail, "customer=c1&sort=-subject&fields=subject"), ("Deal", deal, "sort=-value"), ("Deal", deal, "customer=c1&sort=value")] {
            for limit in [1, 2, 5] {
                let mut seek = listing::Seek::default();
                let mut pages = 0;
                loop {
                    let q = format!("{query}&limit={limit}");
                    let fast = listing::list_with(&db, &c, &actor, ent, e, &q, Some(&seek)).unwrap();
                    let slow = listing::reference_with(&db, &c, &actor, ent, e, &q, Some(&seek)).unwrap();
                    assert_eq!(fast, slow, "{} {q} after {:?}", actor.name, seek.after);
                    let Some(next) = fast["next_after"].as_array() else { break };
                    seek.after = Some((next[0].clone(), next[1].as_str().unwrap().to_string()));
                    pages += 1;
                    // later pages alternately without their counts
                    seek.uncounted = pages % 2 == 1;
                    assert!(pages < 100);
                }
            }
        }
    }
    let paths = listing::path_counts();
    assert!(paths[0] > 0 && (paths[1] > 0 || !both_paths) && paths[2] == 0, "the SQL and the narrowed path ran, never the fallback: {paths:?}");
    // keyset needs a readable sort, no offset, and a value that fits the field
    let seek = listing::Seek { after: Some((json!(5), "x".into())), ..Default::default() };
    assert_eq!(listing::list_with(&db, &c, &root(), "Mail", mail, "sort=-at", Some(&seek)).unwrap_err().0, 400);
    assert_eq!(listing::list_with(&db, &c, &root(), "Mail", mail, "sort=-at&offset=1", Some(&listing::Seek::default())).unwrap_err().0, 400);
    assert_eq!(listing::list_with(&db, &c, &who("clerk", &["clerk"]), "Deal", deal, "sort=-cost", Some(&listing::Seek::default())).unwrap_err().0, 400);
}

/// Opt-in (`cargo test -p keelson volume -- --ignored`): one customer with
/// 10,000 mails; the first page and the 100th take about the same time.
#[test]
#[ignore]
fn related_timeline_volume_page_100_costs_what_page_1_does() {
    let _reset = Reset;
    let (db, c) = fixture();
    db.execute_batch("BEGIN").unwrap();
    for i in 0..10_000 {
        let at = format!("2026-{:02}-{:02}T{:02}:{:02}:00Z", 1 + i % 12, 1 + i % 28, i % 24, i % 60);
        insert_raw(&db, "Mail", &format!("m{i:05}"), Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"customer": "c1", "at": at, "subject": format!("Mail {i}"), "owner": "a"}).to_string());
    }
    db.execute_batch("COMMIT").unwrap();
    let mut app = app(db, c);
    // boss reads every mail; a's access rule (owner == user.name) is checked
    // again in full on each list, so it costs more, but the same on every page
    for actor in [who("boss", &["boss"]), who("a", &["own"])] {
        volume_walk(&mut app, &actor);
    }
}

fn volume_walk(app: &mut keelson_core::App, actor: &Actor) {
    let mut cursor: Option<String> = None;
    let mut times = vec![];
    let mut seen = std::collections::BTreeSet::new();
    listing::path_counts();
    for _ in 0..100 {
        let path = match &cursor {
            None => "/api/v1/records/Customer/c1/related/mail?limit=20".to_string(),
            Some(c) => format!("/api/v1/records/Customer/c1/related/mail?limit=20&cursor={}", enc(c)),
        };
        let t = std::time::Instant::now();
        let page = get(app, actor, &path).unwrap();
        times.push(t.elapsed());
        assert_eq!(page["total"], if cursor.is_none() { json!(10_000) } else { Value::Null });
        for id in ids(&page) {
            assert!(seen.insert(id));
        }
        cursor = page["next_cursor"].as_str().map(String::from);
    }
    assert_eq!(seen.len(), 2000);
    let paths = listing::path_counts();
    assert_eq!(paths[1] + paths[2], 0, "every page on the SQL keyset path: {paths:?}");
    let (first, last) = (times[0], times[99]);
    eprintln!("{}: page 1: {first:?}, page 100: {last:?}", actor.name);
    assert!(last < first * 3 + std::time::Duration::from_millis(50), "page 100 took {last:?}, page 1 {first:?}");
}

#[test]
fn related_timeline_hides_a_source_for_any_field_it_names() {
    let _reset = Reset;
    let clerk = who("clerk", &["clerk"]);
    // the source's at, text, direction, link, and a field its `where` reads
    for (ent, field) in [("Mail", "at"), ("Mail", "preview"), ("Mail", "direction"), ("Mail", "customer"), ("Deal", "status"), ("Visit", "note")] {
        let (db, mut c) = story_fixture();
        c["entities"][ent]["fields"][field]["read"] = json!(["boss"]);
        let mut app = app(db, c);
        let (seen, first) = walk(&mut app, &clerk, "story", 3);
        let left: Vec<&str> = first["sources"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
        assert!(!left.contains(&ent) && !left.is_empty(), "{ent}.{field}: {left:?}");
        assert!(seen.iter().all(|id| !id.starts_with(&ent.to_lowercase()[..1])), "{ent}.{field}: {seen:?}");
        let meta = get(&mut app, &clerk, "/api/v1/meta").unwrap();
        let served: Vec<&str> = meta["entities"]["Customer"]["related"]["story"]["timeline"].as_array().unwrap().iter().map(|s| s["entity"].as_str().unwrap()).collect();
        assert_eq!(served, left, "{ent}.{field}");
        // and boss still sees it
        let (_, first) = walk(&mut app, &who("boss", &["boss"]), "story", 100);
        assert!(first["sources"].as_array().unwrap().iter().any(|s| s == ent));
    }
}

#[test]
fn related_timeline_pages_through_datetimes_stored_in_another_form() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    // written straight to the database: every write through Keelson keeps UTC `...Z`
    let stamp = Some("2026-01-01T00:00:00.000Z");
    for (id, at) in [("mx1", "2026-03-01T16:00:00.500Z"), ("mx2", "2026-03-01T20:00:00+08:00"), ("mx3", "2026-03-02T00:00:00.000Z")] {
        insert_raw(&db, "Mail", id, stamp, stamp, &json!({"customer": "c1", "at": at, "subject": id}).to_string());
    }
    let mut app = app(db, c);
    let boss = who("boss", &["boss"]);
    let (all, _) = walk(&mut app, &boss, "story", 100);
    assert_eq!(all.len(), 14);
    for limit in [1, 2, 3] {
        let (seen, _) = walk(&mut app, &boss, "story", limit);
        assert_eq!(seen, all, "limit {limit}: each item once, in one order, and the walk ends");
    }
}

#[test]
fn related_timeline_reads_each_source_once_per_page() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    let mut app = app(db, c);
    // a has a row rule on Mail and Deal; Deal's `where` is worked out record by record
    let a = who("a", &["own"]);
    listing::path_counts();
    let first = get(&mut app, &a, "/api/v1/records/Customer/c1/related/story?limit=2").unwrap();
    let calls: usize = listing::path_counts().iter().sum();
    assert_eq!(calls, 3, "one list call per source (Mail, Visit, Deal) gives page, total and left_out");
    assert!(first["total"].is_number() && first["left_out"].is_number());
    let cur = first["next_cursor"].as_str().unwrap().to_string();
    let next = get(&mut app, &a, &format!("/api/v1/records/Customer/c1/related/story?limit=2&cursor={}", enc(&cur))).unwrap();
    assert_eq!(listing::path_counts().iter().sum::<usize>(), 3);
    assert!(next.get("total").is_none() && next.get("left_out").is_none());
    // and the plain section that filters record by record: one list call too
    get(&mut app, &a, "/api/v1/records/Customer/c1/related/big").unwrap();
    assert_eq!(listing::path_counts().iter().sum::<usize>(), 1);
}

#[test]
fn related_one_failing_section_does_not_hide_the_others() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    let mut app = app(db, c);
    // big and costly (and story's Deal source) filter record by record: 15 deals is now too many
    keelson_core::views::set_record_cap(3);
    let all = get(&mut app, &root(), "/api/v1/records/Customer/c1/related");
    keelson_core::views::set_record_cap(keelson_core::views::RECORD_CAP);
    let all = all.unwrap();
    let by = |n: &str| all["sections"].as_array().unwrap().iter().find(|s| s["name"] == n).unwrap().clone();
    for name in ["big", "costly", "story"] {
        let s = by(name);
        assert_eq!(s["error"]["code"], "too_many_records", "{name}: {s}");
        assert!(s["error"]["message"].is_string() && s.get("items").is_none());
    }
    assert_eq!(by("deals")["total"], 15);
    assert!(by("mail")["items"].as_array().unwrap().len() > 0 && by("mail").get("error").is_none());
    keelson_core::views::set_record_cap(3);
    let one = get(&mut app, &root(), "/api/v1/records/Customer/c1/related/big");
    keelson_core::views::set_record_cap(keelson_core::views::RECORD_CAP);
    assert_eq!(one.unwrap_err(), (422, "too_many_records".into()));
}

#[test]
fn related_blank_in_values_are_worked_out_record_by_record() {
    let _reset = Reset;
    let yaml = CONTRACT.replace("      notes: {entity: Note, via: customer}\n", "      notes: {entity: Note, via: customer}\n      blank: {entity: Deal, via: customer, where: \"status in [' ']\"}\n");
    let (db, c) = open(&yaml);
    insert_raw(&db, "Customer", "c1", Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"name": "c1", "owner": "a"}).to_string());
    insert_raw(&db, "Deal", "d1", Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"customer": "c1", "status": " "}).to_string());
    insert_raw(&db, "Deal", "d2", Some("2026-01-01T00:00:00.000Z"), Some("2026-01-01T00:00:00.000Z"), &json!({"customer": "c1", "status": "OPEN"}).to_string());
    let mut app = app(db, c);
    let page = get(&mut app, &root(), "/api/v1/records/Customer/c1/related/blank").unwrap();
    assert_eq!(ids(&page), ["d1"]);
}

#[test]
fn related_timeline_at_named_like_a_list_word_is_refused() {
    let yaml = CONTRACT
        .replace("      at: {type: datetime, index: true}\n      secret:", "      at: {type: datetime, index: true}\n      offset: {type: date}\n      secret:")
        .replace("      memos:\n        timeline:\n          - {entity: Memo, via: customer, at: at, title: secret}\n", "      memos:\n        timeline:\n          - {entity: Memo, via: customer, at: offset}\n");
    assert!(refused(&yaml).contains("Customer.related.memos.timeline[0].at: a field named `offset` cannot be listed by"), "{}", refused(&yaml));
}

#[test]
fn related_timeline_takes_back_every_cursor_it_gives() {
    let _reset = Reset;
    let (db, c) = story_fixture();
    // datetimes that are not datetimes at all, and one that is not text, written straight to the database
    let stamp = Some("2026-01-01T00:00:00.000Z");
    for (id, at) in [("mz1", json!("not a date")), ("mz2", json!("zzz")), ("mz3", json!(20260301))] {
        insert_raw(&db, "Mail", id, stamp, stamp, &json!({"customer": "c1", "at": at, "subject": id}).to_string());
    }
    let mut app = app(db, c);
    let boss = who("boss", &["boss"]);
    let (all, first) = walk(&mut app, &boss, "story", 100);
    assert_eq!(all.len(), 14);
    assert_eq!(first["total"], 14);
    for limit in [1, 2] {
        let (seen, _) = walk(&mut app, &boss, "story", limit);
        assert_eq!(seen, all, "limit {limit}");
    }
}
