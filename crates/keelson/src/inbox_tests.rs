//! The approval inbox (inbox.rs): `GET /api/v1/inbox` and MCP
//! `my_pending_approvals` list the records waiting for a decision the caller
//! may make right now, never a record they may not read, and never a
//! decision a save would refuse.
use crate::documents_tests::{workspace, T};
use serde_json::{json, Value};

const APP: &str = r#"
keelson: 1
app: { name: inbox, title: Inbox }
roles:
  sales:    { title: Sales }
  manager:  { title: Manager, inherits: [sales] }
entities:
  Expense:
    label: title
    list: [title, amount, owner, status]
    fields:
      title: { type: text, required: true }
      amount: { type: money, required: true }
      owner: { type: text }
      dept: { type: text }
      reason: { type: text }
      status: { type: enum, values: [Draft, Pending, Approved, Paid], default: Draft }
    access:
      - { roles: [sales], allow: [read, create, update], where: "owner == user.name" }
      - { roles: [manager], allow: [read, update], where: "dept != 'board'" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Pending, Approved, Paid]
      terminal: [Paid]
      lock_states: [Pending, Approved]
      transitions:
        - { name: submit, from: [Draft], to: Pending }
        - name: approve
          from: [Pending]
          to: Approved
          roles: [manager]
          guard: "owner != user.name && amount <= 5000"
          message: "Not your own, and at most 5,000"
          approval: true
        - name: send_back
          title: Send back
          from: [Pending, Approved]
          to: Draft
          roles: [manager]
          inputs: [reason]
          guard: "trim(reason) != ''"
          message: "Say why"
          approval: { title: Return to sender, from: [Pending] }
        - { name: pay, from: [Approved], to: Paid, roles: [manager] }
  Leave:
    label: who
    fields:
      who: { type: text, required: true }
      days: { type: number }
      status: { type: enum, values: [Asked, Granted], default: Asked }
    access:
      - { roles: [sales], allow: [read, create] }
      - { roles: [manager], allow: [all] }
    lifecycle:
      field: status
      initial: Asked
      states: [Asked, Granted]
      transitions:
        - { name: grant, from: [Asked], to: Granted, roles: [manager], approval: true }
  Note:
    fields:
      text: { type: text }
"#;

fn add(t: &mut T, ent: &str, body: Value) -> String {
    let admin = t.admin.clone();
    let (c, r) = t.json(&admin, "POST", &format!("/api/v1/records/{}", ent), body);
    assert_eq!(c, 201, "{}", r);
    r["id"].as_str().unwrap().to_string()
}

fn mv(t: &mut T, ent: &str, id: &str, body: Value) -> (u16, Value) {
    let admin = t.admin.clone();
    t.json(&admin, "PATCH", &format!("/api/v1/records/{}/{}", ent, id), body)
}

fn inbox(t: &mut T, key: &str, q: &str) -> Value {
    let (c, r) = t.json(key, "GET", &format!("/api/v1/inbox{}", q), Value::Null);
    assert_eq!(c, 200, "{}", r);
    r
}

fn listed(r: &Value) -> Vec<(String, Vec<String>)> {
    let mut v: Vec<(String, Vec<String>)> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["label"].as_str().unwrap_or("").to_string(), i["decisions"].as_array().unwrap().iter().map(|d| d["move"].as_str().unwrap().to_string()).collect()))
        .collect();
    v.sort();
    v
}

/// A pending expense: created as a draft, then submitted.
fn pending(t: &mut T, title: &str, amount: f64, owner: &str, dept: &str) -> String {
    let id = add(t, "Expense", json!({"title": title, "amount": amount, "owner": owner, "dept": dept}));
    let (c, r) = mv(t, "Expense", &id, json!({"status": "Pending"}));
    assert_eq!(c, 200, "{}", r);
    id
}

