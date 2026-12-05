//! The asset library end to end through the HTTP core, on a real SQLite
//! database and a real `files/` folder.
use crate::documents_tests::{png, workspace, SAMPLE, T};
use serde_json::{json, Value};

#[test]
fn upload_replace_restore_and_history() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    let (c, v) = t.upload_asset(&admin, "logo", png("one"));
    assert_eq!(c, 201, "{}", v);
    assert_eq!(v["version"], json!(1));
    assert_eq!(v["mime"], json!("image/png"));
    assert_eq!(t.upload_asset(&admin, "logo", png("two")).1["version"], json!(2));
    // the current version, and an older one by number
    let r = t.call(&admin, "GET", "/api/v1/assets/logo", vec![], &[]);
    assert_eq!((r.status, r.body.clone()), (200, png("two")));
    assert_eq!(r.content_type, "image/png");
    assert_eq!(T::header(&r, "X-Content-Type-Options"), "nosniff");
    assert_eq!(T::header(&r, "Content-Security-Policy"), "sandbox");
    assert_eq!(T::header(&r, "Cache-Control"), "private, no-store");
    assert!(T::header(&r, "Content-Disposition").starts_with("attachment; filename=\"logo-v2.png\""));
    assert_eq!(t.call(&admin, "GET", "/api/v1/assets/logo?v=1", vec![], &[]).body, png("one"));
    assert_eq!(t.call(&admin, "GET", "/api/v1/assets/logo?v=7", vec![], &[]).status, 404);
    // restore version 1: it is current again, and nothing is deleted
    let (c, r) = t.json(&admin, "POST", "/api/v1/assets/logo/restore", json!({"version": 1}));
    assert_eq!(c, 200, "{}", r);
    assert_eq!(t.call(&admin, "GET", "/api/v1/assets/logo", vec![], &[]).body, png("one"));
    let (_, list) = t.json(&admin, "GET", "/api/v1/assets", Value::Null);
    let logo = list["items"].as_array().unwrap().iter().find(|a| a["name"] == "logo").unwrap().clone();
    assert_eq!(logo["current_version"], json!(1));
    assert_eq!(logo["versions"].as_array().unwrap().len(), 2);
    assert_eq!(logo["missing"], json!(false));
    assert_eq!(logo["used_by"], json!(["Quotation.quotation"]));
    let stamp = list["items"].as_array().unwrap().iter().find(|a| a["name"] == "stamp").unwrap().clone();
    assert_eq!((stamp["missing"].clone(), stamp["use"].clone()), (json!(true), json!("documents")));
    // a replacement after a restore is a new version again
    assert_eq!(t.upload_asset(&admin, "logo", png("three")).1["version"], json!(3));
    // every change is in the audit log
    let (_, audit) = t.json(&admin, "GET", "/api/v1/audit?q=_asset", Value::Null);
    let actions: Vec<String> = audit["items"].as_array().unwrap().iter().map(|a| a["action"].as_str().unwrap().to_string()).collect();
    assert!(actions.iter().any(|a| a.starts_with("restore version 1")) && actions.iter().filter(|a| a.starts_with("upload version")).count() == 3, "{:?}", actions);
}

#[test]
fn only_real_images_are_accepted() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    for bad in [b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>".to_vec(), b"<html><body>hi</body></html>".to_vec(), b"%PDF-1.7".to_vec()] {
        let (c, e) = t.upload_asset(&admin, "logo", bad);
        assert_eq!(c, 422, "{}", e);
        assert_eq!(e["error"]["code"], json!("file_type_not_allowed"));
    }
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
    assert_eq!(t.upload_asset(&admin, "logo", jpeg).1["mime"], json!("image/jpeg"));
    let mut webp = b"RIFF\x10\0\0\0WEBPVP8 ".to_vec();
    webp.extend_from_slice(&[0; 8]);
    assert_eq!(t.upload_asset(&admin, "logo", webp).1["mime"], json!("image/webp"));
    // too large, empty, and a name the contract does not declare
    let mut big = png("x");
    big.resize(keelson_core::assets::MAX_BYTES + 1, 0);
    assert_eq!(t.upload_asset(&admin, "logo", big).0, 413);
    assert_eq!(t.upload_asset(&admin, "logo", vec![]).0, 400);
    assert_eq!(t.upload_asset(&admin, "letterhead", png("x")).0, 404);
}

