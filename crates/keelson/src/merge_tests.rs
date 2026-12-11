//! Merging two records into one (`merge:`), end to end on a real SQLite
//! database: links move (locked records included), children collapse, the
//! kept record's blanks are filled, the dropped record is deleted or marked,
//! and the preview's token, the people allowed and every refusal hold.
use crate::test_support::{self, root, who};
use keelson_core::auth::Actor;
use keelson_core::db::Db;
use keelson_core::{handle, merge, params};
use serde_json::{json, Value};

pub const CONTRACT: &str = r#"
app: { name: crm, timezone: "+08:00" }
roles:
  manager: { title: Manager }
  sales: { title: Sales }
entities:
  Customer:
    label: name
    fields:
      name: { type: text, required: true }
      code: { type: text, required: true, unique: true }
      phone: { type: text }
      status: { type: enum, values: [ACTIVE, MERGED], default: ACTIVE }
      merged_into: { type: ref, entity: Customer }
      merged_codes: { type: text }
      main_contact: { type: ref, entity: Contact }
      owner: { type: text }
    computed:
      accepted_quotes: { type: number, rollup: { entity: Quotation, via: customer, op: count, where: "status == 'Accepted'" } }
    access:
      - { roles: [manager], allow: [all] }
      - { roles: [sales], allow: [read, update], where: "owner == user.name" }
    merge:
      roles: [manager]
      refuse:
        - { when: "drop.accepted_quotes > 0", message: "This customer has an accepted quotation: keep it and merge the other one into it" }
      collapse:
        - { entity: Contact, via: customer, key: email_key }
      keep:
        set: { merged_codes: "trim(keep.merged_codes + ' ' + drop.code + ' ' + drop.merged_codes)" }
      drop:
        set: { status: "'MERGED'", merged_into: "keep.id" }
  Contact:
    label: name
    fields:
      customer: { type: ref, entity: Customer, required: true }
      name: { type: text, required: true }
      email: { type: text }
      title: { type: text }
    computed:
      email_key: { type: text, expr: "lower(trim(email))", index: true }
    access:
      - { roles: [manager], allow: [all] }
    merge:
      roles: [manager]
      refuse:
        - { when: "drop.customer != keep.customer", message: "Both people must be at the same customer" }
      drop: delete
  Deal:
    label: name
    fields:
      customer: { type: ref, entity: Customer, required: true }
      name: { type: text, required: true }
      touched: { type: number }
    computed:
      open_for: { type: text, expr: "customer", index: true }
    access:
      - { roles: [manager], allow: [all] }
    merge:
      roles: [manager]
      drop: delete
  Quotation:
    label: number
    fields:
      number: { type: text }
      customer: { type: ref, entity: Customer, required: true }
      deal: { type: ref, entity: Deal, required: true, part_of: true }
      attention: { type: ref, entity: Contact }
      status: { type: enum, values: [Draft, Issued, Accepted], default: Draft }
    invariants:
      - { id: same_customer, expr: "customer == deal.customer", message: "A quotation is for its deal's customer" }
    access:
      - { roles: [manager], allow: [all] }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued, Accepted]
      terminal: [Accepted]
      lock_terminal: true
      lock_states: [Issued]
      transitions:
        - { name: issue, from: [Draft], to: Issued }
        - { name: accept, from: [Issued], to: Accepted }
automations:
  touch_deal:
    when: { entity: Deal, changed: [customer] }
    run_as: manager
    do:
      - update: { set: { touched: "coalesce(touched, 0) + 1" } }
"#;

