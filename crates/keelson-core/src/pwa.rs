//! The built-in UI as an installable web app (PWA): a manifest, icons and a
//! small service worker. Served without sign-in, and carrying nothing but the
//! app's name, colour and icon.
//!
//! - `GET /manifest.webmanifest`: name and short name from `app.title` /
//!   `app.name`, `start_url: /`, `display: standalone`, `theme_color` from
//!   `app.theme_color` (`"#1f6feb"`, optional) or the UI's accent colour.
//!   The launch handler focuses the open app window for supported links.
//!   Icons: the `logo` asset when it is a square PNG of at least 144 px
//!   (served at `/app-icon.png`, with its real size declared), and always
//!   Keelson's own at 192 and 512 px, plus a maskable one.
//! - `GET /sw.js`: the service worker, scope `/`. It keeps only the app
//!   shell (the page, its icons and the manifest), named by a version made of
//!   the engine's version and a hash of the page, so a new build replaces it.
//!   Root navigations use the kept copy immediately and revalidate in the
//!   background, notifying the page when an update is available. It never answers for `/api/`, `/mcp`, `/oauth/`, documents or
//!   files: business data and sign-in always go to the server. It also shows
//!   Web Push notifications (see push.rs) and opens their link on a click.
//!   A notification's picture is the manifest's first `any` icon (the app's
//!   square logo when it has one, else Keelson's); its badge, the small
//!   status-bar icon, is `/assets/badge.png`: one colour on a see-through
//!   ground, because Android draws a badge from its transparency alone.
use serde_json::{json, Value};

/// The UI's accent colour (ui/index.html `--accent`), used when the contract gives none.
pub const ACCENT: &str = "#2f6fed";
const BACKGROUND: &str = "#f6f7f9";

fn is_hex_colour(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// Contract check for `app.theme_color`.
pub fn check(contract: &Value) -> Vec<String> {
    match contract.get("app").and_then(|a| a.get("theme_color")) {
        None => vec![],
        Some(v) if v.as_str().is_some_and(is_hex_colour) => vec![],
        Some(_) => vec!["app.theme_color: must be a colour written #rrggbb, e.g. \"#1f6feb\" (the installed app's title bar)".to_string()],
    }
}

/// Width and height of a PNG, from its header.
pub fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || &b[..8] != b"\x89PNG\r\n\x1a\n" || &b[12..16] != b"IHDR" {
        return None;
    }
    let n = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    Some((n(16), n(20)))
}

/// Is a logo usable as the installed app's icon? A square PNG of at least 144 px.
pub fn logo_icon_size(b: &[u8]) -> Option<u32> {
    png_size(b).filter(|(w, h)| w == h && *w >= 144).map(|(w, _)| w)
}

/// The web app manifest. `logo`: the size of the logo icon, when there is one.
pub fn manifest(contract: &Value, logo: Option<u32>) -> Value {
    let app = contract.get("app").cloned().unwrap_or(Value::Null);
    let title = app.get("title").and_then(|t| t.as_str()).filter(|t| !t.trim().is_empty()).unwrap_or("Keelson");
    let short = app.get("name").and_then(|t| t.as_str()).filter(|t| !t.trim().is_empty() && t.chars().count() <= 12).map(String::from).unwrap_or_else(|| title.chars().take(12).collect::<String>().trim().to_string());
    let theme = app.get("theme_color").and_then(|c| c.as_str()).filter(|c| is_hex_colour(c)).unwrap_or(ACCENT);
    let mut icons = vec![];
    if let Some(s) = logo {
        icons.push(json!({"src": "/app-icon.png", "sizes": format!("{}x{}", s, s), "type": "image/png", "purpose": "any"}));
    }
    icons.push(json!({"src": "/assets/icon.png?v=2", "sizes": "192x192", "type": "image/png", "purpose": "any"}));
    icons.push(json!({"src": "/assets/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any"}));
    icons.push(json!({"src": "/assets/icon-maskable-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"}));
    let mut m = json!({
        "name": title,
        "short_name": short,
        "id": "/",
        "start_url": "/",
        "scope": "/",
        "display": "standalone",
        "launch_handler": {"client_mode": "focus-existing"},
        "theme_color": theme,
        "background_color": BACKGROUND,
        "icons": icons,
    });
    if let Some(d) = app.get("description").and_then(|d| d.as_str()) {
        m["description"] = json!(d);
    }
    m
}

