//! Access rules that read through a link, end to end on SQLite and (with
//! KEELSON_TEST_POSTGRES) PostgreSQL: an account manager sees only the
//! accounts they own or back up, and through `account`, only those
//! accounts' jobs and the jobs' tasks. Checked on every way in: list, get,
//! search, labels, lookups, rollups, documents, notifications, numbering on
//! create, writes and batches.
use crate::documents_tests::T;
use crate::{backends, filestore};
use keelson_core::access::{self, Links};
use keelson_core::auth::{self, Scope};
use keelson_core::db::Db;
use keelson_core::http::{Request, Server};
use keelson_core::{changes, oauth, params, users, App};
use serde_json::{json, Value};
use std::rc::Rc;

pub const APP: &str = r##"
keelson: 1
app: { name: service, title: Service, timezone: "+08:00" }
roles:
  manager: { title: Account manager }
  clerk: { title: Clerk }
  bot: { title: Automations }
entities:
  Person:
    label: name
    fields:
      name: { type: text, required: true }
      login: { type: user }
    access:
      - { roles: [manager, bot], allow: [read] }
  Account:
    label: name
    search: true
    fields:
      name: { type: text, required: true, searchable: true }
      code: { type: text, required: true }
      owner: { type: ref, entity: Person }
      backup: { type: ref, entity: Person }
    computed:
      job_count: { type: number, rollup: { entity: Job, via: account, op: count } }
      job_total: { type: money, rollup: { entity: Job, via: account, op: sum, field: amount } }
    access:
      - { roles: [manager], allow: [read, update], where: "owner.login == user.name || backup.login == user.name" }
      - { roles: [bot], allow: [read] }
  Job:
    label: number
    search: true
    fields:
      number: { type: text, numbering: { pattern: "{account.code}-{seq:3}" } }
      account: { type: ref, entity: Account, required: true }
      referral: { type: ref, entity: Account }
      title: { type: text, required: true, searchable: true }
      amount: { type: money, default: 0 }
    computed:
      account_name: { type: text, expr: "account.name" }
      referral_name: { type: text, expr: "referral.name" }
      task_count: { type: number, rollup: { entity: Task, via: job, op: count } }
    access:
      - { roles: [manager], allow: [read, create, update], where: "account.owner.login == user.name || account.backup.login == user.name" }
      - { roles: [bot], allow: [all] }
    documents:
      sheet:
        title: Job sheet
        template: |
          <html><body><h1>{{ record.number }}</h1><p>{{ record.account_name }}</p></body></html>
  Task:
    fields:
      job: { type: ref, entity: Job, required: true, part_of: true }
      note: { type: text, required: true }
    computed:
      account_name: { type: text, expr: "job.account.name" }
    access:
      - { roles: [manager], allow: [all], where: "job.account.owner.login == user.name || job.account.backup.login == user.name" }
      - { roles: [bot], allow: [all] }
automations:
  tell:
    run_as: bot
    when: { entity: Job, created: true }
    do:
      - notify: { to: [manager], title: "New job {title}" }
"##;