type Res = Result<Value, (u16, String, String)>;
fn call(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Value {
    handle(db, c, &root(), method, &format!("/api/v1/{}", path), &body.to_string()).map(|(_, r)| r).unwrap_or_else(|e| panic!("{} {}: {:?}", method, path, e))
}
fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}
fn merge_as(db: &Db, c: &Value, a: &Actor, ent: &str, keep: &str, body: Value) -> Res {
    merge::run(db, c, a, ent, keep, &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}
fn get(db: &Db, c: &Value, ent: &str, i: &str) -> Value {
    call(db, c, "GET", &format!("records/{}/{}", ent, i), json!({}))
}
fn exists(db: &Db, ent: &str, i: &str) -> bool {
    db.query_row(&format!("SELECT 1 FROM \"{}\" WHERE id = ?1", ent), params![i], |_| Ok(())).is_ok()
}
fn manager() -> Actor {
    who("mo", &["manager"])
}

struct World {
    keep: String,
    drop: String,
    twin_keep: String,
    twin_drop: String,
    other_contact: String,
    deal: String,
    quote: String,
}

/// Two customers for one company. The duplicate has a contact with the same
/// email as one of the kept customer's (in other letters), another contact,
/// a deal and an issued (locked) quotation addressed to the twin contact.
fn world(db: &Db, c: &Value) -> World {
    let keep = id(&call(db, c, "POST", "records/Customer", json!({"name": "Harbour College", "code": "HBC"})));
    let drop = id(&call(db, c, "POST", "records/Customer", json!({"name": "Harbour College (dup)", "code": "HAR", "phone": "03-1234", "owner": "sam"})));
    let twin_keep = id(&call(db, c, "POST", "records/Contact", json!({"customer": keep, "name": "Ali", "email": "ali@harbour-college.example"})));
    let twin_drop = id(&call(db, c, "POST", "records/Contact", json!({"customer": drop, "name": "Ali B", "email": " ALI@harbour-college.example", "title": "IT head"})));
    let other_contact = id(&call(db, c, "POST", "records/Contact", json!({"customer": drop, "name": "Siti", "email": "siti@harbour-college.example"})));
    call(db, c, "PATCH", &format!("records/Customer/{}", drop), json!({"main_contact": twin_drop}));
    let deal = id(&call(db, c, "POST", "records/Deal", json!({"customer": drop, "name": "Laptops"})));
    let quote = id(&call(db, c, "POST", "records/Quotation", json!({"customer": drop, "deal": deal, "attention": twin_drop, "number": "HAR-2026-Q0001"})));
    call(db, c, "PATCH", &format!("records/Quotation/{}", quote), json!({"status": "Issued"}));
    World { keep, drop, twin_keep, twin_drop, other_contact, deal, quote }
}

#[test]
fn a_customer_merge_moves_everything_and_marks_the_duplicate() {
    let (db, c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    let touched_before = get(&db, &c, "Deal", &w.deal)["touched"].clone();
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    assert_eq!(p["drop_action"]["set"], json!({"status": "MERGED", "merged_into": w.keep}));
    assert_eq!(p["fill"]["phone"], "03-1234");
    assert_eq!(p["fill"]["main_contact"], json!(w.twin_keep), "the main contact is taken through the collapse");
    assert_eq!(p["collapse"][0]["from"], json!(w.twin_drop));
    assert_eq!(p["collapse"][0]["into"], json!(w.twin_keep));
    assert!(p["confirm_token"].as_str().unwrap().starts_with("mt_"));
    assert!(p["warnings"].as_array().unwrap().iter().any(|x| x.as_str().unwrap().contains("Who may see")));
    // nothing changed yet
    assert_eq!(get(&db, &c, "Deal", &w.deal)["customer"], json!(w.drop));

    let token = p["confirm_token"].as_str().unwrap();
    let done = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": token})).unwrap();
    assert_eq!(done["merged"], true);
    assert_eq!(done["collapse"], p["collapse"]);
    assert!(done.get("hidden_collapses").is_none());

    // the duplicate: kept, marked, pointing at the kept customer
    let d = get(&db, &c, "Customer", &w.drop);
    assert_eq!((d["status"].as_str(), d["merged_into"].as_str()), (Some("MERGED"), Some(w.keep.as_str())));
    // the kept customer: its blanks filled, its own values kept, the codes remembered
    let k = get(&db, &c, "Customer", &w.keep);
    assert_eq!((k["name"].as_str(), k["code"].as_str(), k["phone"].as_str()), (Some("Harbour College"), Some("HBC"), Some("03-1234")));
    assert_eq!(k["main_contact"], json!(w.twin_keep));
    assert_eq!(k["merged_codes"], "HAR");
    // the twin contact is merged into the kept one and deleted; its title fills the blank
    assert!(!exists(&db, "Contact", &w.twin_drop));
    assert_eq!(get(&db, &c, "Contact", &w.twin_keep)["title"], "IT head");
    // the other contact, the deal and the locked quotation follow
    assert_eq!(get(&db, &c, "Contact", &w.other_contact)["customer"], json!(w.keep));
    let dl = get(&db, &c, "Deal", &w.deal);
    assert_eq!(dl["customer"], json!(w.keep));
    assert_eq!(dl["touched"], touched_before, "no automation runs on a merge");
    let stored: String = db.query_row(&format!("SELECT data FROM \"Deal\" WHERE id = ?1"), params![w.deal], |r| r.get(0)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stored).unwrap()["open_for"], json!(w.keep), "indexed computed values are worked out again");
    let q = get(&db, &c, "Quotation", &w.quote);
    assert_eq!((q["customer"].as_str(), q["attention"].as_str(), q["status"].as_str(), q["number"].as_str()), (Some(w.keep.as_str()), Some(w.twin_keep.as_str()), Some("Issued"), Some("HAR-2026-Q0001")));
    // the quotation is still locked to everyone else
    let e = handle(&db, &c, &root(), "PATCH", &format!("/api/v1/records/Quotation/{}", w.quote), &json!({"number": "X"}).to_string()).unwrap_err();
    assert_eq!(e.1, "record_locked");
    // the merge is recorded
    let n: i64 = db.query_row("SELECT COUNT(*) FROM _merges WHERE entity = 'Customer' AND keep_id = ?1 AND drop_id = ?2", params![w.keep, w.drop], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    let a: i64 = db.query_row("SELECT COUNT(*) FROM _audit WHERE record_id = ?1 AND action LIKE 'merge:%'", params![w.quote], |r| r.get(0)).unwrap();
    assert_eq!(a, 2, "one audit line per link moved (customer, and attention through the collapse)");
}

#[test]
fn the_token_is_single_use_personal_and_bound_to_the_plan() {
    let (db, c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let token = p["confirm_token"].as_str().unwrap().to_string();
    // someone else cannot spend it (and it is gone for everyone)
    let e = merge_as(&db, &c, &who("max", &["manager"]), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": token})).unwrap_err();
    assert_eq!(e.1, "bad_token");
    let e = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": token})).unwrap_err();
    assert_eq!(e.1, "bad_token", "spent first, so never tried twice");
    // a plan that changed after the preview is refused, and nothing is merged
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    call(&db, &c, "POST", "records/Contact", json!({"customer": w.drop, "name": "New", "email": "new@x.my"}));
    let e = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap_err();
    assert_eq!(e.1, "stale_preview");
    assert_eq!(get(&db, &c, "Deal", &w.deal)["customer"], json!(w.drop));
    // a token for another pair is refused
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let third = id(&call(&db, &c, "POST", "records/Customer", json!({"name": "Third", "code": "THR"})));
    let e = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": third, "confirm_token": p["confirm_token"]})).unwrap_err();
    assert_eq!(e.1, "bad_token");
}

#[test]
fn only_a_person_with_the_role_who_may_change_both_records_merges() {
    let (db, c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    // a key may preview (its roles allow it) but never confirm
    let mut key = manager();
    key.key = true;
    let p = merge_as(&db, &c, &key, "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    assert_eq!(p["can_confirm"], false);
    let e = merge_as(&db, &c, &key, "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (403, "person_required"));
    // sam may update the duplicate (his) but cannot read the kept customer: not found
    let e = merge_as(&db, &c, &who("sam", &["sales"]), "Customer", &w.keep, json!({"drop": w.drop})).unwrap_err();
    assert_eq!(e.0, 404);
    // given both, still not in merge.roles
    call(&db, &c, "PATCH", &format!("records/Customer/{}", w.keep), json!({"owner": "sam"}));
    let e = merge_as(&db, &c, &who("sam", &["sales"]), "Customer", &w.keep, json!({"drop": w.drop})).unwrap_err();
    assert_eq!(e.0, 403);
    // /meta says who may merge
    let meta = |a: &Actor| keelson_core::access::contract_for(&c, a)["entities"]["Customer"].clone();
    assert_eq!((meta(&manager())["can"]["merge"].clone(), meta(&who("sam", &["sales"]))["can"]["merge"].clone(), meta(&key)["can"]["merge"].clone()), (json!(true), json!(false), json!(false)));
    assert!(meta(&manager()).get("merge").is_some() && meta(&who("sam", &["sales"])).get("merge").is_none(), "the merge rules only for those who may merge");
    // an administrator gets the whole contract: an entity is mergeable when it has `merge`
    let all = keelson_core::access::contract_for(&c, &root());
    assert!(all["entities"]["Customer"].get("merge").is_some() && all["entities"]["Quotation"].get("merge").is_none());
}

#[test]
fn the_contract_refuses_and_a_broken_rule_undoes_the_merge() {
    let (db, c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    // an accepted quotation on the duplicate: merge the other way round
    call(&db, &c, "PATCH", &format!("records/Quotation/{}", w.quote), json!({"status": "Accepted"}));
    let e = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap_err();
    assert_eq!((e.1.as_str(), e.2.contains("accepted quotation")), ("merge_refused", true));
    // two contacts at different customers
    let e = merge_as(&db, &c, &manager(), "Contact", &w.twin_keep, json!({"drop": w.other_contact})).unwrap_err();
    assert_eq!(e.1, "merge_refused");
    // a deal of another customer: its quotation would break `same_customer`, so nothing moves
    let other_deal = id(&call(&db, &c, "POST", "records/Deal", json!({"customer": w.keep, "name": "Other"})));
    let p = merge_as(&db, &c, &manager(), "Deal", &other_deal, json!({"drop": w.deal})).unwrap();
    let e = merge_as(&db, &c, &manager(), "Deal", &other_deal, json!({"drop": w.deal, "confirm_token": p["confirm_token"]})).unwrap_err();
    assert_eq!(e.1, "merge_refused");
    assert!(e.2.contains("A quotation is for its deal's customer"), "{}", e.2);
    assert!(exists(&db, "Deal", &w.deal), "undone: the deal is still there");
    assert_eq!(get(&db, &c, "Quotation", &w.quote)["deal"], json!(w.deal));
    // same record, unknown record, an entity without merge
    assert_eq!(merge_as(&db, &c, &manager(), "Deal", &w.deal, json!({"drop": w.deal})).unwrap_err().1, "same_record");
    assert_eq!(merge_as(&db, &c, &manager(), "Deal", &w.deal, json!({"drop": "nope"})).unwrap_err().0, 404);
    assert_eq!(merge_as(&db, &c, &root(), "Quotation", &w.quote, json!({"drop": w.quote})).unwrap_err().1, "not_mergeable");
}

#[test]
fn a_merge_that_deletes_moves_links_first() {
    let (db, c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    let same = id(&call(&db, &c, "POST", "records/Contact", json!({"customer": w.drop, "name": "Siti A", "email": "siti.a@harbour-college.example"})));
    let q2 = id(&call(&db, &c, "POST", "records/Quotation", json!({"customer": w.drop, "deal": w.deal, "attention": same})));
    let p = merge_as(&db, &c, &manager(), "Contact", &w.other_contact, json!({"drop": same})).unwrap();
    assert_eq!(p["drop_action"], "delete");
    merge_as(&db, &c, &manager(), "Contact", &w.other_contact, json!({"drop": same, "confirm_token": p["confirm_token"]})).unwrap();
    assert!(!exists(&db, "Contact", &same));
    assert_eq!(get(&db, &c, "Quotation", &q2)["attention"], json!(w.other_contact));
}

#[test]
fn the_contract_is_checked() {
    let bad = CONTRACT
        .replace("roles: [manager]\n      refuse:\n        - { when: \"drop.accepted_quotes > 0\"", "roles: [boss]\n      refuse:\n        - { when: \"count(Quotation, customer, drop.id) > 0\"")
        .replace("key: email_key", "key: nothing")
        .replace("drop: delete\n  Deal:", "drop: vanish\n  Deal:");
    let errs = keelson_core::changes::parse_and_check(&bad).unwrap_err();
    let all = format!("{:?}", errs);
    for want in ["Customer.merge.roles: `boss` is not a role", "work in automations only", "collapse[0].key: `nothing`", "Contact.merge.drop: must be `delete`"] {
        assert!(all.contains(want), "missing {}: {}", want, all);
    }
}

#[test]
fn a_record_being_sent_holds_the_merge_until_it_is_sent() {
    // the email-send test app, with its issued documents mergeable
    let src = include_str!("send_contract.yaml").replace(
        "    documents:\n      notice:",
        "    merge:\n      roles: [clerk]\n      drop: delete\n    documents:\n      notice:",
    );
    crate::send_tests::register();
    let (db, mut c) = test_support::open(&src);
    let keep = id(&call(&db, &c, "POST", "records/Issued", json!({"detail": "kept"})));
    let drop = id(&call(&db, &c, "POST", "records/Issued", json!({"detail": "twin"})));
    let mail = id(&call(&db, &c, "POST", "records/OutgoingMail", json!({"subject": "Your notice", "document": drop})));
    // the mail is on its way (Sending is in lock_states of an entity with `send`)
    db.execute("UPDATE \"OutgoingMail\" SET data = json_set(data, '$.stage', 'Sending') WHERE id = ?1", params![mail]).unwrap();
    let admin = root(); // the clerk only reads issued documents
    let e = merge_as(&db, &c, &admin, "Issued", &keep, json!({"drop": drop})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (409, "merge_busy"), "{}", e.2);
    c["entities"]["Issued"]["access"][0]["allow"] = json!(["read", "update"]);
    c["entities"]["OutgoingMail"]["fields"]["document"]["read"] = json!([]);
    let e = merge_as(&db, &c, &who("ren", &["clerk"]), "Issued", &keep, json!({"drop": drop})).unwrap_err();
    assert_eq!(e, (409, "merge_busy".into(), "the merge is blocked by a record being sent; try again when it is sent".into()));
    // once sent, the link moves like any other (into a locked record too)
    db.execute("UPDATE \"OutgoingMail\" SET data = json_set(data, '$.stage', 'Sent') WHERE id = ?1", params![mail]).unwrap();
    let p = merge_as(&db, &c, &admin, "Issued", &keep, json!({"drop": drop})).unwrap();
    merge_as(&db, &c, &admin, "Issued", &keep, json!({"drop": drop, "confirm_token": p["confirm_token"]})).unwrap();
    assert_eq!(get(&db, &c, "OutgoingMail", &mail)["document"], json!(keep));
    assert!(!exists(&db, "Issued", &drop));
}

#[test]
fn the_ai_agent_previews_over_mcp_and_a_person_confirms() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    for field in ["email", "name"] {
        c["entities"]["Contact"]["fields"][field]["read"] = json!(["sales"]);
    }
    c["entities"]["Deal"]["fields"]["customer"]["read"] = json!(["sales"]);
    let mut app = keelson_core::App { db, contract: c, contract_path: String::new(), throttle: Default::default(), files: None };
    let call = |app: &mut keelson_core::App, a: &Actor, name: &str, args: Value| {
        keelson_core::mcp::handle(app, a, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap()
    };
    let text = |r: &Value| r["result"]["content"][0]["text"].as_str().unwrap_or("").to_string();
    let args = json!({"entity": "Customer", "keep": w.keep, "drop": w.drop});
    // the AI agent's key (a manager key) sees the plan, but cannot confirm it
    let mut key = manager();
    key.key = true;
    let r = call(&mut app, &key, "preview_merge", args.clone());
    let plan: Value = serde_json::from_str(&text(&r)).unwrap_or_else(|_| panic!("{}", r));
    assert_eq!(plan["can_confirm"], false);
    let hidden_move = json!({"entity": "Deal", "count": 1, "ids": [], "hidden": 1});
    assert!(plan["moves"].as_array().unwrap().contains(&hidden_move));
    let mut confirm = args.clone();
    confirm["confirm_token"] = plan["confirm_token"].clone();
    let r = call(&mut app, &key, "merge_records", confirm.clone());
    assert!(r["result"]["isError"] == json!(true) && text(&r).contains("person_required") || r.to_string().contains("person_required"), "{}", r);
    // no token, no merge
    let r = call(&mut app, &manager(), "merge_records", args.clone());
    assert!(r.to_string().contains("call preview_merge first"), "{}", r);
    // a person signed in through MCP: preview, then confirm
    let r = call(&mut app, &manager(), "preview_merge", args.clone());
    let plan: Value = serde_json::from_str(&text(&r)).unwrap();
    assert!(plan["collapse"][0].get("value").is_none());
    assert_eq!(plan["collapse"][0]["plan"]["drop"]["label"], Value::Null);
    confirm["confirm_token"] = plan["confirm_token"].clone();
    let r = call(&mut app, &manager(), "merge_records", confirm);
    assert!(r["result"]["isError"] != json!(true), "{}", r);
    let done: Value = serde_json::from_str(&text(&r)).unwrap();
    assert_eq!(done["collapse"], plan["collapse"]);
    assert!(done["moves"].as_array().unwrap().contains(&hidden_move));
    assert_eq!(get(&app.db, &app.contract, "Deal", &w.deal)["customer"], json!(w.keep));
}

#[test]
fn a_hidden_link_moves_without_listing_its_readable_record() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    let other = id(&call(&db, &c, "POST", "records/Deal", json!({"customer": w.drop, "name": "Aster Route"})));
    c["entities"]["Deal"]["fields"]["customer"]["read"] = json!(["sales"]);
    let path = format!("/api/v1/records/Deal/{}", w.deal);
    let (_, deal) = handle(&db, &c, &manager(), "GET", &path, "").unwrap();
    assert_eq!(deal["id"], w.deal);
    assert!(deal.get("customer").is_none());

    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let done = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap();
    for response in [&p, &done] {
        let mv = response["moves"].as_array().unwrap().iter().find(|m| m["entity"] == "Deal").unwrap();
        assert_eq!(*mv, json!({"entity": "Deal", "count": 2, "ids": [], "hidden": 2}));
        assert!(!response.to_string().contains(&w.deal));
        assert!(!response.to_string().contains(&other));
    }
    assert_eq!(get(&db, &c, "Deal", &w.deal)["customer"], w.keep);
    assert_eq!(get(&db, &c, "Deal", &other)["customer"], w.keep);
}

#[test]
fn only_the_collapse_through_the_readable_link_is_listed() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    c["entities"]["Contact"]["fields"]["customer"]["read"] = json!(["sales"]);
    c["entities"]["Contact"]["fields"]["secondary_customer"] = json!({"type": "ref", "entity": "Customer"});
    c["entities"]["Customer"]["merge"]["collapse"].as_array_mut().unwrap().push(json!({"entity": "Contact", "via": "secondary_customer", "key": "email_key"}));
    let left = id(&call(&db, &c, "POST", "records/Contact", json!({"customer": w.keep, "secondary_customer": w.keep, "name": "Aster", "email": "a@example.test"})));
    let right = id(&call(&db, &c, "POST", "records/Contact", json!({"customer": w.keep, "secondary_customer": w.drop, "name": "Aster Twin", "email": "a@example.test"})));
    for child in [&w.twin_keep, &w.twin_drop] {
        let (_, contact) = handle(&db, &c, &manager(), "GET", &format!("/api/v1/records/Contact/{}", child), "").unwrap();
        assert_eq!(contact["id"], *child);
        assert!(contact.get("customer").is_none());
    }
    let user = keelson_core::access::user_binding(&c, &manager());
    let internal = merge::plan(&db, &c, "Customer", &w.keep, &w.drop, &user, true).unwrap();

    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let done = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap();
    for response in [&p, &done] {
        assert_eq!(response["hidden_collapses"], json!({"Contact": 1}));
        assert_eq!(response["collapse"].as_array().unwrap().len(), 1);
        assert_eq!(response["collapse"][0]["into"], left);
        assert_eq!(response["collapse"][0]["from"], right);
        assert!(response["fill"].get("main_contact").is_none());
        assert!(!response.to_string().contains(&w.twin_keep));
        assert!(!response.to_string().contains(&w.twin_drop));
    }
    assert!(!exists(&db, "Contact", &w.twin_drop));
    assert!(!exists(&db, "Contact", &right));
    assert_eq!(get(&db, &c, "Customer", &w.keep)["main_contact"], w.twin_keep);
    let stored: String = db.query_row("SELECT plan FROM _merges", [], |r| r.get(0)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), internal);
    assert!(internal["collapse"].as_array().unwrap().iter().all(|c| c.get("via").is_none()));
}

#[test]
fn records_the_caller_cannot_read_are_counted_but_not_named() {
    // Sales may merge their own customers here without reading their children.
    let src = CONTRACT.replacen("    merge:\n      roles: [manager]\n      refuse:", "    merge:\n      roles: [manager, sales]\n      refuse:", 1);
    let (db, c) = test_support::open(&src);
    let w = world(&db, &c);
    call(&db, &c, "PATCH", &format!("records/Customer/{}", w.keep), json!({"owner": "sam"}));
    let sales = who("sam", &["sales"]);
    let p = merge_as(&db, &c, &sales, "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let deals = p["moves"].as_array().unwrap().iter().find(|m| m["entity"] == "Deal").cloned().unwrap();
    assert_eq!((deals["count"].clone(), deals["ids"].clone(), deals["hidden"].clone()), (json!(1), json!([]), json!(1)));
    // a manager sees them all, and no `hidden`
    let full = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let deals = full["moves"].as_array().unwrap().iter().find(|m| m["entity"] == "Deal").cloned().unwrap();
    assert_eq!((deals["ids"].as_array().unwrap().len(), deals.get("hidden").is_none()), (1, true));

    let user = keelson_core::access::user_binding(&c, &sales);
    let internal = merge::plan(&db, &c, "Customer", &w.keep, &w.drop, &user, true).unwrap();
    let done = merge_as(&db, &c, &sales, "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap();
    assert_eq!(done["merged"], true);
    for response in [&p, &done] {
        assert_eq!(response["hidden_collapses"], json!({"Contact": 1}));
        assert_eq!(response["collapse"], json!([]));
        let serialized = response.to_string();
        for secret in [&w.twin_keep, &w.twin_drop, &w.other_contact, &w.deal, &w.quote] {
            assert!(!serialized.contains(secret), "{}", serialized);
        }
        let child = &full["collapse"][0];
        for secret in [&child["value"], &child["plan"]["keep"]["label"], &child["plan"]["drop"]["label"]] {
            assert!(!serialized.contains(secret.as_str().unwrap()), "{}", serialized);
        }
    }
    assert!(!exists(&db, "Contact", &w.twin_drop));
    assert_eq!(get(&db, &c, "Customer", &w.keep)["main_contact"], json!(w.twin_keep));
    let stored: String = db.query_row("SELECT plan FROM _merges", [], |r| r.get(0)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), internal);
}

#[test]
fn the_result_uses_move_access_from_before_the_merge() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    c["entities"]["Deal"]["access"][0]["where"] = json!("customer.code == 'HAR'");
    c["entities"]["Quotation"]["access"][0]["where"] = json!("customer.code == 'HBC'");
    c["entities"]["Contact"]["access"][0]["where"] = json!("customer.code == 'HAR'");
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let done = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap();
    let moves = p["moves"].as_array().unwrap();
    assert_eq!(moves.iter().find(|m| m["entity"] == "Deal").unwrap()["ids"], json!([w.deal]));
    assert_eq!(moves.iter().find(|m| m["entity"] == "Quotation").unwrap()["hidden"], 1);
    assert_eq!(p["hidden_collapses"], json!({"Contact": 1}), "only one twin is readable");
    assert_eq!(p["moves"], done["moves"]);
    assert_eq!(p["collapse"], done["collapse"]);
}

#[test]
fn hidden_matching_fields_and_labels_are_redacted() {
    for key in ["email", "email_key"] {
        let (db, mut c) = test_support::open(CONTRACT);
        let w = world(&db, &c);
        let labels = [("Customer", &w.keep), ("Contact", &w.twin_keep), ("Contact", &w.twin_drop)]
            .map(|(ent, id)| get(&db, &c, ent, id)["name"].as_str().unwrap().to_string());
        let email = get(&db, &c, "Contact", &w.twin_keep)["email"].clone();
        call(&db, &c, "PATCH", &format!("records/Contact/{}", w.twin_drop), json!({"email": email}));
        c["entities"]["Customer"]["merge"]["collapse"][0]["key"] = json!(key);
        for (ent, field) in [("Customer", "name"), ("Contact", "name"), ("Contact", "email")] {
            c["entities"][ent]["fields"][field]["read"] = json!(["sales"]);
        }
        c["entities"]["Deal"]["access"][0]["roles"] = json!(["sales"]);
        let first = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
        call(&db, &c, "PATCH", &format!("records/Customer/{}", w.drop), json!({"name": "Vellum Quay Ledger"}));
        let err = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": first["confirm_token"]})).unwrap_err();
        assert_eq!(err.1, "stale_preview", "a hidden label still contributes to the digest");
        let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
        let done = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap();
        for response in [&p, &done] {
            let child = &response["collapse"][0];
            assert_eq!(child["from"], w.twin_drop);
            assert_eq!(child["into"], w.twin_keep);
            assert!(child.get("value").is_none());
            for plan in [response, &child["plan"]] {
                assert_eq!(plan["keep"].get("label"), Some(&Value::Null));
                assert_eq!(plan["drop"].get("label"), Some(&Value::Null));
            }
            let serialized = response.to_string();
            for secret in labels.iter().map(String::as_str).chain([email.as_str().unwrap(), "Vellum Quay Ledger"]) {
                assert!(!serialized.contains(secret), "{}", serialized);
            }
        }
        let warnings = p["warnings"].to_string();
        assert!(warnings.contains("3 moved record(s)") && warnings.contains(&w.keep) && warnings.contains(&w.drop), "{}", warnings);
    }
}

#[test]
fn a_broken_rule_hides_unreadable_records_and_fields() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    let other = id(&call(&db, &c, "POST", "records/Deal", json!({"customer": w.keep, "name": "Pebble Route"})));
    let refuse = |c: &Value| {
        let p = merge_as(&db, c, &manager(), "Deal", &other, json!({"drop": w.deal})).unwrap();
        merge::run(&db, c, &manager(), "Deal", &other, &json!({"drop": w.deal, "confirm_token": p["confirm_token"]}).to_string()).unwrap_err()
    };
    // This quotation becomes readable only during the failed merge.
    c["entities"]["Quotation"]["access"][0]["where"] = json!("deal.name == 'Pebble Route'");
    let err = refuse(&c);
    assert_eq!(err, (422, "merge_refused", "the merge would break a rule of Quotation".into(), None));

    c["entities"]["Quotation"]["access"][0].as_object_mut().unwrap().remove("where");
    c["entities"]["Quotation"]["fields"]["deal"]["read"] = json!(["sales"]);
    let err = refuse(&c);
    assert_eq!(err, (422, "merge_refused", "the merge would break a rule of Quotation".into(), None));
    c["entities"]["Quotation"]["fields"]["deal"].as_object_mut().unwrap().remove("read");
    for field in ["number", "customer"] {
        c["entities"]["Quotation"]["fields"][field]["read"] = json!(["sales"]);
    }
    let err = refuse(&c);
    assert_eq!(err, (422, "merge_refused", format!("the merge would break a rule of Quotation {}", w.quote), None));
    assert_eq!(get(&db, &c, "Quotation", &w.quote)["deal"], w.deal);
}

#[test]
fn a_uniqueness_failure_hides_the_value_of_a_hidden_field() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    c["entities"]["Customer"]["fields"]["code"]["read"] = json!(["sales"]);
    c["entities"]["Customer"]["merge"]["keep"]["set"]["code"] = json!("drop.code");
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let err = merge::run(&db, &c, &manager(), "Customer", &w.keep, &json!({"drop": w.drop, "confirm_token": p["confirm_token"]}).to_string()).unwrap_err();
    assert_eq!(err, (422, "not_unique", "the merge would break a uniqueness rule of Customer".into(), None));
    assert!(exists(&db, "Contact", &w.twin_drop));
}

#[test]
fn a_locked_collapse_does_not_name_the_child_of_a_hidden_link() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    c["entities"]["Contact"]["lifecycle"] = json!({"field": "title", "lock_states": ["IT head"]});
    let preview = |c: &Value| merge_as(&db, c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap_err();
    assert!(preview(&c).2.contains("Contact"));
    c["entities"]["Contact"]["fields"]["title"]["read"] = json!(["sales"]);
    assert_eq!(preview(&c), (409, "record_locked".into(), "the merge is blocked by a locked record".into()));
    c["entities"]["Contact"]["fields"]["title"].as_object_mut().unwrap().remove("read");
    c["entities"]["Contact"]["fields"]["customer"]["read"] = json!(["sales"]);
    assert_eq!(preview(&c), (409, "record_locked".into(), "the merge is blocked by a locked record".into()));
}

#[test]
fn in_use_does_not_name_a_hidden_link_created_during_the_merge() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    c["entities"]["Customer"]["merge"]["drop"] = json!("delete");
    c["entities"]["Customer"]["merge"]["keep"]["set"]["merged_into"] = json!("drop.id");
    c["entities"]["Customer"]["fields"]["merged_into"]["read"] = json!(["sales"]);
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let e = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap_err();
    assert_eq!(e, (409, "in_use".into(), "cannot delete a record that another record still refers to".into()));
    assert!(exists(&db, "Customer", &w.drop));
    assert!(get(&db, &c, "Customer", &w.keep)["merged_into"].is_null());
}

#[test]
fn a_rule_error_does_not_echo_an_expression_using_hidden_input() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    c["entities"]["Customer"]["merge"]["keep"]["set"]["merged_codes"] = json!("1 / (len(drop.phone) - 7)");
    let preview = |c: &Value| merge_as(&db, c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap_err();
    assert!(preview(&c).2.contains("division by zero"));
    c["entities"]["Customer"]["fields"]["phone"]["read"] = json!(["sales"]);
    assert_eq!(preview(&c), (422, "rule_error".into(), "a merge rule could not be evaluated".into()));
}

#[test]
fn hidden_rule_inputs_do_not_surface_in_writes_or_the_failed_records_label() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    c["entities"]["Customer"]["fields"]["phone"]["read"] = json!(["sales"]);
    c["entities"]["Customer"]["merge"]["keep"]["set"]["name"] = json!("drop.phone");
    c["entities"]["Customer"]["merge"]["drop"]["set"]["owner"] = json!("drop.phone");
    c["entities"]["Customer"]["invariants"] = json!([{"id": "named", "expr": "!contains(name, '-')", "message": "Use a name without a dash"}]);
    let preview = |c: &Value| merge_as(&db, c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let confirm = |c: &Value, p: &Value| merge_as(&db, c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]}));
    let p = preview(&c);
    assert!(p["keep_set"].get("name").is_none());
    assert!(p["drop_action"]["set"].get("owner").is_none());
    assert_eq!(confirm(&c, &p).unwrap_err(), (422, "merge_refused".into(), "the merge would break a rule of Customer Harbour College: Use a name without a dash".into()));

    c["entities"]["Customer"]["invariants"][0]["expr"] = json!("1 / (len(name) - 7) > 0");
    assert_eq!(confirm(&c, &preview(&c)).unwrap_err(), (422, "merge_refused".into(), "the merge would break a rule of Customer Harbour College".into()));
    c["entities"]["Customer"].as_object_mut().unwrap().remove("invariants");
    let done = confirm(&c, &preview(&c)).unwrap();
    assert!(done["keep_set"].get("name").is_none());
    assert!(done["drop_action"]["set"].get("owner").is_none());
    assert_eq!(get(&db, &c, "Customer", &w.keep)["name"], "03-1234");
    assert_eq!(get(&db, &c, "Customer", &w.drop)["owner"], "03-1234");
}

