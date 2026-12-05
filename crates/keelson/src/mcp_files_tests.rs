//! MCP `upload_file` and `read_file` end to end through the HTTP core, on a
//! real SQLite database and a real `files/` folder: the same upload, the same
//! pending rule and the same read check as `POST /api/v1/files` and
//! `GET /api/v1/files/{id}`.
use crate::documents_tests::{png, workspace, T};
use keelson_core::assets::base64;
use serde_json::{json, Value};

const CARDS: &str = r#"
keelson: 1
app: { name: cards, title: Cards }
roles:
  sales:   { title: Sales }
  manager: { title: Sales manager, inherits: [sales] }
entities:
  Contact:
    fields:
      name: { type: text, required: true }
      owner: { type: text }
      card: { type: file, accept: [image/*], max_mb: 1 }
      papers: { type: file, multiple: true }
      scan: { type: file, read: [manager], write: [manager] }
    access:
      - { roles: [sales], allow: [all], where: "owner == user.name" }
      - { roles: [manager], allow: [all] }
"#;

/// One MCP tool call over `POST /mcp`: (isError, content).
fn tool(t: &mut T, key: &str, name: &str, args: Value) -> (bool, Vec<Value>) {
    let (c, r) = t.json(key, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}));
    assert_eq!(c, 200, "{r}");
    (r["result"]["isError"] == json!(true), r["result"]["content"].as_array().cloned().unwrap_or_default())
}

/// The JSON a tool answered in its first text block.
fn ok_json(t: &mut T, key: &str, name: &str, args: Value) -> Value {
    let (err, content) = tool(t, key, name, args);
    assert!(!err, "{name}: {content:?}");
    serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap()
}

/// The `{code, message, field}` of a refused call.
fn refused(t: &mut T, key: &str, name: &str, args: Value) -> Value {
    let (err, content) = tool(t, key, name, args);
    assert!(err, "{name} should be refused: {content:?}");
    serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap_or_else(|_| json!({"text": content[0]["text"]}))
}

fn upload(t: &mut T, key: &str, name: &str, mime: &str, bytes: &[u8]) -> String {
    let v = ok_json(t, key, "upload_file", json!({"name": name, "mime": mime, "content_base64": base64(bytes)}));
    v["id"].as_str().unwrap().to_string()
}

/// A refusal of `read_file` must be exactly what an id that never existed gets.
fn same_as_missing(t: &mut T, key: &str, id: &str) {
    let got = refused(t, key, "read_file", json!({"id": id}));
    let ghost = "0123456789abcdef0123456789abcdef";
    let mut missing = refused(t, key, "read_file", json!({"id": ghost}));
    missing["message"] = json!(missing["message"].as_str().unwrap().replace(ghost, id));
    assert_eq!(got, missing);
    assert_eq!(got["code"], json!("not_found"));
}

#[test]
fn upload_over_mcp_then_attach_and_read() {
    let mut t = workspace(CARDS);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let bytes = png("name card of Aminah");
    let up = ok_json(&mut t, &sales, "upload_file", json!({"name": "aminah card.png", "mime": "image/png", "content_base64": base64(&bytes)}));
    // the same answer as POST /api/v1/files
    let rest = t.call(&sales, "POST", "/api/v1/files", bytes.clone(), &[("X-Filename", "aminah%20card.png"), ("Content-Type", "image/png")]);
    let rest: Value = serde_json::from_slice(&rest.body).unwrap();
    for k in ["name", "mime", "size", "sha256"] {
        assert_eq!(up[k], rest[k], "{k}");
    }
    let id = up["id"].as_str().unwrap().to_string();
    assert_eq!(t.call(&sales, "GET", &format!("/api/v1/files/{id}"), vec![], &[]).body, bytes, "the uploader can download a pending file");
    // attach it with update_record, as the person who uploaded it
    let c = ok_json(&mut t, &sales, "create_record", json!({"entity": "Contact", "data": {"name": "Aminah", "owner": "sales"}}));
    let rid = c["id"].as_str().unwrap().to_string();
    let u = ok_json(&mut t, &sales, "update_record", json!({"entity": "Contact", "id": rid, "data": {"card": id}}));
    assert_eq!(u["card"], json!({"id": id, "name": "aminah card.png", "mime": "image/png", "size": bytes.len()}));
    // a reader of the record downloads it, over REST and MCP
    let r = t.call(&manager, "GET", &format!("/api/v1/files/{id}"), vec![], &[]);
    assert_eq!((r.status, r.body), (200, bytes.clone()));
    let (err, content) = tool(&mut t, &manager, "read_file", json!({"id": id}));
    assert!(!err, "{content:?}");
    let meta: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(meta, u["card"]);
    assert_eq!(content[1], json!({"type": "image", "data": base64(&bytes), "mimeType": "image/png"}));
    // a list of ids for a field that holds several
    let a = upload(&mut t, &sales, "a.pdf", "application/pdf", b"%PDF-1.7 a");
    let b = upload(&mut t, &sales, "b.pdf", "application/pdf", b"%PDF-1.7 b");
    let u = ok_json(&mut t, &sales, "update_record", json!({"entity": "Contact", "id": rid, "data": {"papers": [a, b]}}));
    assert_eq!(u["papers"].as_array().unwrap().len(), 2);
    // the upload is in the audit log, done through MCP
    let admin = t.admin.clone();
    let (_, audit) = t.json(&admin, "GET", "/api/v1/audit?q=_file", Value::Null);
    let entry = audit["items"].as_array().unwrap().iter().find(|e| e["id"] == json!(id)).cloned().unwrap_or_else(|| panic!("{audit}"));
    assert_eq!((entry["action"].clone(), entry["surface"].clone(), entry["actor"].clone()), (json!("upload aminah card.png"), json!("mcp"), json!("sales")), "{entry}");
    // once the field lets go of it (cleared), nobody reads it any more, the uploader included
    ok_json(&mut t, &sales, "update_record", json!({"entity": "Contact", "id": rid, "data": {"card": null}}));
    for who in [&sales, &manager] {
        same_as_missing(&mut t, who, &id);
        assert_eq!(t.call(who, "GET", &format!("/api/v1/files/{id}"), vec![], &[]).status, 404);
    }
    // nor once its record is deleted
    ok_json(&mut t, &sales, "delete_record", json!({"entity": "Contact", "id": rid, "confirm": true}));
    same_as_missing(&mut t, &manager, &a);
}

#[test]
fn a_pending_file_is_only_the_uploaders() {
    let mut t = workspace(CARDS);
    let (sales, manager) = (t.sales.clone(), t.manager.clone());
    let id = upload(&mut t, &sales, "card.png", "image/png", &png("x"));
    // someone else cannot read it, and cannot tell it exists
    same_as_missing(&mut t, &manager, &id);
    assert_eq!(t.call(&manager, "GET", &format!("/api/v1/files/{id}"), vec![], &[]).status, 404);
    // nor attach it: the id is unknown to them
    let e = refused(&mut t, &manager, "create_record", json!({"entity": "Contact", "data": {"name": "Borrowed", "owner": "manager", "card": id}}));
    assert_eq!((e["code"].clone(), e["field"].clone()), (json!("invalid_file"), json!("card")), "{e}");
    assert!(e["message"].as_str().unwrap().contains("upload_file"), "{e}");
    // the uploader still can
    let ok = ok_json(&mut t, &sales, "create_record", json!({"entity": "Contact", "data": {"name": "Own", "owner": "sales", "card": id}}));
    assert_eq!(ok["card"]["id"], json!(id));
}

#[test]
fn read_file_needs_the_record_and_the_field() {
    let mut t = workspace(CARDS);
    let (sales, manager, nobody) = (t.sales.clone(), t.manager.clone(), t.nobody.clone());
    let card = upload(&mut t, &manager, "card.png", "image/png", &png("c"));
    let scan = upload(&mut t, &manager, "scan.png", "image/png", &png("s"));
    let other_card = upload(&mut t, &manager, "other.png", "image/png", &png("o"));
    // a contact of the sales person, with a scan only managers may read
    ok_json(&mut t, &manager, "create_record", json!({"entity": "Contact", "data": {"name": "Mine", "owner": "sales", "card": card, "scan": scan}}));
    // a contact of someone else
    ok_json(&mut t, &manager, "create_record", json!({"entity": "Contact", "data": {"name": "Theirs", "owner": "someone", "card": other_card}}));
    // sales reads the card of their own contact
    let (err, content) = tool(&mut t, &sales, "read_file", json!({"id": card}));
    assert!(!err && content[1]["type"] == json!("image"), "{content:?}");
    // not the field they may not read (read: [manager])
    same_as_missing(&mut t, &sales, &scan);
    assert_eq!(t.call(&sales, "GET", &format!("/api/v1/files/{scan}"), vec![], &[]).status, 404);
    // not a file of a record they may not read
    same_as_missing(&mut t, &sales, &other_card);
    assert_eq!(t.call(&sales, "GET", &format!("/api/v1/files/{other_card}"), vec![], &[]).status, 404);
    // someone with no role reads none of them
    for id in [&card, &scan, &other_card] {
        same_as_missing(&mut t, &nobody, id);
    }
    // the manager reads all three
    for id in [&card, &scan, &other_card] {
        assert!(!tool(&mut t, &manager, "read_file", json!({"id": id})).0);
    }
    // a field one may not write cannot be filled with an upload either
    let s2 = upload(&mut t, &sales, "scan2.png", "image/png", &png("s2"));
    let e = refused(&mut t, &sales, "create_record", json!({"entity": "Contact", "data": {"name": "Try", "owner": "sales", "scan": s2}}));
    assert_ne!(e["code"], json!(null), "{e}");
}

#[test]
fn bad_uploads_and_attachments_are_refused() {
    let mut t = workspace(CARDS);
    let sales = t.sales.clone();
    // not base64
    for bad in ["not base64!", "QUJD$", "A", "QQ==QQ==", "QQ==="] {
        let e = refused(&mut t, &sales, "upload_file", json!({"name": "x.png", "content_base64": bad}));
        assert_eq!((e["code"].clone(), e["field"].clone()), (json!("invalid_base64"), json!("content_base64")), "{bad}: {e}");
    }
    // empty, and no name
    assert_eq!(refused(&mut t, &sales, "upload_file", json!({"name": "x.png", "content_base64": ""}))["code"], json!("empty_file"));
    assert_eq!(refused(&mut t, &sales, "upload_file", json!({"name": " ", "content_base64": "QUJD"}))["code"], json!("required"));
    assert_eq!(refused(&mut t, &sales, "upload_file", json!({"name": "x", "content_base64": "QUJD", "folder": "/etc"}))["text"], json!("unknown argument `folder`"));
    assert_eq!(refused(&mut t, &sales, "read_file", json!({}))["code"], json!("required"));
    assert_eq!(refused(&mut t, &sales, "read_file", json!({"id": "abc", "path": "/etc/passwd"}))["text"], json!("unknown argument `path`"));
    // line breaks and a data URL are fine
    let v = ok_json(&mut t, &sales, "upload_file", json!({"name": "abc.txt", "mime": "text/plain", "content_base64": "QUJD\nREVG"}));
    assert_eq!(v["size"], json!(6));
    let v = ok_json(&mut t, &sales, "upload_file", json!({"name": "abc.png", "content_base64": format!("data:image/png;base64,{}", base64(&png("d")))}));
    assert_eq!(v["size"], json!(png("d").len()));
    // over the server's upload cap (KEELSON_MAX_UPLOAD_MB), before and after decoding
    keelson_core::files::set_upload_max(1000);
    let e = refused(&mut t, &sales, "upload_file", json!({"name": "big.bin", "content_base64": base64(&[7u8; 1500])}));
    assert_eq!((e["code"].clone(), e["field"].clone()), (json!("too_large"), json!("content_base64")), "{e}");
    assert!(e["message"].as_str().unwrap().contains("KEELSON_MAX_UPLOAD_MB"), "{e}");
    assert_eq!(refused(&mut t, &sales, "upload_file", json!({"name": "edge.bin", "content_base64": base64(&[7u8; 1001])}))["code"], json!("too_large"));
    assert!(!tool(&mut t, &sales, "upload_file", json!({"name": "fits.bin", "content_base64": base64(&[7u8; 1000])})).0);
    keelson_core::files::set_upload_max(keelson_core::files::DEFAULT_UPLOAD_MAX);
    // the field's own limits are checked when the file is attached
    let text = upload(&mut t, &sales, "notes.txt", "text/plain", b"hello");
    let e = refused(&mut t, &sales, "create_record", json!({"entity": "Contact", "data": {"name": "A", "owner": "sales", "card": text}}));
    assert_eq!((e["code"].clone(), e["field"].clone()), (json!("file_type_not_allowed"), json!("card")), "{e}");
    let mut big = png("big");
    big.resize(1024 * 1024 + 1, 0);
    let big = upload(&mut t, &sales, "big.png", "image/png", &big);
    let e = refused(&mut t, &sales, "create_record", json!({"entity": "Contact", "data": {"name": "B", "owner": "sales", "card": big}}));
    assert_eq!((e["code"].clone(), e["field"].clone()), (json!("file_too_large"), json!("card")), "{e}");
}

#[test]
fn read_file_returns_images_text_bytes_or_only_the_description() {
    let mut t = workspace(CARDS);
    let sales = t.sales.clone();
    let gif = b"GIF89a\x01\x00\x01\x00tiny".to_vec();
    let ids = [
        upload(&mut t, &sales, "logo.gif", "image/gif", &gif),
        upload(&mut t, &sales, "notes.csv", "text/csv", b"name,phone\nAminah,012"),
        upload(&mut t, &sales, "quote.pdf", "application/pdf", b"%PDF-1.7 \xff\x00"),
        // says it is an image, but is not one: never sent as an image
        upload(&mut t, &sales, "fake.png", "image/png", b"<svg onload=alert(1)>"),
        upload(&mut t, &sales, "big.bin", "application/octet-stream", &vec![1u8; keelson_core::mcp::READ_FILE_MAX + 1]),
    ];
    let c = ok_json(&mut t, &sales, "create_record", json!({"entity": "Contact", "data": {"name": "Files", "owner": "sales", "papers": ids}}));
    assert_eq!(c["papers"].as_array().unwrap().len(), 5);
    let read = |t: &mut T, id: &str| {
        let (err, content) = tool(t, &sales, "read_file", json!({"id": id}));
        assert!(!err, "{content:?}");
        content
    };
    assert_eq!(read(&mut t, &ids[0])[1], json!({"type": "image", "data": base64(&gif), "mimeType": "image/gif"}));
    assert_eq!(read(&mut t, &ids[1])[1], json!({"type": "resource", "resource": {"uri": format!("keelson://files/{}", ids[1]), "mimeType": "text/csv", "text": "name,phone\nAminah,012"}}));
    let pdf = read(&mut t, &ids[2]);
    assert_eq!(pdf[1]["resource"]["blob"], json!(base64(b"%PDF-1.7 \xff\x00")));
    assert_eq!(pdf[1]["resource"]["mimeType"], json!("application/pdf"));
    let fake = read(&mut t, &ids[3]);
    assert_eq!(fake[1]["type"], json!("resource"), "{fake:?}");
    assert!(fake[1]["resource"]["blob"].is_string());
    // over the cap: the description and where to download it, nothing more
    let big = read(&mut t, &ids[4]);
    assert_eq!(big.len(), 1, "{big:?}");
    let meta: Value = serde_json::from_str(big[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(meta["size"], json!(keelson_core::mcp::READ_FILE_MAX + 1));
    assert!(meta["note"].as_str().unwrap().contains(&format!("GET /api/v1/files/{}", ids[4])), "{meta}");
}

#[test]
fn both_tools_are_there_for_anyone_signed_in() {
    let mut t = workspace(CARDS);
    let nobody = t.nobody.clone();
    let (_, list) = t.json(&nobody, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let find = |n: &str| tools.iter().find(|x| x["name"] == json!(n)).cloned().unwrap_or_else(|| panic!("no {n}"));
    assert_eq!(find("upload_file")["annotations"]["readOnlyHint"], json!(false));
    assert_eq!(find("read_file")["annotations"]["readOnlyHint"], json!(true));
    for d in [find("upload_file")["description"].clone(), find("read_file")["description"].clone()] {
        let d = d.as_str().unwrap().to_lowercase();
        assert!(!["claude", "chatgpt", "openai", "gemini"].iter().any(|v| d.contains(v)), "{d}");
    }
}

#[test]
fn without_file_storage_both_tools_say_so() {
    let mut app = keelson_core::App { db: crate::backends::open(":memory:").unwrap(), contract: Value::Null, contract_path: String::new(), throttle: keelson_core::users::Throttle::default(), files: None };
    let who = crate::test_support::root();
    for (name, args) in [("upload_file", json!({"name": "a.txt", "content_base64": "QUJD"})), ("read_file", json!({"id": "0123456789abcdef"}))] {
        let r = keelson_core::mcp::handle(&mut app, &who, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
        assert_eq!(r["result"]["isError"], json!(true), "{r}");
        let e: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(e["code"], json!("files_not_configured"), "{name}");
    }
}

#[test]
fn bytes_still_being_fetched_make_the_host_run_read_file_again() {
    use std::rc::Rc;
    let pending: Rc<std::cell::RefCell<std::collections::HashSet<String>>> = Default::default();
    let p2 = pending.clone();
    let mut t = crate::documents_tests::workspace_with(CARDS, move |d| Rc::new(crate::documents_tests::Fetching { inner: crate::filestore::LocalDir { dir: d.join("files") }, pending: p2 }));
    let sales = t.sales.clone();
    let id = upload(&mut t, &sales, "card.png", "image/png", &png("c"));
    pending.borrow_mut().insert(id.clone());
    let _ = keelson_core::files::take_fetch_refused();
    let e = refused(&mut t, &sales, "read_file", json!({"id": id}));
    assert_eq!(e["code"], json!("fetch_needed"), "{e}");
    assert!(keelson_core::files::take_fetch_refused(), "the host is told to fetch and run it again");
    // not for a file the caller may not read: that is refused before any bytes are asked for
    let manager = t.manager.clone();
    same_as_missing(&mut t, &manager, &id);
    assert!(!keelson_core::files::take_fetch_refused());
    // fetched: the same call answers
    pending.borrow_mut().clear();
    let (err, content) = tool(&mut t, &sales, "read_file", json!({"id": id}));
    assert!(!err && content[1]["type"] == json!("image"), "{content:?}");
}
