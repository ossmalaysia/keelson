//! One HTTP request in, one response out. The native program feeds this from
//! its socket loop and the Cloudflare Worker feeds it from a fetch event, so
//! sign-in, the API, MCP and the built-in screens are the same code on both.
use crate::auth::{self, Actor, Scope};
use crate::{access, asset, assets, documents, files, params, audit, changes, ensure_tables, err_json, live, mcp, oauth, openapi, pct, route, set_ctx, users, ApiErr, App};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
    /// True only for a connection made directly from the same machine.
    pub peer_loopback: bool,
    /// The address at the other end of the connection, when the host knows it.
    pub peer_ip: Option<String>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
    }

    /// The request carries a header a proxy or tunnel adds to name the client.
    pub fn is_forwarded(&self) -> bool {
        ["X-Forwarded-For", "Cf-Connecting-Ip", "Forwarded"].iter().any(|h| self.header(h).is_some())
    }
}

/// An address as written in a forwarding header (`1.2.3.4`, `::1`,
/// `[::1]:443`, `1.2.3.4:80`), normalised; `None` if it is not one.
fn parse_ip(s: &str) -> Option<std::net::IpAddr> {
    let s = s.trim().trim_matches('"');
    s.parse::<std::net::IpAddr>().ok().or_else(|| s.parse::<std::net::SocketAddr>().ok().map(|a| a.ip()))
}

/// Who the client is: its address, and whether that address can be relied on
/// to tell one client from another (for the per-address login brake).
///
/// Only with `trust_proxy`, and only when the connection itself comes from
/// this machine (a tunnel connector or reverse proxy running here), is the
/// address taken from `Cf-Connecting-Ip`, else the first `X-Forwarded-For`
/// entry. Anyone else could write those headers, so otherwise it is the
/// connection's own address. That address is reliable only for a direct
/// connection from another machine: forwarding headers from a proxy that is
/// not trusted mean every client may share the proxy's address, and this
/// machine is not a stranger.
pub fn client_ip(req: &Request, trust_proxy: bool) -> (Option<String>, bool) {
    let forwarded = req.is_forwarded();
    if trust_proxy && req.peer_loopback && forwarded {
        let named = req
            .header("Cf-Connecting-Ip")
            .and_then(|v| parse_ip(&v))
            .or_else(|| req.header("X-Forwarded-For").and_then(|v| v.split(',').next().and_then(parse_ip)));
        return match named {
            Some(ip) => (Some(ip.to_string()), !ip.is_loopback()),
            None => (req.peer_ip.clone(), false),
        };
    }
    (req.peer_ip.clone(), !forwarded && !req.peer_loopback && req.peer_ip.is_some())
}

/// Headers every response carries unless the route set its own.
/// `Strict-Transport-Security` only when the server is reached over https.
pub fn security_headers(secure: bool) -> Vec<(String, String)> {
    let mut h: Vec<(String, String)> = vec![
        ("X-Content-Type-Options".into(), "nosniff".into()),
        ("Referrer-Policy".into(), "strict-origin-when-cross-origin".into()),
        // documents set SAMEORIGIN: the UI shows them in a frame
        ("X-Frame-Options".into(), "DENY".into()),
    ];
    if secure {
        h.push(("Strict-Transport-Security".into(), "max-age=31536000".into()));
    }
    h
}

/// Adds `security_headers` that `headers` does not already have.
/// The built-in UI: `ui/index.html` beside the server when there is one (so
/// a change shows without a rebuild), else the copy built into the program.
pub fn ui_page() -> String {
    std::fs::read_to_string("ui/index.html").unwrap_or_else(|_| include_str!("../../../ui/index.html").to_string())
}

pub fn ui_build() -> String {
    static EMBEDDED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    match std::fs::read_to_string("ui/index.html") {
        Ok(page) => crate::pwa::build_tag(&page),
        Err(_) => EMBEDDED.get_or_init(|| crate::pwa::build_tag(include_str!("../../../ui/index.html"))).clone(),
    }
}

/// The current `logo` asset's bytes when it is a PNG.
fn logo_png(app: &App) -> Option<Vec<u8>> {
    let (v, bytes) = assets::download(app, "logo", None).ok()?;
    let b = match bytes {
        Some(b) => b,
        None => app.files.as_ref()?.read(&v.file_id).ok()?,
    };
    crate::pwa::png_size(&b).map(|_| b)
}

