//! The built-in UI as an installable app (pwa.rs): manifest, icons and
//! service worker, served without sign-in and carrying no business data.
use crate::documents_tests::workspace;
use keelson_core::http::Request;
use serde_json::Value;

const APP: &str = r##"
keelson: 1
app: { name: shop, title: Corner Shop, theme_color: "#123456" }
assets:
  logo: { kind: image, title: Company logo }
entities:
  Item:
    fields:
      name: { type: text, required: true }
"##;

fn header<'a>(r: &'a keelson_core::http::Response, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// A request with no sign-in at all, as a browser installing the app sends it.
fn anon(t: &mut crate::documents_tests::T, path: &str) -> keelson_core::http::Response {
    let headers = vec![("Host".to_string(), "localhost".to_string())];
    t.s.handle(&Request { method: "GET".into(), path: path.into(), query: String::new(), body: vec![], headers, peer_loopback: true, peer_ip: Some("127.0.0.1".into()) })
}

fn png(w: u32, h: u32) -> Vec<u8> {
    // a real, tiny PNG header is all the icon check reads; the asset check sniffs the signature
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend(w.to_be_bytes());
    b.extend(h.to_be_bytes());
    b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b
}

#[test]
fn the_manifest_and_service_worker_are_public_and_say_nothing_else() {
    let mut t = workspace(APP);
    let r = anon(&mut t, "/manifest.webmanifest");
    assert_eq!(r.status, 200);
    assert_eq!(r.content_type, "application/manifest+json");
    let m: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(m["name"], "Corner Shop");
    assert_eq!(m["short_name"], "shop");
    assert_eq!(m["start_url"], "/");
    assert_eq!(m["display"], "standalone");
    assert_eq!(m["launch_handler"]["client_mode"], "focus-existing");
    assert_eq!(m["theme_color"], "#123456");
    let srcs: Vec<&str> = m["icons"].as_array().unwrap().iter().map(|i| i["src"].as_str().unwrap()).collect();
    assert!(!srcs.contains(&"/app-icon.png"), "no logo uploaded yet: {:?}", srcs);
    for s in srcs {
        let path = s.split('?').next().unwrap();
        let i = anon(&mut t, path);
        assert_eq!((i.status, i.content_type.as_str()), (200, "image/png"), "{}", s);
    }
    let sw = anon(&mut t, "/sw.js");
    assert_eq!(sw.status, 200);
    assert!(sw.content_type.starts_with("text/javascript"));
    assert_eq!(header(&sw, "Service-Worker-Allowed"), Some("/"));
    assert_eq!(header(&sw, "Cache-Control"), Some("no-store"), "a new version is picked up at once");
    let js = String::from_utf8(sw.body).unwrap();
    assert!(js.contains("NETWORK_ONLY") && js.contains("'/api/'") && js.contains("'/mcp'") && js.contains("'/oauth/'"));
    // the HTTP cache must revalidate the page, and data still needs sign-in
    let page = anon(&mut t, "/");
    assert_eq!(header(&page, "Cache-Control"), Some("no-cache"));
    let html = String::from_utf8(page.body).unwrap();
    assert!(html.contains(r#"<link rel="manifest" href="/manifest.webmanifest" crossorigin="use-credentials">"#), "the manifest request carries the gate's sign-in cookies");
    assert!(html.contains("window.launchQueue.setConsumer("), "the page handles app launches");
    assert_eq!(anon(&mut t, "/api/v1/records/Item").status, 401);
    assert_eq!(anon(&mut t, "/app-icon.png").status, 404);
}

#[test]
fn a_notification_badge_is_public_see_through_and_used_by_the_service_worker() {
    let mut t = workspace(APP);
    let b = anon(&mut t, "/assets/badge.png");
    assert_eq!((b.status, b.content_type.as_str()), (200, "image/png"));
    let (w, h) = keelson_core::pwa::png_size(&b.body).unwrap();
    assert!(w == h && (72..=192).contains(&w), "a square badge of a usual size: {}x{}", w, h);
    assert_eq!(b.body[25], 6, "RGBA: Android draws a badge from its transparency only");
    let js = String::from_utf8(anon(&mut t, "/sw.js").body).unwrap();
    assert!(js.contains("badge: '/assets/badge.png'"), "the push handler uses the see-through badge");
    assert!(!js.contains("badge: '/assets/icon.png"), "a solid tile as badge shows as a white square");
    assert!(js.contains("caches.match('/manifest.webmanifest')"), "the picture follows the app's own icon");
}

#[test]
fn a_square_png_logo_becomes_the_app_icon_and_a_wide_one_does_not() {
    let mut t = workspace(APP);
    let admin = t.admin.clone();
    let (c, r) = t.upload_asset(&admin, "logo", png(600, 200));
    assert_eq!(c, 201, "{}", r);
    let m: Value = serde_json::from_slice(&anon(&mut t, "/manifest.webmanifest").body).unwrap();
    assert_ne!(m["icons"][0]["src"], "/app-icon.png", "a wide letterhead logo is no app icon");
    assert_eq!(anon(&mut t, "/app-icon.png").status, 404);
    let (c, r) = t.upload_asset(&admin, "logo", png(256, 256));
    assert_eq!(c, 201, "{}", r);
    let m: Value = serde_json::from_slice(&anon(&mut t, "/manifest.webmanifest").body).unwrap();
    assert_eq!(m["icons"][0]["src"], "/app-icon.png");
    assert_eq!(m["icons"][0]["sizes"], "256x256", "its real size");
    let i = anon(&mut t, "/app-icon.png");
    assert_eq!((i.status, i.content_type.as_str()), (200, "image/png"));
}

#[test]
fn theme_color_is_checked() {
    let e = keelson_core::changes::parse_and_check(&APP.replace("\"#123456\"", "blue")).err().unwrap_or_default().join("\n");
    assert!(e.contains("app.theme_color"), "{}", e);
}
