//! A file field with `reuse: true` takes a file already attached to another
//! record, when the writer may read it now. It is linked, not copied or moved:
//! the owner keeps it, taking it out of the field removes only the link, and
//! whoever may read the field may read the file through the link. Every other
//! borrowed id is refused exactly like an id that never existed.
use crate::documents_tests::{workspace, T};
use keelson_core::assets::base64;
use serde_json::{json, Value};

const PAPERS: &str = r#"
keelson: 1
app: { name: papers, title: Papers }
roles:
  sales:   { title: Sales }
  manager: { title: Sales manager, inherits: [sales] }
entities:
  Doc:
    label: "{title}"
    file_kind: kind
    fields:
      title: { type: text, required: true }
      kind: { type: enum, values: [RFP, PO, OTHER] }
      owner: { type: text }
      file: { type: file }
      secret: { type: file, read: [manager], write: [manager] }
    access:
      - { roles: [sales], allow: [all], where: "owner == user.name" }
      - { roles: [manager], allow: [all] }
  Email:
    fields:
      subject: { type: text, required: true }
      owner: { type: text }
      attach: { type: file, multiple: true, reuse: true, accept: [pdf], max_mb: 1 }
      plain: { type: file, multiple: true }
    access:
      - { roles: [sales], allow: [all], where: "owner == user.name" }
      - { roles: [manager], allow: [all] }
"#;

const GHOST: &str = "0123456789abcdef0123456789abcdef";

fn tool(t: &mut T, key: &str, name: &str, args: Value) -> (bool, Value) {
    let (c, r) = t.json(key, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}));
    assert_eq!(c, 200, "{r}");
    let text = r["result"]["content"][0]["text"].as_str().unwrap_or("").to_string();
    (r["result"]["isError"] == json!(true), serde_json::from_str(&text).unwrap_or(json!({"text": text})))
}

fn ok(t: &mut T, key: &str, name: &str, args: Value) -> Value {
    let (err, v) = tool(t, key, name, args);
    assert!(!err, "{name}: {v}");
    v
}

fn upload(t: &mut T, key: &str, name: &str, bytes: &[u8]) -> String {
    let mime = if name.ends_with(".pdf") { "application/pdf" } else { "image/png" };
    ok(t, key, "upload_file", json!({"name": name, "mime": mime, "content_base64": base64(bytes)}))["id"].as_str().unwrap().to_string()
}

/// A doc owned by `owner` with `file` in its `file` field (made by the manager, who may write any).
fn doc(t: &mut T, owner: &str, field: &str, bytes: &[u8]) -> (String, String) {
    let manager = t.manager.clone();
    let fid = upload(t, &manager, "proposal.pdf", bytes);
    let d = ok(t, &manager, "create_record", json!({"entity": "Doc", "data": {"title": "Proposal", "owner": owner, field: fid}}));
    (d["id"].as_str().unwrap().to_string(), fid)
}

fn email(t: &mut T, key: &str, owner: &str, data: Value) -> (bool, Value) {
    let mut d = json!({"subject": "Hello", "owner": owner});
    d.as_object_mut().unwrap().extend(data.as_object().unwrap().clone());
    tool(t, key, "create_record", json!({"entity": "Email", "data": d}))
}

/// Refused exactly as the same write naming an id that never existed.
fn refused_as_unknown(t: &mut T, key: &str, field: &str, id: &str) {
    let (err, got) = email(t, key, "sales", json!({field: [id]}));
    assert!(err, "linking {id} into {field} should be refused: {got}");
    let (_, mut ghost) = email(t, key, "sales", json!({field: [GHOST]}));
    ghost["message"] = json!(ghost["message"].as_str().unwrap().replace(GHOST, id));
    assert_eq!(got, ghost);
    assert_eq!(got["code"], json!("invalid_file"));
}

fn download(t: &mut T, key: &str, id: &str) -> (u16, Vec<u8>) {
    let r = t.call(key, "GET", &format!("/api/v1/files/{id}"), vec![], &[]);
    (r.status, r.body)
}