pub fn add_security_headers(headers: &mut Vec<(String, String)>, secure: bool) {
    for (k, v) in security_headers(secure) {
        if !headers.iter().any(|(h, _)| h.eq_ignore_ascii_case(&k)) {
            headers.push((k, v));
        }
    }
}

// If-None-Match uses weak comparison for GET (RFC 9110 §13.1.2).
// Scan quoted tags: commas inside an opaque tag are not list separators.
fn matches_etag(value: &str, etag: &str) -> bool {
    if value.trim() == "*" { return true; }
    let mut quoted = false;
    let mut start = 0;
    for (i, c) in value.char_indices().chain(std::iter::once((value.len(), ','))) {
        if c == '"' { quoted = !quoted; }
        if c == ',' && !quoted {
            let tag = value[start..i].trim();
            if tag.strip_prefix("W/").unwrap_or(tag) == etag { return true; }
            start = i + 1;
        }
    }
    false
}

fn revalidate(req: &Request, out: &mut Response) {
    if req.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("If-None-Match")
        && out.headers.iter().any(|(h, tag)| h.eq_ignore_ascii_case("ETag") && matches_etag(v, tag))) {
        out.status = 304;
        out.body.clear();
        out.serve_file = None;
    }
}

impl Server {
    /// `/api/v1/remote-access[/<action>]`: the status for admins anywhere;
    /// the sign-in and every change only when `can_change`.
    fn remote_access_route(&self, req: &Request, actor: &Actor, can_change: bool, text: &str) -> (u16, Value) {
        use crate::remote_access as ra;
        let fail = |(c, code, m): ra::Refusal| (c, json!({"error": {"code": code, "message": m, "field": null}}));
        let action = req.path.strip_prefix("/api/v1/remote-access").unwrap_or("").trim_start_matches('/');
        if action.is_empty() {
            return match req.method.as_str() {
                "GET" => ra::status(actor, can_change).map(|v| (200, v)).unwrap_or_else(fail),
                _ => (405, json!({"error": {"code": "method_not_allowed", "message": "GET the status; changes are POSTed to /api/v1/remote-access/<login|named|quick|off|token>", "field": null}})),
            };
        }
        if !ra::is_admin(actor) {
            return fail((403, "forbidden", "remote access is managed by admins only".into()));
        }
        if !can_change {
            return fail((403, "local_only", ra::LOCAL_ONLY.into()));
        }
        let Some(host) = self.remote_access.clone() else {
            return fail((404, "not_available", "this server has no tunnel of its own: how it is reached is set where it is hosted".into()));
        };
        if let Some(src) = host.overridden_by() {
            return fail((409, "set_at_start", format!("Remote access is set by {} when the server starts. Remove it there (and restart Keelson) to manage remote access here.", src)));
        }
        match (req.method.as_str(), action) {
            ("GET", "login") => (200, host.login_state()),
            ("POST", "login" | "named" | "quick" | "off" | "token") => {
                let body = if text.trim().is_empty() { json!({}) } else {
                    match serde_json::from_str::<Value>(text) {
                        Ok(v) if v.is_object() => v,
                        _ => return fail((400, "bad_request", "the body must be a JSON object".into())),
                    }
                };
                let out = host.change(action, &body, &actor.name);
                // the action only: a body may hold a tunnel token
                let what = match action {
                    "login" => "start Cloudflare sign-in".to_string(),
                    "named" => format!("set up named tunnel for {}", body["hostname"].as_str().unwrap_or("").chars().take(253).collect::<String>()),
                    "token" => "use a pasted tunnel token".to_string(),
                    "quick" => "turn on a quick tunnel".to_string(),
                    _ => "turn off".to_string(),
                };
                crate::audit(&self.app.db, "_remote_access", action, &format!("remote access: {}{}", what, if out.is_ok() { "" } else { " (refused)" }));
                out.map(|v| (200, v)).unwrap_or_else(fail)
            }
            _ => fail((404, "not_found", "no such remote-access action (login, named, quick, off, token)".into())),
        }
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// A file the caller may download whose bytes the host must add as the
    /// body (see `files::FileStore`); `None` for every other response.
    pub serve_file: Option<String>,
}

pub struct Server {
    pub app: App,
    pub public_url: String,
    /// Dev mode: direct requests from this machine need no sign-in.
    pub dev: bool,
    pub dev_errors: Vec<String>,
    /// Needed to create the first admin from anywhere but this machine.
    pub setup_code: String,
    pub setup_code_file: Option<String>,
    /// The database, not a file, says which contract is live (PostgreSQL, Workers).
    pub follow_database: bool,
    /// A tunnel connector or reverse proxy on this machine names the client
    /// in its headers (see `client_ip`). Off unless asked for.
    pub trust_proxy: bool,
    /// Backups stored and scheduled by the native host.
    pub backups: Option<std::sync::Arc<dyn crate::backups::Host>>,
    /// Connector settings, status and sync, kept and run by the native host.
    pub connectors: Option<std::sync::Arc<dyn crate::connectors::service::Host>>,
    /// Remote access (a tunnel run beside the server), when the host has it.
    pub remote_access: Option<std::sync::Arc<dyn crate::remote_access::Host>>,
    /// What was noticed about a sign-in gate in front (memory only); share one
    /// between the threads of a server so every answer tells the same.
    pub gate: std::sync::Arc<crate::remote_access::Gate>,
    loaded_version: i64,
    live_contract: live::Contract,
}

type AcceptStream<'a> = &'a mut dyn FnMut(live::Subscription) -> Result<(), ApiErr>;

impl Server {
    pub fn new(app: App, public_url: &str, dev: bool, follow_database: bool) -> Server {
        let loaded_version = changes::current_version(&app.db);
        Server { app, public_url: public_url.to_string(), dev, dev_errors: vec![], setup_code: users::setup_code(), setup_code_file: None, follow_database, trust_proxy: false, remote_access: None, gate: Default::default(), backups: None, connectors: None, loaded_version, live_contract: Default::default() }
    }