#[test]
fn only_an_admin_changes_assets() {
    let mut t = workspace(SAMPLE);
    let (admin, builder, sales) = (t.admin.clone(), t.builder.clone(), t.sales.clone());
    assert_eq!(t.upload_asset(&builder, "logo", png("b")).0, 403);
    assert_eq!(t.upload_asset(&sales, "logo", png("s")).0, 403);
    t.upload_asset(&admin, "logo", png("a"));
    t.upload_asset(&admin, "logo", png("b"));
    assert_eq!(t.json(&builder, "POST", "/api/v1/assets/logo/restore", json!({"version": 1})).0, 403);
    // anyone signed in may list them and download one that is not documents-only
    assert_eq!(t.json(&builder, "GET", "/api/v1/assets", Value::Null).0, 200);
    assert_eq!(t.call(&sales, "GET", "/api/v1/assets/logo", vec![], &[]).status, 200);
    // through MCP: list only
    let (_, tools) = t.json(&builder, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let names: Vec<String> = tools["result"]["tools"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect();
    assert!(names.contains(&"list_assets".to_string()) && !names.iter().any(|n| (n.contains("asset") && n != "list_assets") || n.contains("restore")), "{:?}", names);
    let (_, out) = t.json(&builder, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "list_assets", "arguments": {}}}));
    assert_eq!(out["result"]["isError"], json!(false));
}

#[test]
fn a_documents_only_asset_cannot_be_downloaded() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    assert_eq!(t.upload_asset(&admin, "stamp", png("stamp")).0, 201);
    for p in ["/api/v1/assets/stamp", "/api/v1/assets/stamp?v=1"] {
        let r = t.call(&admin, "GET", p, vec![], &[]);
        assert_eq!(r.status, 403, "{}", p);
        assert!(!r.body.starts_with(b"\x89PNG"), "no bytes");
    }
    // ...but an issued document shows it
    t.upload_asset(&admin, "logo", png("logo"));
    let (_, co) = t.json(&admin, "POST", "/api/v1/records/Company", json!({"name": "A"}));
    let (_, cu) = t.json(&admin, "POST", "/api/v1/records/Customer", json!({"name": "B"}));
    let (_, q) = t.json(&admin, "POST", "/api/v1/records/Quotation", json!({"company": co["id"], "customer": cu["id"]}));
    let id = q["id"].as_str().unwrap().to_string();
    assert_eq!(t.json(&admin, "PATCH", &format!("/api/v1/records/Quotation/{}", id), json!({"status": "Issued"})).0, 200);
    let r = t.call(&admin, "GET", &format!("/api/v1/documents/Quotation/{}/quotation", id), vec![], &[]);
    let html = String::from_utf8_lossy(&r.body);
    assert!(html.contains(&keelson_core::assets::data_url("image/png", &png("stamp"))));
}

#[test]
fn a_write_prefetches_only_the_assets_its_documents_may_embed() {
    // a font that is declared but no layout names is never fetched ahead
    let yaml = SAMPLE.replacen("assets:\n", "assets:\n  cjk: { kind: font, use: documents }\n", 1);
    let mut t = workspace(&yaml);
    let admin = t.admin.clone();
    assert_eq!(t.upload_asset(&admin, "logo", png("logo")).0, 201);
    assert_eq!(t.upload_asset(&admin, "stamp", png("stamp")).0, 201);
    let (c, f) = t.upload_asset(&admin, "cjk", include_bytes!("../tests-fixtures/test-cjk.ttf").to_vec());
    assert_eq!(c, 201, "{}", f);
    let id_of = |t: &T, n: &str| keelson_core::assets::version(&t.s.app.db, n, None).unwrap().file_id;
    let (logo, stamp, cjk) = (id_of(&t, "logo"), id_of(&t, "stamp"), id_of(&t, "cjk"));
    let ids = |t: &T, path: &str| keelson_core::documents::prefetch_file_ids(&t.s.app.db, &t.s.app.contract, path);
    // a quotation's write may issue the quotation: its logo and stamp
    let q = ids(&t, "/api/v1/records/Quotation/abc");
    assert!(q.contains(&logo) && q.contains(&stamp) && !q.contains(&cjk), "{:?}", q);
    // a company keeps no document: nothing
    assert!(ids(&t, "/api/v1/records/Company").is_empty());
    // a batch may move anything: every kept document's assets, still not the unused font
    let b = ids(&t, "/api/v1/batch");
    assert_eq!(b.len(), 2, "{:?}", b);
    assert!(!b.contains(&cjk));
}