/// The build of the screen: the engine's version and a short hash of the page
/// (`0.9.0-1a2b3c4d`). The page carries the tag it was served with (`__BUILD__`
/// in ui/index.html, see `page`) and `GET /whoami` gives the running one, so a
/// screen left open finds out that a newer one was deployed.
pub fn build_tag(page: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(page.as_bytes());
    format!("{}-{:02x}{:02x}{:02x}{:02x}", env!("CARGO_PKG_VERSION"), h[0], h[1], h[2], h[3])
}

/// The page as served: its own build tag written in.
pub fn page(page: &str) -> String {
    page.replace("__BUILD__", &build_tag(page))
}

/// The service worker, with its cache named by the build (see `build_tag`).
pub fn service_worker(page: &str) -> String {
    include_str!("../../../ui/sw.js").replace("__VERSION__", &build_tag(page))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_names_the_app_and_checks_its_colour() {
        let c = json!({"app": {"name": "quotes", "title": "Anchor Quotations", "theme_color": "#112233"}});
        let m = manifest(&c, None);
        assert_eq!(m["name"], json!("Anchor Quotations"));
        assert_eq!(m["short_name"], json!("quotes"));
        assert_eq!(m["theme_color"], json!("#112233"));
        assert_eq!(m["display"], json!("standalone"));
        assert_eq!(m["launch_handler"], json!({"client_mode": "focus-existing"}));
        assert!(m["icons"].as_array().unwrap().iter().any(|i| i["purpose"] == "maskable"));
        assert_eq!(manifest(&json!({}), Some(256))["icons"][0], json!({"src": "/app-icon.png", "sizes": "256x256", "type": "image/png", "purpose": "any"}));
        assert_eq!(manifest(&json!({"app": {"title": "A very long application title"}}), None)["short_name"], json!("A very long"));
        assert!(check(&json!({"app": {"theme_color": "blue"}}))[0].contains("app.theme_color"));
        assert!(check(&c).is_empty());
    }

    #[test]
    fn only_a_square_png_of_a_useful_size_becomes_the_icon() {
        let png = |w: u32, h: u32| {
            let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
            b.extend(w.to_be_bytes());
            b.extend(h.to_be_bytes());
            b
        };
        assert_eq!(logo_icon_size(&png(512, 512)), Some(512));
        assert_eq!(logo_icon_size(&png(600, 200)), None, "a wide letterhead logo");
        assert_eq!(logo_icon_size(&png(64, 64)), None, "too small");
        assert_eq!(logo_icon_size(b"\xFF\xD8\xFF\xE0 jpeg"), None);
    }

    #[test]
    fn the_service_worker_never_answers_for_data_or_sign_in() {
        let sw = service_worker("<html>");
        assert!(sw.contains(env!("CARGO_PKG_VERSION")));
        assert!(!sw.contains("__VERSION__"));
        for p in ["/api/", "/mcp", "/oauth/"] {
            assert!(sw.contains(p), "{} is listed as network-only", p);
        }
        assert_ne!(service_worker("<html>"), service_worker("<html> "), "a new page is a new cache");
    }

    #[test]
    fn the_page_carries_the_build_the_server_reports() {
        let tpl = "<meta name=keelson-build content=\"__BUILD__\">";
        let served = page(tpl);
        assert!(!served.contains("__BUILD__"));
        assert!(served.contains(&build_tag(tpl)), "the page's tag is the one whoami and the service worker use");
        assert!(service_worker(tpl).contains(&build_tag(tpl)));
        assert_ne!(build_tag(tpl), build_tag("<html>"));
    }
}