    /// The server's public base URL: explicit --public-url, else what the proxy/tunnel reports.
    fn base_url(&self, req: &Request) -> String {
        if !self.public_url.is_empty() {
            self.public_url.trim_end_matches('/').to_string()
        } else {
            let proto = req.header("X-Forwarded-Proto").filter(|p| p == "https" || p == "http").unwrap_or_else(|| "http".to_string());
            format!("{}://{}", proto, req.header("Host").unwrap_or_default())
        }
    }

    pub fn handle(&mut self, req: &Request) -> Response {
        self.handle_request(req, None)
    }

    /// A native host can accept the authenticated stream and supply the transport.
    pub fn handle_with_live(&mut self, req: &Request, accept: AcceptStream<'_>) -> Response {
        self.handle_request(req, Some(accept))
    }

    fn handle_request(&mut self, req: &Request, accept: Option<AcceptStream<'_>>) -> Response {
        let (ip, reliable) = client_ip(req, self.trust_proxy);
        crate::set_client_ip(ip, reliable);
        crate::remote_access::set_host(self.remote_access.clone());
        crate::remote_access::set_gate(Some(self.gate.clone()));
        crate::backups::set_host(self.backups.clone());
        crate::connectors::service::set_host(self.connectors.clone());
        let mut out = self.answer(req, accept);
        let meta = req.path == "/api/v1/meta";
        if req.path.starts_with("/api/v1/") {
            // Also covers errors and early authentication responses.
            if meta && req.method == "GET" && out.status == 200 {
                out.headers.push(("Cache-Control".into(), "private, no-cache".into()));
                out.headers.push(("Vary".into(), "Cookie, Authorization".into()));
                revalidate(req, &mut out);
            } else {
                let resource = req.path["/api/v1/".len()..].split('/').next().unwrap_or_default();
                let no_transform = crate::path_decode(resource) == "documents";
                if let Some((_, value)) = out.headers.iter_mut().find(|(k, v)| k.eq_ignore_ascii_case("Cache-Control") && v.split(',').any(|d| d.trim() == "no-store")) {
                    if no_transform {
                        value.push_str(", no-transform");
                    }
                } else {
                    out.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("Cache-Control"));
                    out.headers.push(("Cache-Control".into(), if no_transform { "no-store, no-transform" } else { "no-store" }.into()));
                }
            }
        } else if req.method == "GET" && out.status == 200
            && (matches!(req.path.as_str(), "/" | "/index.html" | "/connect/callback" | "/manifest.webmanifest" | "/app-icon.png") || asset(&req.path).is_some()) {
            out.headers.push(("ETag".into(), format!("\"{:x}\"", Sha256::digest(&out.body))));
            revalidate(req, &mut out);
        }
        // threads are reused: nothing after this request is done for its client
        crate::set_client_ip(None, false);
        crate::remote_access::set_host(None);
        crate::remote_access::set_gate(None);
        crate::backups::set_host(None);
        crate::connectors::service::set_host(None);
        add_security_headers(&mut out.headers, self.base_url(req).starts_with("https://"));
        out
    }