#[test]
fn a_readable_file_is_linked_not_moved_and_unlinking_leaves_the_owner_alone() {
    let mut t = workspace(PAPERS);
    let sales = t.sales.clone();
    let (did, fid) = doc(&mut t, "sales", "file", b"%PDF proposal");
    let (err, e) = email(&mut t, &sales, "sales", json!({"attach": [fid]}));
    assert!(!err, "{e}");
    let eid = e["id"].as_str().unwrap().to_string();
    assert_eq!(e["attach"][0]["id"], json!(fid));
    assert_eq!(e["attach"][0]["name"], json!("proposal.pdf"));
    let d = ok(&mut t, &sales, "get_record", json!({"entity": "Doc", "id": did}));
    assert_eq!(d["file"]["id"], json!(fid), "the doc keeps its file");
    // an edit that keeps the link saves without a new check
    ok(&mut t, &sales, "update_record", json!({"entity": "Email", "id": eid, "data": {"subject": "Again"}}));
    // the same file twice in one field is one link
    ok(&mut t, &sales, "update_record", json!({"entity": "Email", "id": eid, "data": {"attach": [fid, fid]}}));
    // taking it out of the email removes the link only
    ok(&mut t, &sales, "update_record", json!({"entity": "Email", "id": eid, "data": {"attach": []}}));
    assert_eq!(download(&mut t, &sales, &fid), (200, b"%PDF proposal".to_vec()));
    let d = ok(&mut t, &sales, "get_record", json!({"entity": "Doc", "id": did}));
    assert_eq!(d["file"]["id"], json!(fid));
    // deleting an email that links it leaves it with its owner too
    let (_, e2) = email(&mut t, &sales, "sales", json!({"attach": [fid]}));
    ok(&mut t, &sales, "delete_record", json!({"entity": "Email", "id": e2["id"], "confirm": true}));
    assert_eq!(download(&mut t, &sales, &fid).0, 200);
    let row = keelson_core::files::row(&t.s.app.db, &fid).unwrap();
    assert_eq!((row.entity.as_deref(), row.record_id.as_deref(), row.detached), (Some("Doc"), Some(did.as_str()), false));
}

#[test]
fn a_reader_of_the_email_reads_a_linked_file_through_it() {
    let mut t = workspace(PAPERS);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let (_, fid) = doc(&mut t, "manager", "file", b"%PDF managers");
    assert_eq!(download(&mut t, &sales, &fid).0, 404, "sales cannot read the manager's doc");
    let (err, e) = email(&mut t, &manager, "sales", json!({"attach": [fid]}));
    assert!(!err, "{e}");
    assert_eq!(download(&mut t, &sales, &fid), (200, b"%PDF managers".to_vec()));
    let read = ok(&mut t, &sales, "read_file", json!({"id": fid}));
    assert_ne!(read["code"], json!("not_found"));
    // unlinked again, it is the manager's alone
    ok(&mut t, &manager, "update_record", json!({"entity": "Email", "id": e["id"], "data": {"attach": []}}));
    assert_eq!(download(&mut t, &sales, &fid).0, 404);
}

#[test]
fn borrowing_what_one_cannot_read_or_where_reuse_is_off_is_refused_as_unknown() {
    let mut t = workspace(PAPERS);
    let (sales, manager, nobody) = (t.sales.clone(), t.manager.clone(), t.nobody.clone());
    // another person's record
    let (_, theirs) = doc(&mut t, "manager", "file", b"%PDF theirs");
    refused_as_unknown(&mut t, &sales, "attach", &theirs);
    // a field hidden from the writer, on their own record
    let (_, hidden) = doc(&mut t, "sales", "secret", b"%PDF secret");
    refused_as_unknown(&mut t, &sales, "attach", &hidden);
    // a field without `reuse`, even for a file the writer may read
    let (_, mine) = doc(&mut t, "sales", "file", b"%PDF mine");
    refused_as_unknown(&mut t, &sales, "plain", &mine);
    // another person's pending upload
    let pending = upload(&mut t, &manager, "draft.pdf", b"%PDF pending");
    refused_as_unknown(&mut t, &sales, "attach", &pending);
    // a file its owner has let go of
    let (did, old) = doc(&mut t, "sales", "file", b"%PDF old");
    let newer = upload(&mut t, &manager, "new.pdf", b"%PDF new");
    ok(&mut t, &manager, "update_record", json!({"entity": "Doc", "id": did, "data": {"file": newer}}));
    refused_as_unknown(&mut t, &sales, "attach", &old);
    let _ = nobody;
}