fn seeded() -> (T, String) {
    let mut t = workspace(APP);
    let manager = t.manager.clone();
    let me = t.json(&manager, "GET", "/api/v1/whoami", Value::Null).1["actor"].as_str().unwrap().to_string();
    pending(&mut t, "Taxi", 40.0, "sam", "ops");
    pending(&mut t, "Laptop", 9000.0, "sam", "ops"); // above the guard's limit: only send back
    pending(&mut t, "Own trip", 100.0, &me, "ops"); // the manager's own: only send back
    pending(&mut t, "Board dinner", 300.0, "sam", "board"); // the manager may not read it
    let approved = pending(&mut t, "Hotel", 200.0, "sam", "ops");
    assert_eq!(mv(&mut t, "Expense", &approved, json!({"status": "Approved"})).0, 200);
    add(&mut t, "Expense", json!({"title": "Draft lunch", "amount": 10, "owner": "sam", "dept": "ops"}));
    add(&mut t, "Leave", json!({"who": "Siti", "days": 2}));
    (t, me)
}

#[test]
fn an_approver_sees_what_waits_for_them_and_only_the_decisions_they_may_make() {
    let (mut t, _) = seeded();
    let manager = t.manager.clone();
    let r = inbox(&mut t, &manager, "");
    assert_eq!(r["can_approve"], json!(true));
    assert_eq!(r["count"], json!(4), "{}", r);
    assert_eq!(
        listed(&r),
        vec![
            ("Laptop".to_string(), vec!["send_back".to_string()]),
            ("Own trip".to_string(), vec!["send_back".to_string()]),
            ("Siti".to_string(), vec!["grant".to_string()]),
            ("Taxi".to_string(), vec!["approve".to_string(), "send_back".to_string()]),
        ]
    );
    // a hidden record (Board dinner), an approved one (Hotel: send_back is no
    // decision there) and a draft are never listed
    let s = r.to_string();
    assert!(!s.contains("Board dinner") && !s.contains("Hotel") && !s.contains("Draft lunch"), "{}", s);
    // each item says what to send to decide
    let taxi = r["items"].as_array().unwrap().iter().find(|i| i["label"] == "Taxi").unwrap();
    assert_eq!(taxi["entity"], "Expense");
    assert_eq!(taxi["state"], "Pending");
    assert!(taxi["waiting_since"].is_string());
    assert_eq!(taxi["summary"]["amount"], json!(40.0));
    assert!(taxi["summary"].get("status").is_none(), "the state is not repeated in the summary");
    let back = &taxi["decisions"][1];
    assert_eq!(back["title"], "Return to sender");
    assert_eq!(back["field"], "status");
    assert_eq!(back["to"], "Draft");
    assert_eq!(back["needs_input"], json!(true));
    assert_eq!(back["inputs"][0]["field"], "reason");
    assert_eq!(taxi["decisions"][0]["needs_input"], json!(false));
    assert_eq!(taxi["decisions"][0]["title"], "Approve");
    // only one entity, and a limit
    assert_eq!(listed(&inbox(&mut t, &manager, "?entity=Leave")).len(), 1);
    let one = inbox(&mut t, &manager, "?limit=1");
    assert_eq!((one["items"].as_array().unwrap().len(), one["count"].clone(), one["truncated"].clone()), (1, json!(4), json!(true)));
    let (c, _) = t.json(&manager, "GET", "/api/v1/inbox?entity=Nope", Value::Null);
    assert_eq!(c, 404);
    let (c, _) = t.json(&manager, "GET", "/api/v1/inbox?sort=x", Value::Null);
    assert_eq!(c, 400);
}