#[test]
fn uniqueness_does_not_echo_a_new_value_from_a_hidden_field() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    call(&db, &c, "POST", "records/Customer", json!({"name": "Aster Works", "code": "03-1234"}));
    c["entities"]["Customer"]["fields"]["phone"]["read"] = json!(["sales"]);
    c["entities"]["Customer"]["merge"]["keep"]["set"]["code"] = json!("drop.phone");
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let err = merge::run(&db, &c, &manager(), "Customer", &w.keep, &json!({"drop": w.drop, "confirm_token": p["confirm_token"]}).to_string()).unwrap_err();
    assert_eq!(err, (422, "not_unique", "the merge would break a uniqueness rule of Customer".into(), None));
}

fn refused_merge_with_linked_label(actor: &Actor, label_points_to_keep: bool) -> (String, String) {
    let (db, c) = test_support::open(r#"
roles:
  manager: { title: Manager }
entities:
  Parent:
    fields:
      title: { type: text }
      alternate_title: { type: text, read: [] }
    access:
      - { roles: [manager], allow: [read, update] }
    merge:
      roles: [manager]
      keep:
        set: { title: "drop.alternate_title" }
      drop: delete
  Child:
    label: "{parent.title}"
    fields:
      parent: { type: ref, entity: Parent, required: true }
      placement: { type: ref, entity: Parent, required: true }
    access:
      - { roles: [manager], allow: [read] }
    invariants:
      - { id: placement_title, expr: "placement.title == 'Dapplemere'", message: "The child needs its original placement" }
"#);
    let keep = id(&call(&db, &c, "POST", "records/Parent", json!({"title": "Bramblewick"})));
    let drop = id(&call(&db, &c, "POST", "records/Parent", json!({"title": "Dapplemere", "alternate_title": "Fablethimble"})));
    let untouched = id(&call(&db, &c, "POST", "records/Parent", json!({"title": "Wrenwhistle"})));
    let parent = if label_points_to_keep { &keep } else { &untouched };
    let child = id(&call(&db, &c, "POST", "records/Child", json!({"parent": parent, "placement": drop})));
    let p = merge_as(&db, &c, actor, "Parent", &keep, json!({"drop": drop})).unwrap();
    let (status, code, message) = merge_as(&db, &c, actor, "Parent", &keep, json!({"drop": drop, "confirm_token": p["confirm_token"]})).unwrap_err();
    assert_eq!((status, code.as_str()), (422, "merge_refused"));
    assert_eq!(get(&db, &c, "Parent", &keep)["title"], "Bramblewick");
    assert_eq!(get(&db, &c, "Child", &child)["placement"], drop);
    (child, message)
}

#[test]
fn refused_merge_label_uses_id_when_link_points_to_touched_record() {
    let (child, message) = refused_merge_with_linked_label(&manager(), true);
    assert_eq!(message, format!("the merge would break a rule of Child {}: The child needs its original placement", child));
}

#[test]
fn refused_merge_label_reads_through_link_to_untouched_record() {
    let (_, message) = refused_merge_with_linked_label(&manager(), false);
    assert_eq!(message, "the merge would break a rule of Child Wrenwhistle: The child needs its original placement");
}

#[test]
fn refused_merge_label_reads_through_link_for_all_data_actor() {
    let (_, message) = refused_merge_with_linked_label(&root(), true);
    assert_eq!(message, "the merge would break a rule of Child Fablethimble: The child needs its original placement");
}

#[test]
fn uniqueness_does_not_echo_a_link_to_an_unreadable_record() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    call(&db, &c, "PATCH", &format!("records/Customer/{}", w.keep), json!({"main_contact": w.other_contact}));
    call(&db, &c, "POST", "records/Customer", json!({"name": "Aster Works", "code": "AST", "main_contact": w.other_contact}));
    c["entities"]["Customer"]["fields"]["main_contact"]["unique"] = json!(true);
    c["entities"]["Contact"]["access"][0]["roles"] = json!(["sales"]);
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let err = merge::run(&db, &c, &manager(), "Customer", &w.keep, &json!({"drop": w.drop, "confirm_token": p["confirm_token"]}).to_string()).unwrap_err();
    assert_eq!(err, (422, "not_unique", "the merge would break a uniqueness rule of Customer".into(), None));
}

#[test]
fn a_database_error_does_not_echo_a_private_row() {
    let (db, mut c) = test_support::open(CONTRACT);
    let w = world(&db, &c);
    c["entities"]["Deal"]["fields"]["customer"]["read"] = json!(["sales"]);
    db.execute_batch("CREATE TRIGGER refuse_move BEFORE UPDATE ON Deal BEGIN SELECT json_extract('{}', OLD.data); END;").unwrap();
    let p = merge_as(&db, &c, &root(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let e = merge_as(&db, &c, &root(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap_err();
    assert!(e.2.contains(&w.drop));
    let p = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop})).unwrap();
    let e = merge_as(&db, &c, &manager(), "Customer", &w.keep, json!({"drop": w.drop, "confirm_token": p["confirm_token"]})).unwrap_err();
    assert_eq!(e, (400, "db_error".into(), "the database could not complete the merge request".into()));
    assert_eq!(get(&db, &c, "Deal", &w.deal)["customer"], w.drop);
}