#[test]
fn a_linked_file_meets_the_fields_own_limits() {
    let mut t = workspace(PAPERS);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let big = vec![b'x'; 1024 * 1024 + 1];
    let (_, large) = doc(&mut t, "sales", "file", &big);
    let (err, r) = email(&mut t, &sales, "sales", json!({"attach": [large]}));
    assert!(err);
    assert_eq!(r["code"], json!("file_too_large"), "{r}");
    let png = upload(&mut t, &manager, "card.png", b"\x89PNG");
    let d = ok(&mut t, &manager, "create_record", json!({"entity": "Doc", "data": {"title": "Card", "owner": "sales", "file": png}}));
    let _ = d;
    let (err, r) = email(&mut t, &sales, "sales", json!({"attach": [png]}));
    assert!(err);
    assert_eq!(r["code"], json!("file_type_not_allowed"), "{r}");
}

#[test]
fn reuse_is_a_contract_option_checked_like_the_others() {
    let bad = PAPERS.replace("reuse: true", "reuse: yes please");
    assert!(keelson_core::changes::parse_and_check(&bad).is_err());
}

fn files(t: &mut T, key: &str, query: &str) -> Value {
    let (c, r) = t.json(key, "GET", &format!("/api/v1/files{query}"), Value::Null);
    assert_eq!(c, 200, "{r}");
    r
}