#[test]
fn someone_who_cannot_approve_has_an_empty_inbox_and_an_admin_sees_everything() {
    let (mut t, _) = seeded();
    for key in [t.sales.clone(), t.nobody.clone()] {
        let r = inbox(&mut t, &key, "");
        assert_eq!((r["can_approve"].clone(), r["count"].clone()), (json!(false), json!(0)), "{}", r);
    }
    let admin = t.admin.clone();
    let r = inbox(&mut t, &admin, "");
    // admins may make any move and read every record; guards still apply
    let names: Vec<String> = listed(&r).into_iter().map(|x| x.0).collect();
    assert_eq!(names, vec!["Board dinner", "Laptop", "Own trip", "Siti", "Taxi"]);
}

#[test]
fn a_decision_is_an_ordinary_update_and_leaves_the_inbox() {
    let (mut t, _) = seeded();
    let manager = t.manager.clone();
    let r = inbox(&mut t, &manager, "");
    let taxi = r["items"].as_array().unwrap().iter().find(|i| i["label"] == "Taxi").unwrap().clone();
    let path = format!("/api/v1/records/Expense/{}", taxi["id"].as_str().unwrap());
    // the guard that reads the input refuses without it, as needs_input said
    let (c, e) = t.json(&manager, "PATCH", &path, json!({"status": "Draft", "version": taxi["version"]}));
    assert_eq!(c, 422, "{}", e);
    let (c, e) = t.json(&manager, "PATCH", &path, json!({"status": "Approved", "version": taxi["version"]}));
    assert_eq!(c, 200, "{}", e);
    let after = listed(&inbox(&mut t, &manager, ""));
    assert!(!after.iter().any(|x| x.0 == "Taxi"), "{:?}", after);
    // sending back with a reason
    let laptop = r["items"].as_array().unwrap().iter().find(|i| i["label"] == "Laptop").unwrap().clone();
    let (c, e) = t.json(&manager, "PATCH", &format!("/api/v1/records/Expense/{}", laptop["id"].as_str().unwrap()), json!({"status": "Draft", "reason": "too dear", "version": laptop["version"]}));
    assert_eq!(c, 200, "{}", e);
    assert_eq!(inbox(&mut t, &manager, "")["count"], json!(2));
}

#[test]
fn mcp_my_pending_approvals_is_the_same_inbox() {
    let (mut t, _) = seeded();
    let manager = t.manager.clone();
    let (_, tools) = t.json(&manager, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let tool = tools["result"]["tools"].as_array().unwrap().iter().find(|x| x["name"] == "my_pending_approvals").cloned().expect("the tool is listed");
    assert_eq!(tool["annotations"]["readOnlyHint"], json!(true));
    let (_, out) = t.json(&manager, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "my_pending_approvals", "arguments": {"entity": "Expense"}}}));
    assert_eq!(out["result"]["isError"], json!(false), "{}", out);
    let r: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r["count"], json!(3), "{}", r);
    let sales = t.sales.clone();
    let (_, out) = t.json(&sales, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "my_pending_approvals", "arguments": {}}}));
    let r: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!((r["count"].clone(), r["can_approve"].clone()), (json!(0), json!(false)));
    // and the REST description names it
    let admin = t.admin.clone();
    let (_, spec) = t.json(&admin, "GET", "/api/v1/openapi.json", Value::Null);
    assert!(spec["paths"].get("/api/v1/inbox").is_some());
}

#[test]
fn contract_checks() {
    let with = |approval: &str| APP.replace("approval: { title: Return to sender, from: [Pending] }", approval);
    let errs = |approval: &str| keelson_core::changes::parse_and_check(&with(approval)).err().unwrap_or_default().join("\n");
    assert_eq!(errs("approval: { title: Return to sender, from: [Pending] }"), "");
    assert_eq!(errs("approval: false"), "");
    assert!(errs("approval: yes please").contains("must be true, or { title, from }"));
    assert!(errs("approval: { from: [Paid] }").contains("`Paid` is not one of the states this move leaves"));
    assert!(errs("approval: { from: Pending }").contains("must be a list of states"));
    assert!(errs("approval: { who: [manager] }").contains("unknown option `who`"));
    assert!(errs("approval: { title: 3 }").contains("title: must be text"));
}