    /// Loads the contract the database says is live, if it is not the one loaded.
    pub fn follow_contract(&mut self) {
        let live = changes::current_version(&self.app.db);
        if live != self.loaded_version {
            if let Some(c) = changes::current_yaml(&self.app.db).and_then(|y| changes::parse_and_check(&y).ok().map(|c| (c, y))) {
                let _ = ensure_tables(&self.app.db, &c.0);
                if !self.app.contract_path.is_empty() {
                    let _ = std::fs::write(&self.app.contract_path, &c.1);
                }
                self.app.contract = c.0;
            }
            self.loaded_version = live;
        }
    }

    /// Runs the automation runs that are due, on the live contract: a slice of
    /// at most `max_runs` runs or about `budget_ms` (see `automations::run_due`).
    pub fn run_automations(&mut self, max_runs: usize, budget_ms: u64) -> crate::automations::Slice {
        if self.follow_database && !self.dev {
            self.follow_contract();
        }
        crate::automations::run_due(&self.app, max_runs, budget_ms)
    }

    fn answer(&mut self, req: &Request, accept: Option<AcceptStream<'_>>) -> Response {
        crate::set_clock(&self.app.contract);
        let bearer = req.header("Authorization").and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")).map(|s| s.trim().to_string()));
        let host_hdr = req.header("Host").unwrap_or_default();
        let origin = req.header("Origin");
        let cookie = users::cookie_from(req.header("Cookie").as_deref());
        // "This machine" = a direct loopback connection, not one relayed by a tunnel or proxy.
        // Never from the resolved client address: with --trust-proxy a header
        // could otherwise claim 127.0.0.1 and skip sign-in or the setup code.
        let local = req.peer_loopback && !req.is_forwarded() && oauth::is_loopback_host(&host_hdr);
        let base = self.base_url(req);
        crate::uploadlink::set_base(&base);
        // PostgreSQL may be shared by several instances, or changed by another
        // process: follow the contract the database says is live.
        if self.follow_database && !self.dev && !matches!(req.path.as_str(), "/api/v1/live" | live::STREAM_PATH) {
            self.follow_contract();
        }
        let secure = base.starts_with("https://");
        let session_actor = cookie.as_deref().and_then(|c| users::session(&self.app.db, c));
        // before any refusal, so every request through the tunnel counts (presence of headers only)
        self.gate.note(&req.path, &req.headers, req.is_forwarded(), session_actor.is_some());
        let app_title = self.app.contract["app"]["title"].as_str().unwrap_or("Keelson").to_string();

        let mut headers: Vec<(String, String)> = vec![];
        let json_out = |c: u16, v: Value| (c, "application/json", v.to_string().into_bytes());
        let protected = req.path == "/mcp" || req.path.starts_with("/api/") || req.path.starts_with("/oauth/");
        // A browser on another site must not drive this server (CSRF / DNS rebinding).
        // `Origin: null` is what a sandboxed iframe or a data: page on any site
        // sends, so it counts as another site. Sec-Fetch-Site covers browsers
        // that leave Origin out of a write; a link followed from elsewhere stays fine.
        let cross_site = origin.as_deref().map(|o| o == "null" || o.split("://").nth(1).unwrap_or("") != host_hdr).unwrap_or(false)
            || (req.method != "GET" && req.method != "HEAD" && req.header("Sec-Fetch-Site").map(|s| s.eq_ignore_ascii_case("cross-site")).unwrap_or(false));

        // Only an upload may carry bytes; everything else is JSON or a form, so text.
        let utf8 = std::str::from_utf8(&req.body).ok();
        let text = utf8.unwrap_or("");
        let is_asset_upload = req.method == "PUT" && req.path.starts_with("/api/v1/assets/");
        let is_link_upload = (req.method == "PUT" || req.method == "POST") && req.path.len() > crate::uploadlink::PATH.len() && req.path.starts_with(crate::uploadlink::PATH);
        let is_upload = (req.method == "POST" && req.path == "/api/v1/files") || is_asset_upload || is_link_upload;
        let mut dyn_ctype: Option<String> = None;
        let mut serve_file: Option<String> = None;
        let (code, ctype, out): (u16, &str, Vec<u8>) = if utf8.is_none() && !is_upload {
            json_out(400, json!({"error": {"code": "bad_request", "message": "the request body must be UTF-8 text (JSON or a form)", "field": null}}))
        } else if req.method == "GET" && (req.path == "/" || req.path == "/index.html" || req.path == "/connect/callback") {
            // May be stored, but must be revalidated before reuse by the HTTP cache.
            headers.push(("Cache-Control".into(), "no-cache".into()));
            (200, "text/html; charset=utf-8", crate::pwa::page(&ui_page()).into_bytes())
        } else if req.method == "GET" && req.path == "/manifest.webmanifest" {
            // the installed app: its name, colour and icons, and nothing else (pwa.rs)
            let logo = logo_png(&self.app).as_deref().and_then(crate::pwa::logo_icon_size);
            headers.push(("Cache-Control".into(), "no-cache".into()));
            (200, "application/manifest+json", crate::pwa::manifest(&self.app.contract, logo).to_string().into_bytes())
        } else if req.method == "GET" && req.path == "/sw.js" {
            headers.push(("Cache-Control".into(), "no-store".into()));
            headers.push(("Service-Worker-Allowed".into(), "/".into()));
            (200, "text/javascript; charset=utf-8", crate::pwa::service_worker(&ui_page()).into_bytes())
        } else if req.method == "GET" && req.path == "/app-icon.png" {
            // the `logo` asset as the installed app's icon, only when it suits one (a square PNG)
            match logo_png(&self.app).filter(|b| crate::pwa::logo_icon_size(b).is_some()) {
                Some(b) => {
                    headers.push(("Cache-Control".into(), "public, max-age=86400".into()));
                    (200, "image/png", b)
                }
                None => (404, "application/json", err_json("not_found", "this app has no square PNG logo; the manifest uses Keelson's icon").into_bytes()),
            }
        } else if let (true, Some((ct, bytes))) = (req.method == "GET", asset(&req.path)) {
            headers.push(("Cache-Control".into(), "public, max-age=86400".into()));
            (200, ct, bytes.to_vec())
        } else if req.method == "GET" && req.path == "/healthz" {
            // for load balancers and container platforms; says nothing about the data
            let ok = self.app.db.query_row("SELECT 1", params![], |_| Ok(())).is_ok();
            json_out(if ok { 200 } else { 503 }, json!({"ok": ok, "version": env!("CARGO_PKG_VERSION")}))
        } else if protected && cross_site && req.method != "GET" {
            json_out(403, json!({"error": {"code": "cross_site", "message": "requests from other web origins are refused", "field": null}}))
        } else if req.method == "GET" && req.path == "/api/v1/auth/state" {
            json_out(200, json!({"claimed": users::count(&self.app.db) > 0, "setup_code_required": !local, "signed_in": session_actor.is_some(), "dev": self.dev && local}))
        } else if req.method == "GET" && req.path == "/api/v1/dev/status" {
            json_out(200, json!({"dev": self.dev, "contract_version": changes::current_version(&self.app.db), "contract_ok": self.dev_errors.is_empty(), "contract_errors": self.dev_errors}))
        } else if req.method == "POST" && req.path == "/api/v1/auth/setup" {
            let b = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            let name = b["name"].as_str().unwrap_or("").trim().to_string();
            if users::count(&self.app.db) > 0 {
                json_out(409, json!({"error": {"code": "already_claimed", "message": "this server already has an admin; sign in instead", "field": null}}))
            } else if !local && b["setup_code"].as_str().map(users::normalize_setup_code) != Some(users::normalize_setup_code(&self.setup_code)) {
                json_out(403, json!({"error": {"code": "setup_code_required", "field": "setup_code",
                    "message": "Enter the setup code shown in the Keelson server console. It is needed when creating the admin account from another machine."}}))
            } else {
                match users::create_first_admin(&self.app.db, &name, b["password"].as_str().unwrap_or("")).and_then(|_| users::start_session(&self.app.db, &name)) {
                    Ok(tok) => {
                        set_ctx(&name, "ui");
                        audit(&self.app.db, "_user", &name, "create first admin");
                        if let Some(f) = &self.setup_code_file {
                            let _ = std::fs::remove_file(f);
                        }
                        headers.push(("Set-Cookie".into(), users::set_cookie(&tok, secure)));
                        json_out(201, json!({"name": name, "role": "owner"}))
                    }
                    Err(e) => json_out(422, json!({"error": {"code": "invalid_user", "message": e, "field": null}})),
                }
            }
        } else if req.method == "POST" && req.path == "/api/v1/auth/login" {
            let b = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            let name = b["name"].as_str().unwrap_or("").trim().to_string();
            match users::verify(&self.app.db, &mut self.app.throttle, &name, b["password"].as_str().unwrap_or(""), crate::throttle_ip().as_deref()) {
                users::Login::Ok(a) => match users::start_session(&self.app.db, &a.name) {
                    Ok(tok) => {
                        headers.push(("Set-Cookie".into(), users::set_cookie(&tok, secure)));
                        json_out(200, json!({"name": a.name, "role": a.scope.as_str()}))
                    }
                    Err(e) => json_out(500, json!({"error": {"code": "server_error", "message": e, "field": null}})),
                },
                users::Login::Wrong => json_out(401, json!({"error": {"code": "wrong_credentials", "message": "That user name and password were not accepted.", "field": null}})),
                users::Login::Locked(secs) => json_out(429, json!({"error": {"code": "locked", "message": format!("Too many wrong attempts. Try again in {} seconds.", secs), "field": null}})),
            }
        } else if req.method == "POST" && req.path == "/api/v1/auth/logout" {
            if let Some(c) = cookie.as_deref() {
                users::end_session(&self.app.db, c);
            }
            headers.push(("Set-Cookie".into(), users::clear_cookie()));
            json_out(200, json!({"signed_out": true}))
        } else if req.method == "GET" && (req.path == "/.well-known/oauth-protected-resource" || req.path == "/.well-known/oauth-protected-resource/mcp") {
            json_out(200, oauth::resource_metadata(&base))
        } else if req.method == "GET" && (req.path == "/.well-known/oauth-authorization-server" || req.path == "/.well-known/oauth-authorization-server/mcp") {
            json_out(200, oauth::server_metadata(&base))
        } else if req.method == "POST" && req.path == "/oauth/register" {
            let (c, v) = oauth::register(&self.app.db, text);
            json_out(c, v)
        } else if req.method == "POST" && req.path == "/oauth/token" {
            headers.push(("Cache-Control".into(), "no-store".into()));
            let (c, v) = oauth::token(&self.app.db, &oauth::parse_form(text));
            json_out(c, v)
        } else if req.path == "/oauth/authorize" && (req.method == "GET" || req.method == "POST") {
            headers.push(("Cache-Control".into(), "no-store".into()));
            headers.push(("X-Frame-Options".into(), "DENY".into()));
            headers.push(("Content-Security-Policy".into(), "frame-ancestors 'none'".into()));
            // Not `no-referrer`: under it a browser sends `Origin: null` with the page's
            // own form, and the cross-site check refuses that. `same-origin` still
            // sends nothing to other sites, including the client the code goes to.
            headers.push(("Referrer-Policy".into(), "same-origin".into()));
            if req.method == "GET" {
                let (c, html) = oauth::authorize_page(&self.app.db, &app_title, &oauth::parse_form(&req.query), None, session_actor.as_ref());
                (c, "text/html; charset=utf-8", html.into_bytes())
            } else if cross_site {
                (403, "text/html; charset=utf-8", b"cross-site request refused".to_vec())
            } else {
                match oauth::authorize_submit(&self.app.db, &mut self.app.throttle, &app_title, &oauth::parse_form(text), session_actor.as_ref()) {
                    Ok(location) => {
                        headers.push(("Location".into(), location));
                        (302, "text/html; charset=utf-8", Vec::new())
                    }
                    Err((c, html)) => (c, "text/html; charset=utf-8", html.into_bytes()),
                }
            }
        } else if is_link_upload {
            // a one-time upload link (uploadlink.rs): the token in the path is the permission, not a sign-in
            headers.push(("Cache-Control".into(), "no-store".into()));
            if cross_site {
                json_out(403, json!({"error": {"code": "cross_site", "message": "requests from other web origins are refused", "field": null}}))
            } else {
                match crate::uploadlink::take(&self.app, &req.path[crate::uploadlink::PATH.len()..], &req.header("Content-Type").unwrap_or_default(), &req.body) {
                    Ok(v) => json_out(201, v),
                    Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                }
            }
        } else if req.path == "/mcp" || req.path.starts_with("/api/") {
            // A bearer credential (OAuth token or API key) wins; otherwise the browser session.
            let actor = match bearer.as_deref() {
                Some(b) => auth::bearer_actor(&self.app.db, b).ok_or(()),
                None if self.dev && local && session_actor.is_none() => Ok(auth::dev_actor()),
                None => session_actor.clone().ok_or(()),
            };
            match actor {
                _ if cross_site => json_out(403, json!({"error": {"code": "cross_site", "message": "requests from other web origins are refused", "field": null}})),
                Err(()) => {
                    // RFC 9728: tell MCP clients where to start the OAuth flow
                    headers.push(("WWW-Authenticate".into(), format!("Bearer realm=\"keelson\", resource_metadata=\"{}/.well-known/oauth-protected-resource\"", base)));
                    (401, "application/json", err_json("unauthorized", "sign in, or send `Authorization: Bearer <key or token>`").into_bytes())
                }
                Ok(actor) if matches!(req.path.as_str(), "/api/v1/live" | live::STREAM_PATH) => {
                    let stream = req.path == live::STREAM_PATH;
                    let allow = if stream { "GET, HEAD" } else { "GET" };
                    if req.method != "GET" && !(stream && req.method == "HEAD") {
                        headers.push(("Allow".into(), allow.into()));
                        json_out(405, json!({"error": {"code": "method_not_allowed", "message": format!("use {allow}"), "field": null}}))
                    } else {
                        let result = (|| {
                            crate::need(&actor, Scope::Use)?;
                            let since = live::since(&req.query)?;
                            if stream {
                                let Some(accept) = accept else {
                                    return Err((501, "stream_not_supported", "use GET /api/v1/live on this server".into(), None));
                                };
                                if req.method == "GET" {
                                    let credentials = match bearer {
                                        Some(token) => live::Credentials::bearer(&token),
                                        None if session_actor.is_some() => live::Credentials::session(cookie.as_deref().unwrap()),
                                        None => live::Credentials::Dev,
                                    };
                                    accept(live::Subscription { actor, credentials, since: req.header("Last-Event-ID").or(since) })?;
                                }
                                headers.push(("Cache-Control".into(), "no-store, no-transform".into()));
                                headers.push(("X-Accel-Buffering".into(), "no".into()));
                                Ok((200, "text/event-stream", vec![]))
                            } else {
                                let db = &self.app.db;
                                let data = db.read_snapshot(|| {
                                    let (version, contract) = self.live_contract.get(db)?;
                                    let delta = live::delta(db, since.as_deref())?;
                                    let unread = crate::push::unread_count(db, &actor)?;
                                    Ok(delta.answer(delta.visible_types(contract, &actor), unread, version, &ui_build()))
                                }).map_err(crate::dberr)?.map_err(crate::dberr)?;
                                Ok(json_out(200, data))
                            }
                        })();
                        result.unwrap_or_else(|(c, code, message, field)| json_out(c, json!({"error": {"code": code, "message": message, "field": field}})))
                    }
                }
                Ok(actor) if req.path == "/mcp" => {
                    set_ctx(&actor.name, "mcp");
                    if req.method != "POST" {
                        headers.push(("Allow".into(), "POST".into()));
                        (405, "application/json", err_json("method_not_allowed", "this MCP endpoint is stateless: POST JSON-RPC messages only").into_bytes())
                    } else {
                        match serde_json::from_str::<Value>(text) {
                            Ok(msg) if msg.is_object() => match mcp::handle(&mut self.app, &actor, &msg) {
                                Some(resp) => json_out(200, resp),
                                None => (202, "application/json", Vec::new()),
                            },
                            _ => json_out(400, json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "expected one JSON-RPC message object"}})),
                        }
                    }
                }
                Ok(actor) if req.path == "/api/v1/remote-access" || req.path.starts_with("/api/v1/remote-access/") => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    // Changes only from an admin's own UI session over a direct connection
                    // from this machine (`local` already refuses anything relayed by a
                    // tunnel or proxy, whatever its headers say), never with a bearer
                    // credential (API key or OAuth token), never in dev mode.
                    let can_change = local && bearer.is_none() && !actor.key && actor.scope == Scope::Owner && session_actor.is_some() && !self.dev;
                    let (c, v) = self.remote_access_route(req, &actor, can_change, text);
                    headers.push(("Cache-Control".into(), "no-store".into()));
                    json_out(c, v)
                }
                Ok(actor) if req.method == "GET" && req.path == "/api/v1/openapi.json" => json_out(200, openapi::build(&access::contract_for(&self.app.contract, &actor), &base, changes::current_version(&self.app.db))),
                Ok(actor) if is_asset_upload => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let name = req.path["/api/v1/assets/".len()..].to_string();
                    let file_name = pct(&req.header("X-Filename").unwrap_or_default().replace('+', "%2B"));
                    match assets::upload(&self.app, &actor, &name, &file_name, &req.body) {
                        Ok(v) => json_out(201, v),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if req.method == "GET" && req.path.starts_with("/api/v1/assets/") && !req.path["/api/v1/assets/".len()..].contains('/') => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let name = &req.path["/api/v1/assets/".len()..];
                    let v = req.query.split('&').find_map(|p| p.strip_prefix("v=")).map(|v| v.parse::<i64>().map_err(|_| ()));
                    let res = match v {
                        Some(Err(())) => Err((400, "bad_request", "v must be a version number".to_string(), Some("v".to_string()))),
                        other => assets::download(&self.app, name, other.and_then(|x| x.ok())),
                    };
                    match res {
                        Ok((ver, bytes)) => {
                            let ext = ver.mime.rsplit('/').next().unwrap_or("bin").replace("jpeg", "jpg");
                            headers.push(("Content-Disposition".into(), files::disposition(&format!("{}-v{}.{}", ver.name, ver.version, ext))));
                            headers.push(("X-Content-Type-Options".into(), "nosniff".into()));
                            headers.push(("Cache-Control".into(), "private, no-store".into()));
                            headers.push(("Content-Security-Policy".into(), "sandbox".into()));
                            dyn_ctype = Some(ver.mime.clone());
                            if bytes.is_none() {
                                serve_file = Some(ver.file_id.clone());
                            }
                            (200, "application/octet-stream", bytes.unwrap_or_default())
                        }
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if req.method == "GET" && documents::is_html(&req.path, &req.query) => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let segs: Vec<String> = req.path.trim_matches('/').split('/').map(crate::path_decode).collect();
                    let p: Vec<&str> = segs.iter().map(|s| s.as_str()).collect();
                    match documents::serve(&self.app.db, &self.app.contract, self.app.files.as_deref(), &actor, p[3], p[4], p[5], &req.query, false) {
                        Ok(documents::Served::Html { body, file_id, filename, .. }) => {
                            headers.extend(documents::headers(&filename));
                            serve_file = file_id;
                            (200, "text/html; charset=utf-8", body.unwrap_or_default())
                        }
                        Ok(documents::Served::Pdf { body, file_id, filename, warnings, .. }) => {
                            headers.extend(documents::pdf_headers(&filename, &warnings));
                            serve_file = file_id;
                            (200, "application/pdf", body.unwrap_or_default())
                        }
                        Ok(documents::Served::Json(v)) => json_out(200, v),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if is_upload => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    // '+' is a plus in a file name, not a space
                    let name = pct(&req.header("X-Filename").unwrap_or_default().replace('+', "%2B"));
                    match files::upload(&self.app, &actor, &name, &req.header("Content-Type").unwrap_or_default(), &req.body) {
                        Ok(v) => json_out(201, v),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if req.method == "GET" && req.path.starts_with("/api/v1/files/") => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    match files::download(&self.app, &actor, &req.path["/api/v1/files/".len()..]) {
                        Ok((f, bytes)) => {
                            headers.push(("Content-Disposition".into(), files::disposition(&f.name)));
                            headers.push(("X-Content-Type-Options".into(), "nosniff".into()));
                            headers.push(("Cache-Control".into(), "private, no-store".into()));
                            headers.push(("Content-Security-Policy".into(), "sandbox".into()));
                            dyn_ctype = Some(f.mime.clone());
                            if bytes.is_none() {
                                serve_file = Some(f.id.clone());
                            }
                            (200, "application/octet-stream", bytes.unwrap_or_default())
                        }
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let target = if req.query.is_empty() { req.path.clone() } else { format!("{}?{}", req.path, req.query) };
                    match route(&mut self.app, &actor, &req.method, &target, text) {
                        Ok((c, v)) => {
                            let result = json_out(c, v);
                            if req.method == "GET" && req.path == "/api/v1/meta" && c == 200 {
                                // Hash the exact representation plus authenticated context: even
                                // identical metadata must not validate another caller's cache.
                                let mut hash = Sha256::new();
                                hash.update(serde_json::to_vec(&json!([actor.name, actor.scope.as_str(), actor.roles, actor.all_data, actor.key])).unwrap());
                                hash.update(&result.2);
                                headers.push(("ETag".into(), format!("\"{:x}\"", hash.finalize())));
                            }
                            result
                        }
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
            }
        } else {
            (404, "application/json", err_json("not_found", "no such route").into_bytes())
        };
        Response { status: code, content_type: dyn_ctype.unwrap_or_else(|| ctype.to_string()), headers, body: out, serve_file }
    }
}