fn names(r: &Value) -> Vec<String> {
    r["items"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn the_files_page_lists_each_readable_file_once_with_its_record_and_type() {
    let mut t = workspace(PAPERS);
    let (sales, manager, nobody) = (t.sales.clone(), t.manager.clone(), t.nobody.clone());
    let up = |t: &mut T, name: &str, bytes: &[u8]| upload(t, &manager, name, bytes);
    let rfp = up(&mut t, "tender.pdf", b"%PDF rfp");
    let po = up(&mut t, "order.png", b"\x89PNG po");
    let plain = up(&mut t, "notes.pdf", b"%PDF notes");
    let secret = up(&mut t, "cost.pdf", b"%PDF cost");
    let theirs = up(&mut t, "managers.pdf", b"%PDF managers");
    for (title, kind, owner, field, fid) in [("Tender", "RFP", "sales", "file", &rfp), ("Order", "PO", "sales", "file", &po), ("Notes", "", "sales", "file", &plain), ("Costs", "OTHER", "sales", "secret", &secret), ("Theirs", "RFP", "manager", "file", &theirs)] {
        let mut d = json!({"title": title, "owner": owner, field: fid});
        if !kind.is_empty() { d["kind"] = json!(kind); }
        ok(&mut t, &manager, "create_record", json!({"entity": "Doc", "data": d}));
    }
    // a link into an email is not listed again
    let (err, _) = email(&mut t, &sales, "sales", json!({"attach": [rfp]}));
    assert!(!err);
    let r = files(&mut t, &sales, "?sort=name");
    assert_eq!(names(&r), vec!["notes.pdf", "order.png", "tender.pdf"], "own records, readable fields, each file once");
    assert_eq!(r["total"], json!(3));
    let tender = r["items"].as_array().unwrap().iter().find(|i| i["name"] == json!("tender.pdf")).unwrap().clone();
    assert_eq!((tender["kind"].clone(), tender["type"].clone(), tender["entity"].clone(), tender["record_label"].clone(), tender["file_id"].clone()), (json!("RFP"), json!("pdf"), json!("Doc"), json!("Tender"), json!(rfp)));
    assert_eq!(download(&mut t, &sales, &rfp).0, 200);
    // no kind set: the entity's title
    let notes = r["items"].as_array().unwrap().iter().find(|i| i["name"] == json!("notes.pdf")).unwrap().clone();
    assert_eq!(notes["kind"], json!("Doc"));
    // filters, search, sort and the counts for the filters
    assert_eq!(names(&files(&mut t, &sales, "?type=image")), vec!["order.png"]);
    assert_eq!(names(&files(&mut t, &sales, "?kind=RFP")), vec!["tender.pdf"]);
    assert_eq!(names(&files(&mut t, &sales, "?q=TEND")), vec!["tender.pdf"], "the record's name is searched, ignoring case");
    assert_eq!(names(&files(&mut t, &sales, "?sort=-name")), vec!["tender.pdf", "order.png", "notes.pdf"]);
    let p = files(&mut t, &sales, "?sort=name&limit=2");
    assert_eq!((names(&p).len(), p["next_offset"].clone()), (2, json!(2)));
    assert_eq!(names(&files(&mut t, &sales, "?sort=name&limit=2&offset=2")), vec!["tender.pdf"]);
    assert_eq!(r["types"], json!([{"value": "image", "count": 1}, {"value": "pdf", "count": 2}]));
    // the manager sees all five; someone with no role none
    assert_eq!(files(&mut t, &manager, "")["total"], json!(5));
    assert_eq!(files(&mut t, &nobody, "")["total"], json!(0));
    // bad queries say what to send
    for q in ["?sort=colour", "?limit=many", "?folder=x"] {
        let (c, e) = t.json(&sales, "GET", &format!("/api/v1/files{q}"), Value::Null);
        assert_eq!((c, e["error"]["code"].clone()), (400, json!("bad_request")), "{q}: {e}");
    }
}

#[test]
fn a_kind_or_record_name_the_person_may_not_read_is_neither_shown_nor_searched() {
    let c = PAPERS
        .replace("title: { type: text, required: true }", "title: { type: text, required: true, read: [manager] }")
        .replace("kind: { type: enum, values: [RFP, PO, OTHER] }", "kind: { type: enum, values: [RFP, PO, OTHER], read: [manager] }");
    let mut t = workspace(&c);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let fid = upload(&mut t, &manager, "tender.pdf", b"%PDF rfp");
    ok(&mut t, &manager, "create_record", json!({"entity": "Doc", "data": {"title": "Secret tender", "kind": "RFP", "owner": "sales", "file": fid}}));
    let r = files(&mut t, &sales, "");
    assert_eq!(names(&r), vec!["tender.pdf"], "the file field itself is readable");
    let item = &r["items"][0];
    assert_eq!((item["kind"].clone(), item["record_label"].clone()), (json!("Doc"), Value::Null), "{item}");
    assert_eq!(r["kinds"], json!([{"value": "Doc", "count": 1}]));
    for q in ["?q=secret", "?q=rfp", "?kind=RFP"] {
        assert_eq!(files(&mut t, &sales, q)["total"], json!(0), "{q} must not find it through a hidden value");
    }
    // the manager, who may read both, gets them
    let m = files(&mut t, &manager, "?q=secret");
    assert_eq!((m["items"][0]["kind"].clone(), m["items"][0]["record_label"].clone()), (json!("RFP"), json!("Secret tender")));
}

#[test]
fn file_kind_must_name_an_enum_or_text_field() {
    assert!(keelson_core::changes::parse_and_check(&PAPERS.replace("file_kind: kind", "file_kind: nothing")).is_err());
    assert!(keelson_core::changes::parse_and_check(&PAPERS.replace("file_kind: kind", "file_kind: file")).is_err());
}

#[test]
fn merging_a_duplicate_keeps_the_files_it_links_now_linked_from_the_kept_record() {
    let yaml = PAPERS.replace(
        "      plain: { type: file, multiple: true }\n",
        "      plain: { type: file, multiple: true }\n    merge: { roles: [manager], drop: delete }\n",
    );
    let mut t = workspace(&yaml);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    // the manager's doc: sales may read its file only through an email that links it
    let (did, fid) = doc(&mut t, "manager", "file", b"%PDF linked");
    assert_eq!(download(&mut t, &sales, &fid).0, 404);
    let (_, keep) = email(&mut t, &manager, "sales", json!({}));
    let (_, dup) = email(&mut t, &manager, "sales", json!({"attach": [fid]}));
    let (keep, dup) = (keep["id"].as_str().unwrap().to_string(), dup["id"].as_str().unwrap().to_string());
    // a person confirms: a key may only preview
    let person = crate::test_support::who("mo", &["manager"]);
    let (db, c) = (&t.s.app.db, &t.s.app.contract);
    let p = keelson_core::merge::run(db, c, &person, "Email", &keep, &json!({"drop": dup}).to_string()).unwrap().1;
    let token = p["confirm_token"].as_str().unwrap().to_string();
    keelson_core::merge::run(db, c, &person, "Email", &keep, &json!({"drop": dup, "confirm_token": token}).to_string()).unwrap();
    let e = ok(&mut t, &sales, "get_record", json!({"entity": "Email", "id": keep}));
    assert_eq!(e["attach"][0]["id"], json!(fid), "the kept email took the link: {e}");
    assert_eq!(download(&mut t, &sales, &fid), (200, b"%PDF linked".to_vec()));
    // the doc still owns it, and taking it out of the kept email removes only the link
    ok(&mut t, &sales, "update_record", json!({"entity": "Email", "id": keep, "data": {"attach": []}}));
    assert_eq!(download(&mut t, &sales, &fid).0, 404);
    let row = keelson_core::files::row(&t.s.app.db, &fid).unwrap();
    assert_eq!((row.entity.as_deref(), row.record_id.as_deref(), row.detached), (Some("Doc"), Some(did.as_str()), false));
}