/// A workspace on `db` (a fresh SQLite file, or a PostgreSQL database).
fn space(db: Db) -> T {
    let dir = std::env::temp_dir().join(format!("keelson-links-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    auth::ensure(&db).unwrap();
    oauth::ensure(&db).unwrap();
    users::ensure(&db).unwrap();
    changes::ensure(&db).unwrap();
    let contract = changes::parse_and_check(APP).unwrap_or_else(|e| panic!("{:?}", e));
    keelson_core::ensure_tables(&db, &contract).unwrap();
    changes::record_version(&db, APP, "test", None, "test").unwrap();
    let key = |name: &str, scope: Scope| auth::create(&db, name, scope, &[]).unwrap();
    let (admin, builder, sales, manager, nobody) = (key("admin", Scope::Owner), key("builder", Scope::Build), key("k1", Scope::Use), key("k2", Scope::Use), key("k3", Scope::Use));
    let store: Rc<dyn keelson_core::files::FileStore> = Rc::new(filestore::LocalDir { dir: dir.join("files") });
    let app = App { db, contract, contract_path: dir.join("contract.yaml").to_string_lossy().to_string(), throttle: users::Throttle::default(), files: Some(store) };
    T { s: Server::new(app, "", false, false), admin, builder, sales, manager, nobody, dir }
}

/// A person with an account, these roles and a session; answers the session.
fn person(t: &mut T, name: &str, roles: &[&str]) -> String {
    users::create(&t.s.app.db, name, "a long password 1", Scope::Use).unwrap();
    users::set_roles(&t.s.app.db, name, &roles.iter().map(|r| r.to_string()).collect::<Vec<_>>()).unwrap();
    users::start_session(&t.s.app.db, name).unwrap()
}

fn req(t: &mut T, session: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let b = if body.is_null() { vec![] } else { body.to_string().into_bytes() };
    let headers = vec![("Host".to_string(), "localhost".to_string()), ("Cookie".to_string(), format!("{}={}", users::COOKIE, session)), ("Content-Type".to_string(), "application/json".to_string())];
    let r = t.s.handle(&Request { method: method.into(), path: path.into(), query: query.into(), body: b, headers, peer_loopback: true, peer_ip: Some("127.0.0.1".into()) });
    (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
}

fn ok(r: (u16, Value), want: u16) -> Value {
    assert_eq!(r.0, want, "{}", r.1);
    r.1
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn field(items: &Value, f: &str) -> Vec<String> {
    let mut v: Vec<String> = items["items"].as_array().unwrap().iter().map(|i| i[f].as_str().unwrap_or("").to_string()).collect();
    v.sort();
    v
}

fn run(t: &mut T) {
    while t.s.run_automations(100, 60_000).more {}
}

fn notified(t: &mut T, session: &str) -> Vec<String> {
    let r = ok(req(t, session, "GET", "/api/v1/notifications", Value::Null), 200);
    let mut v: Vec<String> = r["items"].as_array().unwrap().iter().map(|n| n["title"].as_str().unwrap().to_string()).collect();
    v.sort();
    v
}

/// The whole story, on whichever database `t` has.
fn scenario(t: &mut T) {
    let (ana, ben, cid) = (person(t, "ana", &["manager"]), person(t, "ben", &["manager"]), person(t, "cid", &["manager"]));
    let admin = t.admin.clone();
    let post = |t: &mut T, ent: &str, body: Value| ok(t.json(&admin, "POST", &format!("/api/v1/records/{}", ent), body), 201);
    let (p_ana, p_ben, p_cid) = (post(t, "Person", json!({"name": "Ana", "login": "ana"})), post(t, "Person", json!({"name": "Ben", "login": "ben"})), post(t, "Person", json!({"name": "Cid", "login": "cid"})));
    // Acme: owned by ana, backed up by ben. Beta: owned by cid, no backup.
    let acme = post(t, "Account", json!({"name": "Acme Works", "code": "ACME", "owner": id(&p_ana), "backup": id(&p_ben)}));
    let beta = post(t, "Account", json!({"name": "Beta Trading", "code": "BETA", "owner": id(&p_cid)}));
    let j1 = post(t, "Job", json!({"account": id(&acme), "referral": id(&beta), "title": "Pump repair", "amount": 100}));
    let j2 = post(t, "Job", json!({"account": id(&beta), "title": "Pump service", "amount": 70}));
    assert_eq!((j1["number"].as_str(), j2["number"].as_str()), (Some("ACME-001"), Some("BETA-001")));
    post(t, "Task", json!({"job": id(&j1), "note": "order seal"}));
    post(t, "Task", json!({"job": id(&j2), "note": "book visit"}));
    run(t);

    // list: owner and backup see Acme's job, the other manager Beta's, the admin both
    let jobs = |t: &mut T, who: &str| field(&ok(req(t, who, "GET", "/api/v1/records/Job", Value::Null), 200), "number");
    assert_eq!(jobs(t, &ana), ["ACME-001"]);
    assert_eq!(jobs(t, &ben), ["ACME-001"]);
    assert_eq!(jobs(t, &cid), ["BETA-001"], "an empty backup link does not lock the owner out");
    assert_eq!(field(&ok(t.json(&admin, "GET", "/api/v1/records/Job", Value::Null), 200), "number"), ["ACME-001", "BETA-001"]);
    assert_eq!(field(&ok(req(t, &ana, "GET", "/api/v1/records/Account", Value::Null), 200), "name"), ["Acme Works"]);
    assert_eq!(field(&ok(req(t, &cid, "GET", "/api/v1/records/Task", Value::Null), 200), "note"), ["book visit"], "two links away");
    assert_eq!(field(&ok(req(t, &ana, "GET", "/api/v1/records/Job?title=Pump%20service", Value::Null), 200), "number"), Vec::<String>::new(), "a filter finds nothing unreadable");

    // get: a record you may not read does not exist
    assert_eq!(req(t, &ana, "GET", &format!("/api/v1/records/Job/{}", id(&j2)), Value::Null).0, 404);
    assert_eq!(req(t, &ana, "GET", &format!("/api/v1/records/Account/{}", id(&beta)), Value::Null).0, 404);
    assert_eq!(req(t, &ana, "GET", &format!("/api/v1/explain/Job/{}", id(&j2)), Value::Null).0, 404);
    let got = ok(req(t, &ben, "GET", &format!("/api/v1/records/Job/{}", id(&j1)), Value::Null), 200);
    // lookups and rollups across the link: reading the job means reading its account
    assert_eq!(got["account_name"], "Acme Works", "{}", got);
    assert_eq!(got["task_count"], 1, "{}", got);
    // ... but not through a link the rule does not follow: the referral may be anyone's
    assert!(got.get("referral_name").is_none(), "{}", got);
    let acct = ok(req(t, &ana, "GET", &format!("/api/v1/records/Account/{}", id(&acme)), Value::Null), 200);
    assert_eq!((acct["job_count"].as_f64(), acct["job_total"].as_f64()), (Some(1.0), Some(100.0)), "{}", acct);
    let task = &ok(req(t, &cid, "GET", "/api/v1/records/Task", Value::Null), 200)["items"][0];
    assert_eq!(task["account_name"], "Beta Trading", "{}", task);

    // labels: never the name of a record the person may not read
    let listed = ok(req(t, &ana, "GET", "/api/v1/records/Job?labels=1", Value::Null), 200);
    let names = listed["_labels"]["Account"].as_object().cloned().unwrap_or_default();
    assert!(names.contains_key(&id(&acme)) && !names.contains_key(&id(&beta)), "{}", listed["_labels"]);
    assert!(!listed.to_string().contains("Beta Trading"), "{}", listed);

    // search
    let s = ok(req(t, &ana, "GET", "/api/v1/search?q=pump", Value::Null), 200);
    let hits: Vec<&str> = s["items"].as_array().unwrap().iter().map(|i| i["label"].as_str().unwrap_or("")).collect();
    assert_eq!(hits, ["ACME-001"], "{}", s);
    let s = ok(req(t, &ana, "GET", "/api/v1/search?q=trading", Value::Null), 200);
    assert!(s["items"].as_array().unwrap().is_empty(), "{}", s);

    // documents
    let d = ok(req(t, &ben, "GET", &format!("/api/v1/documents/Job/{}/sheet?format=json", id(&j1)), Value::Null), 200);
    assert_eq!(d["record"]["account_name"], "Acme Works", "{}", d);
    assert_eq!(req(t, &ana, "GET", &format!("/api/v1/documents/Job/{}/sheet?format=json", id(&j2)), Value::Null).0, 404);
    assert_eq!(req(t, &ana, "GET", &format!("/api/v1/documents/Job/{}", id(&j2)), Value::Null).0, 404);

    // notifications: only the managers who may read the new job
    assert_eq!(notified(t, &ana), ["New job Pump repair"]);
    assert_eq!(notified(t, &ben), ["New job Pump repair"]);
    assert_eq!(notified(t, &cid), ["New job Pump service"]);

    // create: numbered through the link; only on an account of one's own
    let mine = ok(req(t, &ben, "POST", "/api/v1/records/Job", json!({"account": id(&acme), "title": "Valve"})), 201);
    assert_eq!(mine["number"], "ACME-002");
    assert_eq!(req(t, &ana, "POST", "/api/v1/records/Job", json!({"account": id(&beta), "title": "Sneaky"})).0, 403);
    // update: the change must leave the job one they may still hold
    assert_eq!(req(t, &ana, "PATCH", &format!("/api/v1/records/Job/{}", id(&j1)), json!({"account": id(&beta)})).0, 403);
    ok(req(t, &ana, "PATCH", &format!("/api/v1/records/Job/{}", id(&j1)), json!({"title": "Pump repair (urgent)"})), 200);
    assert_eq!(req(t, &cid, "PATCH", &format!("/api/v1/records/Job/{}", id(&j1)), json!({"title": "x"})).0, 404);
    // moving the account to another owner moves its jobs with it, at once
    ok(t.json(&admin, "PATCH", &format!("/api/v1/records/Account/{}", id(&acme)), json!({"backup": id(&p_cid)})), 200);
    assert_eq!(jobs(t, &ben), Vec::<String>::new());
    assert_eq!(jobs(t, &cid), ["ACME-001", "ACME-002", "BETA-001"]);
    ok(t.json(&admin, "PATCH", &format!("/api/v1/records/Account/{}", id(&acme)), json!({"backup": id(&p_ben)})), 200);

    // batch: a job and its task on one's own account; nothing on someone else's
    let ops = |acct: &str| json!({"operations": [
        {"method": "POST", "path": "/api/v1/records/Job", "body": {"account": acct, "title": "Batched"}, "ref": "j"},
        {"method": "POST", "path": "/api/v1/records/Task", "body": {"job": "$j.id", "note": "first"}}]});
    let r = req(t, &ana, "POST", "/api/v1/batch", ops(&id(&acme)));
    assert_eq!(r.0, 200, "{}", r.1);
    let r = req(t, &ana, "POST", "/api/v1/batch", ops(&id(&beta)));
    assert_eq!(r.0, 403, "{}", r.1);
    assert_eq!(jobs(t, &cid), ["BETA-001"], "the refused batch left nothing");

    // a stored record that carries its own `$links` never decides access
    let db = &t.s.app.db;
    let fake = json!({"account": id(&acme), "title": "Forged", "$links": {"account": {"owner": id(&p_cid)}, "account.owner": {"login": "cid"}}});
    db.execute("UPDATE \"Job\" SET data = ?1 WHERE id = ?2", params![fake.to_string(), id(&j1)]).unwrap();
    assert!(!jobs(t, &cid).contains(&"ACME-001".to_string()));
    let r = req(t, &cid, "POST", "/api/v1/records/Job", json!({"account": id(&acme), "title": "x", "$links": {"account.owner": {"login": "cid"}}}));
    assert!(r.0 == 400 || r.0 == 403 || r.0 == 422, "{:?}", r);

    // what the access report says
    let a = ok(t.json(&admin, "GET", "/api/v1/access", Value::Null), 200);
    let job = &a["roles"]["manager"]["entities"]["Job"];
    assert_eq!(job["reads_through_links"], json!({"account": "Account", "account.owner": "Person", "account.backup": "Person"}), "{}", job);
    assert!(job["read"].as_str().unwrap().starts_with("only where account.owner.login == user.name"), "{}", job);
    assert!(a["note"].as_str().unwrap().contains("never shown"));
    assert_eq!(a["roles"]["manager"]["entities"]["Job"]["hidden_fields"], json!(["referral_name"]));
    assert_eq!(a["roles"]["clerk"]["entities"]["Job"]["read"], "no");
}

#[test]
fn a_manager_sees_only_the_accounts_they_own_or_back_up_and_their_jobs_sqlite() {
    let dir = std::env::temp_dir().join(format!("keelson-links-db-{}-{}", std::process::id(), keelson_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = backends::open(dir.join("k.db").to_str().unwrap()).unwrap();
    let mut t = space(db);
    scenario(&mut t);
}

#[test]
fn a_manager_sees_only_the_accounts_they_own_or_back_up_and_their_jobs_postgres() {
    let Some(pg) = crate::migrate_tests::PgDb::new("links") else {
        return crate::migrate_tests::skip_note("a_manager_sees_only_the_accounts_they_own_or_back_up_and_their_jobs_postgres");
    };
    let mut t = space(backends::open(&pg.url).unwrap());
    scenario(&mut t);
    drop(t);
}

/// The contract without the job number (and the document that shows it).
fn without_number(c: &mut Value) {
    let job = c["entities"]["Job"].as_object_mut().unwrap();
    job.remove("documents");
    job["fields"].as_object_mut().unwrap().remove("number");
    job.insert("label".into(), json!("title"));
}

/// A looser `create` or `update` rule shows its reply to the writer, so a
/// value read through the link is then hidden (or the number refused), even
/// though the `read` rules match.
#[test]
fn a_looser_create_or_update_rule_hides_what_reading_would_show() {
    for (action, w) in [("create", None), ("update", Some("title != ''"))] {
        let mut c: Value = serde_yaml::from_str(APP).unwrap();
        let mut rule = json!({"roles": ["manager"], "allow": [action]});
        if let Some(w) = w {
            rule["where"] = json!(w);
        }
        c["entities"]["Job"]["access"].as_array_mut().unwrap().push(rule);
        let e = changes::parse_and_check(&serde_yaml::to_string(&c).unwrap()).unwrap_err().join("\n");
        assert!(e.contains("`{account.code}` is not visible to everyone who can read `number`"), "{}: {}", action, e);
        // without the number, the lookup is hidden instead
        without_number(&mut c);
        let c = changes::parse_and_check(&serde_yaml::to_string(&c).unwrap()).unwrap();
        let m = crate::test_support::who("ana", &["manager"]);
        assert!(access::hidden(&c, &c["entities"]["Job"], &m).contains("account_name"), "{}", action);
        // the account's total still counts only jobs its reader may read
        assert!(!access::hidden(&c, &c["entities"]["Account"], &m).contains("job_total"), "{}", action);
    }
}

/// A linked record that cannot be read (here: its table is gone) denies,
/// even for a rule that a missing record would satisfy.
#[test]
fn a_linked_record_that_cannot_be_read_denies() {
    let mut c: Value = serde_yaml::from_str(APP).unwrap();
    c["entities"]["Job"]["access"] = json!([{"roles": ["manager"], "allow": ["read"], "where": "account.owner.login != user.name"}]);
    without_number(&mut c);
    let yaml = serde_yaml::to_string(&c).unwrap();
    let (db, c) = crate::test_support::open(&yaml);
    let root = crate::test_support::root();
    let post = |path: &str, body: Value| keelson_core::handle(&db, &c, &root, "POST", &format!("/api/v1/records/{}", path), &body.to_string()).unwrap().1;
    let acct = post("Account", json!({"name": "Acme", "code": "A"}));
    let job = post("Job", json!({"account": id(&acct), "title": "x"}));
    let ana = crate::test_support::who("ana", &["manager"]);
    assert!(access::can(&db, &c, &c["entities"]["Job"], &ana, "read", &job), "no owner: the rule holds");
    db.execute("DROP TABLE \"Account\"", params![]).unwrap();
    assert!(!access::can(&db, &c, &c["entities"]["Job"], &ana, "read", &job), "the account cannot be read: deny");
    assert!(access::readable(&Links::new(&db, &c), &c["entities"]["Job"], &ana, vec![job]).is_empty());
}

/// A list reads what its rules follow a link to a link at a time, many
/// records per query: never one query per row.
#[test]
fn a_list_reads_linked_records_in_batches() {
    let (db, c) = crate::test_support::open(APP);
    let root = crate::test_support::root();
    let call = |path: &str, body: Value| keelson_core::handle(&db, &c, &root, "POST", &format!("/api/v1/records/{}", path), &body.to_string()).unwrap().1;
    users::ensure(&db).unwrap();
    for n in ["ana", "cid"] {
        users::create(&db, n, "a long password 1", Scope::Use).unwrap();
    }
    let ana = call("Person", json!({"name": "Ana", "login": "ana"}));
    let cid = call("Person", json!({"name": "Cid", "login": "cid"}));
    let mut accounts = vec![];
    for i in 0..30 {
        let owner = if i % 3 == 0 { &ana } else { &cid };
        accounts.push(call("Account", json!({"name": format!("A{}", i), "code": format!("C{}", i), "owner": id(owner)})));
    }
    for i in 0..300 {
        call("Job", json!({"account": id(&accounts[i % 30]), "title": format!("job {}", i)}));
    }
    let rows: Vec<Value> = {
        let mut st = db.prepare("SELECT id, version, created_at, updated_at, data FROM \"Job\"").unwrap();
        st.query_map(params![], |r| Ok(keelson_core::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))).unwrap().flatten().collect()
    };
    let before = db.reads().queries;
    let links = Links::new(&db, &c);
    let seen = access::readable(&links, &c["entities"]["Job"], &crate::test_support::who("ana", &["manager"]), rows);
    let queries = db.reads().queries - before;
    assert_eq!(seen.len(), 100);
    // one for the 30 accounts, one for the people they point at
    assert_eq!(queries, 2, "reading 300 jobs' links took {} queries", queries);
}
