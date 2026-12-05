//! Remote access managed by the server: the saved settings (a file in the data
//! folder, readable by its owner only), the supervised cloudflared that
//! follows them without restarting the server, and the guided setup of a
//! named tunnel on the admin's own domain (Cloudflare sign-in, tunnel, DNS
//! record, tunnel token).
//!
//! `--tunnel` / KEELSON_TUNNEL still win: when either is given the saved
//! settings are not used, and the status says which one set it.
//!
//! Who may change it is decided by `keelson_core::remote_access` and
//! `http.rs` (an admin's UI session over a direct connection from this
//! machine) and, for `keelson remote-access`, by who can write the data folder.
//!
//! Secrets (the tunnel token, the Cloudflare API token from the sign-in
//! certificate) are kept only in files readable by their owner, are never
//! returned, and are taken out of every line this module logs.
use crate::tunnel::{self, Mode, Remote, Tunnel};
use keelson_core::remote_access::{Host, Refusal};
use serde_json::{json, Value};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const API: &str = "https://api.cloudflare.com/client/v4";
/// How long a Cloudflare sign-in may wait for approval.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(8 * 60);
/// How long a finished sign-in may be used to create a tunnel.
const LOGIN_VALID_MS: u64 = 60 * 60 * 1000;
/// A state file older than this means the server is not running.
pub const STATE_FRESH_MS: u64 = 15_000;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ------------------------------------------------------------ logging, without secrets

static SECRETS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Tests collect what is logged here, to check no secret is in it.
static SINK: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// Never log `s`: every line logged from here on has it replaced.
pub fn secret(s: &str) {
    if s.len() >= 8 {
        let mut v = lock(&SECRETS);
        if !v.iter().any(|x| x == s) {
            v.push(s.to_string());
        }
    }
}

pub fn redact(line: &str) -> String {
    let mut out = line.to_string();
    for s in lock(&SECRETS).iter() {
        out = out.replace(s.as_str(), "<redacted>");
    }
    out
}

fn log(line: &str) {
    let line = redact(line);
    if let Some(sink) = lock(&SINK).as_mut() {
        sink.push(line.clone());
    }
    eprintln!("keelson: remote access: {}", line);
}

#[cfg(test)]
pub fn capture_logs() {
    let mut s = lock(&SINK);
    if s.is_none() {
        *s = Some(vec![]);
    }
}

#[cfg(test)]
pub fn logged() -> Vec<String> {
    lock(&SINK).clone().unwrap_or_default()
}

// ------------------------------------------------------------ files

/// The data folder; remote-access files live in its verified private subfolder.
#[derive(Debug, Clone)]
pub struct Paths {
    pub dir: PathBuf,
}

impl Paths {
    pub fn for_server(contract_path: &str, db_path: &str) -> Paths {
        let parent = if crate::backends::is_postgres_url(db_path) { Path::new(contract_path).parent() } else { Path::new(db_path).parent() };
        let dir = parent.map(Path::to_path_buf).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| PathBuf::from("."));
        Paths { dir }
    }
    pub fn root(&self) -> PathBuf { self.dir.join("remote-access") }

    pub fn prepare(&self) -> Result<(), String> {
        let m = std::fs::symlink_metadata(&self.dir).map_err(|e| e.to_string())?;
        if !m.is_dir() || m.file_type().is_symlink() { return Err("data directory must not be a symlink".into()); }
        #[cfg(unix)] {
            use std::os::unix::fs::MetadataExt;
            if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o002 != 0 {
                return Err("data directory must be owned by us and not world-writable".into());
            }
        }
        ensure_dir(&self.root())?;
        let _guard = file_lock(&self.root().join("remote-access.lock"), false)?;
        let marker = self.root().join(".migrated");
        if marker.exists() { return Ok(()); }
        // Serialize with CLI/server mutations using the legacy layout, too.
        let old_lock = self.dir.join("remote-access.lock");
        let _old = if old_lock.exists() { Some(file_lock(&old_lock, false)?) } else { None };
        for name in ["remote-access.json", "remote-access-signin.json", "remote-access-state.json", "remote-access-revision", "remote-access-login"] {
            let old = self.dir.join(name);
            let new = self.root().join(name);
            match std::fs::symlink_metadata(&old) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()),
                Ok(m) => {
                    if m.file_type().is_symlink() { return Err("legacy remote-access file must not be a symlink".into()); }
                    #[cfg(unix)] {
                        use std::os::unix::fs::MetadataExt;
                        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 { return Err("untrusted legacy remote-access file".into()); }
                    }
                    if new.exists() { return Err("both legacy and private remote-access files exist; resolve the duplicate".into()); }
                    std::fs::rename(old, new).map_err(|e| e.to_string())?;
                }
            }
        }
        if _old.is_some() { std::fs::remove_file(old_lock).map_err(|e| e.to_string())?; }
        write_private(&marker, "1")
    }

    pub fn cleanup(&self) -> Result<(), String> {
        self.prepare()?;
        // load expires under the mutation lock and rechecks before deleting.
        let _ = SignIn::load(&self.signin());
        sweep_login_dirs(&self.login_root());
        Ok(())
    }

    /// The settings: mode, address, tunnel and its token.
    pub fn settings(&self) -> PathBuf {
        self.root().join("remote-access.json")
    }
    /// What the running server reports (no secrets), for `keelson remote-access status`.
    pub fn state(&self) -> PathBuf {
        self.root().join("remote-access-state.json")
    }
    /// A finished Cloudflare sign-in, until a tunnel is made with it.
    pub fn signin(&self) -> PathBuf {
        self.root().join("remote-access-signin.json")
    }
    /// Where each sign-in runs cloudflared, in a folder of its own.
    pub fn login_root(&self) -> PathBuf {
        self.root().join("remote-access-login")
    }
}

/// Writes `text` so only this user can read it: a new file made with mode
/// 0600, then moved over the old one.
fn private_dir(dir: &Path) -> Result<(), String> {
    let m = std::fs::symlink_metadata(dir).map_err(|e| format!("cannot inspect data directory: {e}"))?;
    if !m.is_dir() || m.file_type().is_symlink() {
        return Err("data directory must be a real directory, not a symlink".into());
    }
    #[cfg(unix)] {
        use std::os::unix::fs::MetadataExt;
        check_private_permissions(m.uid(), m.mode())?;
    }
    Ok(())
}

#[cfg(unix)]
fn check_private_permissions(uid: u32, mode: u32) -> Result<(), String> {
    if uid != unsafe { libc::geteuid() } || mode & 0o022 != 0 {
        return Err("data directory must be owned by the current user and not group/world-writable".into());
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn remote_private_subfolder_refuses_foreign_owner() {
    let me = unsafe { libc::geteuid() };
    // Exercise the same ownership check as private_dir without requiring root
    // privileges to chown a fixture to another user.
    assert!(check_private_permissions(me, 0o700).is_ok());
    assert!(check_private_permissions(me.wrapping_add(1), 0o700).is_err());
}

pub(crate) fn ensure_dir(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)] { use std::os::unix::fs::DirBuilderExt; b.mode(0o700); }
        b.create(dir).map_err(|e| e.to_string())?;
    }
    private_dir(dir)
}

pub fn write_private(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    ensure_dir(dir)?;
    if std::fs::symlink_metadata(path).map(|m| m.file_type().is_symlink()).unwrap_or(false) { return Err("private file must not be a symlink".into()); }
    let tmp = dir.join(format!(".remote-{}", random_hex(24)));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; o.mode(0o600).custom_flags(libc::O_NOFOLLOW); }
    let mut f = o.open(&tmp).map_err(|e| format!("cannot create private temporary file: {e}"))?;
    let r = (|| {
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if r.is_err() { let _ = std::fs::remove_file(&tmp); }
    r.map_err(|e: std::io::Error| format!("cannot publish private file: {e}"))
}

/// The inode is never replaced: all processes flock the same file.
pub(crate) fn file_lock(path: &Path, nonblocking: bool) -> Result<std::fs::File, String> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).create(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; o.mode(0o600).custom_flags(libc::O_NOFOLLOW); }
    let f = o.open(path).map_err(|e| e.to_string())?;
    lock_file(f, nonblocking)
}

fn lock_file(f: std::fs::File, nonblocking: bool) -> Result<std::fs::File, String> {
    let m = f.metadata().map_err(|e| e.to_string())?;
    if !m.is_file() { return Err("lock must be a regular file".into()); }
    #[cfg(unix)] {
        use std::os::unix::{fs::MetadataExt, io::AsRawFd};
        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 { return Err("untrusted lock file".into()); }
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | if nonblocking { libc::LOCK_NB } else { 0 }) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    Ok(f)
}

/// Network work holds a revision, not the lock. Any later mutation invalidates it.
pub(crate) struct Mutation { paths: Paths, revision: u64 }
impl Mutation {
    fn revision(p: &Paths) -> Result<u64, String> {
        match std::fs::read_to_string(p.root().join("remote-access-revision")) {
            Ok(s) => s.parse().map_err(|_| "invalid remote-access revision".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn begin(p: &Paths) -> Result<Self, String> {
        p.prepare()?;
        let _guard = file_lock(&p.root().join("remote-access.lock"), false)?;
        let revision = Self::revision(p)?.checked_add(1).ok_or("remote-access revision exhausted")?;
        write_private(&p.root().join("remote-access-revision"), &revision.to_string())?;
        Ok(Self { paths: p.clone(), revision })
    }
    pub fn commit<T>(&self, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        self.paths.prepare()?;
        let _guard = file_lock(&self.paths.root().join("remote-access.lock"), false)?;
        if Self::revision(&self.paths)? != self.revision { return Err("remote access changed meanwhile, try again".into()); }
        work()
    }
}

pub(crate) fn remember_owned(p: &Paths, o: Owned) -> Result<(), String> {
    p.prepare()?;
    let _guard = file_lock(&p.root().join("remote-access.lock"), false)?;
    let mut s = Settings::load(&p.settings()).unwrap_or_else(|_| Settings::load_for_off(&p.settings()).off("invalid settings"));
    if !s.owned.iter().any(|old| old.id == o.id && old.account_id == o.account_id) { s.owned.push(o); }
    s.save(&p.settings())
}

/// A tunnel this server made in a Cloudflare account (ids, no secrets).
#[derive(Debug, Clone, PartialEq)]
pub struct Owned {
    pub id: String,
    pub account_id: String,
    pub name: String,
}

/// The saved settings (`remote-access.json`).
#[derive(Clone, Default, PartialEq)]
pub struct Settings {
    /// off, quick or named
    pub mode: String,
    pub hostname: Option<String>,
    pub tunnel_id: Option<String>,
    pub tunnel_name: Option<String>,
    pub account_id: Option<String>,
    pub zone_id: Option<String>,
    /// The named tunnel's token: what cloudflared runs with.
    pub token: Option<String>,
    /// How the named tunnel was set up: `setup` (made here) or `token` (pasted).
    pub how: Option<String>,
    pub owned: Vec<Owned>,
    pub updated_at: Option<String>,
    pub updated_by: Option<String>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Settings {{ mode: {:?}, hostname: {:?}, tunnel_id: {:?}, token: {} }}", self.mode, self.hostname, self.tunnel_id, if self.token.is_some() { "<set>" } else { "none" })
    }
}

impl Settings {
    /// Call under the mutation lock: ownership recorded by a cancelled setup
    /// must survive a later mode write that was prepared before it completed.
    pub fn save_preserving_owned(&self, path: &Path) -> Result<(), String> {
        let mut s = self.clone();
        for o in Self::load_for_off(path).owned {
            if !s.owned.iter().any(|old| old.id == o.id && old.account_id == o.account_id) { s.owned.push(o); }
        }
        s.save(path)
    }

    pub fn load_for_off(path: &Path) -> Settings {
        let v = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(json!({}));
        let owned = v["owned_tunnels"].as_array().into_iter().flatten().filter_map(|o| Some(Owned {
            id: o["id"].as_str()?.into(), account_id: o["account_id"].as_str()?.into(), name: o["name"].as_str()?.into(),
        })).collect();
        Settings { owned, ..Settings::default() }
    }

    pub fn load(path: &Path) -> Result<Settings, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings { mode: "off".into(), ..Settings::default() }),
            Err(e) => return Err(format!("cannot read {}: {}", path.display(), e)),
        };
        let v: Value = serde_json::from_str(&text).map_err(|_| format!("{} is not valid JSON; fix or remove it", path.display()))?;
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(String::from);
        let mode = s("mode").unwrap_or_else(|| "off".into());
        if !matches!(mode.as_str(), "off" | "quick" | "named") {
            return Err(format!("{}: mode must be off, quick or named", path.display()));
        }
        let owned = v["owned_tunnels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| Some(Owned { id: o["id"].as_str()?.to_string(), account_id: o["account_id"].as_str()?.to_string(), name: o["name"].as_str()?.to_string() }))
            .collect();
        let out = Settings {
            mode,
            hostname: s("hostname"),
            tunnel_id: s("tunnel_id"),
            tunnel_name: s("tunnel_name"),
            account_id: s("account_id"),
            zone_id: s("zone_id"),
            token: s("token"),
            how: s("how"),
            owned,
            updated_at: s("updated_at"),
            updated_by: s("updated_by"),
        };
        if let Some(t) = &out.token {
            secret(t);
        }
        Ok(out)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let v = json!({
            "mode": self.mode, "hostname": self.hostname, "tunnel_id": self.tunnel_id, "tunnel_name": self.tunnel_name,
            "account_id": self.account_id, "zone_id": self.zone_id, "token": self.token, "how": self.how,
            "owned_tunnels": self.owned.iter().map(|o| json!({"id": o.id, "account_id": o.account_id, "name": o.name})).collect::<Vec<_>>(),
            "updated_at": self.updated_at, "updated_by": self.updated_by,
        });
        write_private(path, &serde_json::to_string_pretty(&v).unwrap_or_default())
    }

    /// What cloudflared should run, by these settings.
    pub fn tunnel_mode(&self) -> Option<Mode> {
        match self.mode.as_str() {
            "quick" => Some(Mode::Quick),
            "named" => self.token.as_deref().and_then(|t| Mode::parse(t).ok().flatten()).filter(|m| matches!(m, Mode::Named(_))),
            _ => None,
        }
    }

    fn touched(mut self, by: &str) -> Settings {
        self.updated_at = Some(keelson_core::now());
        self.updated_by = Some(by.to_string());
        self
    }

    /// Off, keeping the record of the tunnels made here (so `named` can reuse one).
    pub fn off(&self, by: &str) -> Settings {
        Settings { mode: "off".into(), owned: self.owned.clone(), ..Settings::default() }.touched(by)
    }

    pub fn quick(&self, by: &str) -> Settings {
        Settings { mode: "quick".into(), owned: self.owned.clone(), ..Settings::default() }.touched(by)
    }

    /// A named tunnel from a token pasted by the admin.
    pub fn with_token(&self, token: &str, hostname: Option<String>, by: &str) -> Result<Settings, Refusal> {
        match Mode::parse(token) {
            Ok(Some(Mode::Named(t))) => {
                secret(&t);
                if let Some(h) = &hostname {
                    check_hostname(h)?;
                }
                Ok(Settings { mode: "named".into(), token: Some(t), hostname: hostname.map(|h| h.to_ascii_lowercase()), how: Some("token".into()), owned: self.owned.clone(), ..Settings::default() }.touched(by))
            }
            _ => Err((422, "invalid_token", "That is not a tunnel token. Copy the long string after --token from the install command of the tunnel in the Cloudflare dashboard.".into())),
        }
    }
}

/// A hostname such as crm.example.com.
pub fn check_hostname(h: &str) -> Result<(), Refusal> {
    let h = h.trim_end_matches('.');
    let ok = (3..=253).contains(&h.len())
        && h.contains('.')
        && h.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if ok {
        Ok(())
    } else {
        Err((422, "invalid_hostname", format!("`{}` is not an address such as crm.example.com", h)))
    }
}

fn check_tunnel_name(n: &str) -> Result<(), Refusal> {
    if (1..=63).contains(&n.len()) && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        Ok(())
    } else {
        Err((422, "invalid_tunnel_name", "the tunnel name may have letters, digits, - and _ only (at most 63)".into()))
    }
}

fn is_id(s: &str) -> bool {
    s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.chars().enumerate().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

fn enc(v: &str) -> String {
    v.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect()
}

// ------------------------------------------------------------ Cloudflare's API

/// How requests reach Cloudflare's API; tests give a fake one.
pub trait Transport: Send + Sync {
    /// `(status, body)`, or an error when nothing came back.
    fn send(&self, method: &str, url: &str, bearer: &str, body: Option<&Value>) -> Result<(u16, String), String>;
}

/// The real one: Cloudflare's API only, 15 s per request, no redirects.
pub struct Ureq;

impl Ureq {
    pub(crate) fn agent() -> ureq::Agent { ureq::AgentBuilder::new().timeout(Duration::from_secs(15)).redirects(0).build() }
}

impl Transport for Ureq {
    fn send(&self, method: &str, url: &str, bearer: &str, body: Option<&Value>) -> Result<(u16, String), String> {
        if !url.starts_with(&format!("{API}/")) {
            return Err("not Cloudflare's API".into());
        }
        let agent = Self::agent();
        let req = agent.request(method, url).set("Authorization", &format!("Bearer {}", bearer)).set("Content-Type", "application/json");
        let res = match body {
            Some(b) => req.send_string(&b.to_string()),
            None => req.call(),
        };
        let read = |r: ureq::Response| -> (u16, String) {
            let code = r.status();
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::Read::take(r.into_reader(), 2 * 1024 * 1024), &mut s);
            (code, s)
        };
        match res {
            Ok(r) => Ok(read(r)),
            Err(ureq::Error::Status(_, r)) => Ok(read(r)),
            Err(_) => Err("Cloudflare could not be reached".into()),
        }
    }
}

/// One API call: the `result`, and how many pages there are. Errors say what
/// failed in plain words; Cloudflare's own message and the token never leave.
fn cf(t: &dyn Transport, token: &str, method: &str, path: &str, body: Option<&Value>, what: &str) -> Result<(Value, u64), Refusal> {
    let fail = |status: u16| -> Refusal {
        let msg = match status {
            401 | 403 => "Cloudflare refused: the sign-in does not allow this. Sign in to Cloudflare again with an account that can manage the domain's DNS and tunnels.".to_string(),
            429 => "Cloudflare is busy. Wait a moment and try again.".to_string(),
            _ => format!("Cloudflare could not {}. Try again.", what),
        };
        (502, "cloudflare", msg)
    };
    let (status, text) = t.send(method, &format!("{}{}", API, path), token, body).map_err(|_| {
        log(&format!("cannot reach Cloudflare to {}", what));
        fail(0)
    })?;
    let v: Value = serde_json::from_str(&text).map_err(|_| fail(status))?;
    if !(200..300).contains(&status) || v["success"] != json!(true) {
        let codes: Vec<String> = v["errors"].as_array().into_iter().flatten().filter_map(|e| e["code"].as_i64()).map(|c| c.to_string()).collect();
        log(&format!("Cloudflare refused to {} (HTTP {}, codes [{}])", what, status, codes.join(",")));
        return Err(fail(status));
    }
    let pages = v["result_info"]["total_pages"].as_u64().unwrap_or(1);
    Ok((v["result"].clone(), pages))
}

/// What the sign-in certificate grants: an account, the domain approved, and an API token.
#[derive(Clone)]
pub struct Creds {
    pub account_id: String,
    pub zone_id: String,
    pub api_token: String,
}

/// Reads cloudflared's `cert.pem`: only its ARGO TUNNEL TOKEN block (any
/// private key in the file is ignored and not kept).
pub fn decode_cert(pem: &str) -> Result<Creds, String> {
    const BEGIN: &str = "-----BEGIN ARGO TUNNEL TOKEN-----";
    const END: &str = "-----END ARGO TUNNEL TOKEN-----";
    let bad = || "Cloudflare did not return a usable sign-in certificate. Sign in again.".to_string();
    if pem.len() > 65536 || pem.matches(BEGIN).count() != 1 {
        return Err(bad());
    }
    let start = pem.find(BEGIN).ok_or_else(bad)? + BEGIN.len();
    let end = start + pem[start..].find(END).ok_or_else(bad)?;
    let b64: String = pem[start..end].chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = keelson_core::assets::unbase64(&b64).ok_or_else(bad)?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    let (account_id, zone_id, api_token) = (v["accountID"].as_str().unwrap_or(""), v["zoneID"].as_str().unwrap_or(""), v["apiToken"].as_str().unwrap_or(""));
    if !is_id(account_id) || !is_id(zone_id) || !(10..=8192).contains(&api_token.len()) {
        return Err(bad());
    }
    secret(api_token);
    Ok(Creds { account_id: account_id.to_ascii_lowercase(), zone_id: zone_id.to_ascii_lowercase(), api_token: api_token.to_string() })
}

/// A domain the sign-in may use.
#[derive(Debug, Clone, PartialEq)]
pub struct Zone {
    pub id: String,
    pub name: String,
}

/// The domains of the account that are active: at least the one approved at sign-in.
pub fn load_zones(t: &dyn Transport, c: &Creds) -> Result<Vec<Zone>, Refusal> {
    let (z, _) = cf(t, &c.api_token, "GET", &format!("/zones/{}", c.zone_id), None, "read your domain")?;
    if z["account"]["id"].as_str().map(|a| a.eq_ignore_ascii_case(&c.account_id)) != Some(true) {
        return Err((502, "cloudflare", "Cloudflare returned a domain of another account. Sign in again.".into()));
    }
    let mut zones: Vec<Zone> = vec![];
    let mut add = |z: &Value| {
        if let (Some(id), Some(name)) = (z["id"].as_str().filter(|i| is_id(i)), z["name"].as_str()) {
            if z["status"] == "active" && z["account"]["id"].as_str().map(|a| a.eq_ignore_ascii_case(&c.account_id)) == Some(true) && !zones.iter().any(|x| x.id == id) && check_hostname(name).is_ok() {
                zones.push(Zone { id: id.to_ascii_lowercase(), name: name.to_ascii_lowercase() });
            }
        }
    };
    add(&z);
    // the token may be limited to the one domain: then that is the list
    for page in 1..=20 {
        match cf(t, &c.api_token, "GET", &format!("/zones?account.id={}&status=active&per_page=50&page={}", c.account_id, page), None, "list your domains") {
            Ok((list, pages)) => {
                for z in list.as_array().into_iter().flatten() {
                    add(z);
                }
                if page as u64 >= pages {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    zones.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(zones)
}

/// A finished sign-in (`remote-access-signin.json`, owner-only).
#[derive(Clone)]
pub struct SignIn {
    pub creds: Creds,
    pub zones: Vec<Zone>,
    pub at: u64,
}

impl SignIn {
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let v = json!({"account_id": self.creds.account_id, "zone_id": self.creds.zone_id, "api_token": self.creds.api_token, "at": self.at,
            "zones": self.zones.iter().map(|z| json!({"id": z.id, "name": z.name})).collect::<Vec<_>>()});
        write_private(path, &v.to_string())
    }

    /// The saved sign-in, if there is one still fresh enough to use.
    pub fn load(path: &Path) -> Option<SignIn> {
        let text = std::fs::read_to_string(path).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        let at = v["at"].as_u64()?;
        if now_ms().saturating_sub(at) > LOGIN_VALID_MS {
            let dir = path.parent()?;
            if private_dir(dir).is_ok() {
                if let Ok(_guard) = file_lock(&dir.join("remote-access.lock"), false) {
                    if std::fs::read_to_string(path).ok().as_deref() == Some(&text) { let _ = std::fs::remove_file(path); }
                }
            }
            return None;
        }
        let creds = Creds { account_id: v["account_id"].as_str()?.into(), zone_id: v["zone_id"].as_str()?.into(), api_token: v["api_token"].as_str()?.into() };
        secret(&creds.api_token);
        let zones = v["zones"].as_array()?.iter().filter_map(|z| Some(Zone { id: z["id"].as_str()?.into(), name: z["name"].as_str()?.into() })).collect();
        Some(SignIn { creds, zones, at })
    }

    pub fn zone_names(&self) -> Vec<Value> {
        self.zones.iter().map(|z| json!({"id": z.id, "name": z.name})).collect()
    }
}

/// What the setup made: the named tunnel and how to run it.
#[derive(Debug, Clone)]
pub struct Made {
    pub tunnel_id: String,
    pub tunnel_name: String,
    pub hostname: String,
    pub zone_id: String,
    pub account_id: String,
    pub token: String,
}

fn expected_record(r: &Value, hostname: &str, tunnel_id: &str) -> bool {
    let low = |k: &str| r[k].as_str().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
    low("name") == hostname && r["type"] == "CNAME" && low("content") == format!("{}.cfargotunnel.com", tunnel_id) && r["proxied"] == json!(true)
}

/// Makes (or reuses) the named tunnel `tunnel_name`, points `hostname` at
/// this server's `port`, and fetches the token to run it with.
///
/// A DNS record is only ever created, never changed or deleted: when the
/// address already has a record that is not the CNAME of a tunnel made here,
/// nothing is done and the admin is told. `remember` saves each tunnel made,
/// as soon as it exists, so a retry after a failure reuses it.
pub fn provision(t: &dyn Transport, s: &SignIn, owned: &[Owned], hostname: &str, tunnel_name: &str, port: u16, remember: &mut dyn FnMut(Owned) -> Result<(), String>) -> Result<Made, Refusal> {
    let hostname = hostname.trim().trim_end_matches('.').to_ascii_lowercase();
    check_hostname(&hostname)?;
    check_tunnel_name(tunnel_name)?;
    let c = &s.creds;
    let tok = c.api_token.as_str();
    let zone = s
        .zones
        .iter()
        .filter(|z| hostname == z.name || hostname.ends_with(&format!(".{}", z.name)))
        .max_by_key(|z| z.name.len())
        .ok_or_else(|| (422, "unknown_domain", format!("{} is not in a domain this Cloudflare sign-in allows ({}). Choose an address in one of them.", hostname, s.zones.iter().map(|z| z.name.as_str()).collect::<Vec<_>>().join(", "))))?;
    let (z, _) = cf(t, tok, "GET", &format!("/zones/{}", zone.id), None, "check your domain")?;
    if z["status"] != "active" || z["account"]["id"].as_str().map(|a| a.eq_ignore_ascii_case(&c.account_id)) != Some(true) {
        return Err((422, "domain_not_active", format!("{} is not active in this Cloudflare account. Finish its setup in Cloudflare, or choose another domain.", zone.name)));
    }
    let base = format!("/accounts/{}/cfd_tunnel", c.account_id);
    let mut target = owned.iter().find(|o| o.account_id.eq_ignore_ascii_case(&c.account_id) && o.name == tunnel_name).cloned();
    let records_path = format!("/zones/{}/dns_records?name={}&per_page=100", zone.id, enc(&hostname));
    let in_use = || -> Refusal {
        (409, "address_in_use", format!("{} already has a DNS record that this server did not make. It was left unchanged: choose another address, or remove that record in Cloudflare first.", hostname))
    };
    let (records, _) = cf(t, tok, "GET", &records_path, None, "check the address")?;
    let records = records.as_array().cloned().unwrap_or_default();
    if !records.is_empty() && target.as_ref().map(|o| records.iter().any(|r| !expected_record(r, &hostname, &o.id))).unwrap_or(true) {
        return Err(in_use());
    }
    let (same, _) = cf(t, tok, "GET", &format!("{}?name={}&is_deleted=false", base, enc(tunnel_name)), None, "check the tunnel name")?;
    if same.as_array().into_iter().flatten().any(|x| x["name"] == tunnel_name && target.as_ref().map(|o| x["id"].as_str() != Some(o.id.as_str())).unwrap_or(true)) {
        return Err((409, "tunnel_name_in_use", format!("This Cloudflare account already has a tunnel named {} that this server did not make. Choose another tunnel name, or delete the unused tunnel in the Cloudflare dashboard and retry.", tunnel_name)));
    }
    match &target {
        Some(o) => {
            let (x, _) = cf(t, tok, "GET", &format!("{}/{}", base, o.id), None, "check your tunnel")?;
            if x["id"].as_str() != Some(o.id.as_str()) || x["name"] != tunnel_name || !x["deleted_at"].is_null() || x["config_src"] != "cloudflare" {
                return Err((409, "tunnel_changed", "The tunnel made here earlier was changed or deleted in Cloudflare. Choose another tunnel name.".into()));
            }
        }
        None => {
            if owned.len() >= 50 {
                return Err((409, "too_many_tunnels", "This server already made 50 tunnels. Reuse a tunnel name made here.".into()));
            }
            let (x, _) = cf(t, tok, "POST", &base, Some(&json!({"name": tunnel_name, "config_src": "cloudflare"})), "create the tunnel")?;
            let id = x["id"].as_str().filter(|i| is_uuid(i)).map(|i| i.to_ascii_lowercase());
            match id {
                Some(id) => {
                    let o = Owned { id, account_id: c.account_id.clone(), name: tunnel_name.to_string() };
                    remember(o.clone()).map_err(|e| (500, "settings", e))?;
                    if x["name"] != tunnel_name || x["config_src"] != "cloudflare" {
                        return Err((502, "cloudflare", "Cloudflare returned an unexpected tunnel configuration. The tunnel ID was saved; inspect it in the Cloudflare dashboard before retrying.".into()));
                    }
                    log(&format!("made tunnel {} ({})", o.name, o.id));
                    target = Some(o);
                }
                _ => return Err((502, "cloudflare", "Cloudflare could not create the tunnel. Try again.".into())),
            }
        }
    }
    let target = target.expect("a tunnel");
    // again, now that the tunnel exists: never change a record that is not ours
    let (records, _) = cf(t, tok, "GET", &records_path, None, "check the address")?;
    let records = records.as_array().cloned().unwrap_or_default();
    if records.iter().any(|r| !expected_record(r, &hostname, &target.id)) {
        return Err(in_use());
    }
    let (token, _) = cf(t, tok, "GET", &format!("{}/{}/token", base, target.id), None, "prepare the tunnel")?;
    let token = token.as_str().filter(|x| (10..=16384).contains(&x.len())).map(String::from).ok_or((502, "cloudflare", "Cloudflare did not return the tunnel's token. Try again.".to_string()))?;
    secret(&token);
    if records.is_empty() {
        let body = json!({"type": "CNAME", "name": hostname, "content": format!("{}.cfargotunnel.com", target.id), "proxied": true, "ttl": 1});
        let (r, _) = cf(t, tok, "POST", &format!("/zones/{}/dns_records", zone.id), Some(&body), "create the address")?;
        if !expected_record(&r, &hostname, &target.id) {
            return Err((502, "cloudflare", "Cloudflare could not create the address. Try again.".into()));
        }
        log(&format!("made DNS record {} -> tunnel {}", hostname, target.id));
    }
    let ingress = json!({"config": {"ingress": [{"hostname": hostname, "service": format!("http://127.0.0.1:{}", port), "originRequest": {}}, {"service": "http_status:404"}]}});
    cf(t, tok, "PUT", &format!("{}/{}/configurations", base, target.id), Some(&ingress), "connect the address")?;
    Ok(Made { tunnel_id: target.id, tunnel_name: target.name, hostname, zone_id: zone.id.clone(), account_id: c.account_id.clone(), token })
}

// ------------------------------------------------------------ Cloudflare sign-in

/// The approval link in a line of `cloudflared tunnel login` output.
pub fn login_url(line: &str) -> Option<String> {
    const START: &str = "https://dash.cloudflare.com/argotunnel?";
    let i = line.find(START)?;
    let url: String = line[i..].chars().take_while(|c| !c.is_whitespace() && !"<>\"'`".contains(*c)).collect();
    let query = &url[START.len()..];
    (!query.is_empty() && url.len() <= 4096 && query.chars().all(|c| c.is_ascii_alphanumeric() || "-._~%=&+/:".contains(c))).then_some(url)
}

type Slot = Arc<Mutex<Option<Child>>>;

/// Every sign-in's cloudflared, so stopping the server ends them.
static LOGINS: Mutex<Vec<std::sync::Weak<Mutex<Option<Child>>>>> = Mutex::new(Vec::new());

fn end(slot: &Mutex<Option<Child>>) {
    if let Some(mut c) = lock(slot).take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// Ends every sign-in in progress (the server or the command is stopping).
pub fn kill_login() {
    let all: Vec<Slot> = lock(&LOGINS).iter().filter_map(std::sync::Weak::upgrade).collect();
    for s in all {
        end(&s);
    }
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).expect("OS randomness unavailable");
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

/// Removes sign-in folders left behind (a crash during a sign-in leaves a certificate there).
pub fn sweep_login_dirs(root: &Path) {
    if !root.exists() { return; }
    if let Err(e) = private_dir(root) { log(&format!("login cleanup refused: {e}")); return; }
    #[cfg(unix)]
    if let Err(e) = sweep_at(root) { log(&format!("login cleanup refused: {e}")); }

}

// Use openat/unlinkat throughout: neither a root replacement nor a symlink
// inside an abandoned attempt can redirect the cleanup outside its open handle.
#[cfg(unix)]
fn sweep_at(root: &Path) -> Result<(), String> {
    use std::ffi::{CStr, CString};
    use std::io::Read;
    use std::os::unix::{fs::{OpenOptionsExt, MetadataExt}, io::{AsRawFd, FromRawFd}};
    fn entries(f: &std::fs::File) -> Result<Vec<CString>, String> {
        unsafe {
            let fd = libc::dup(f.as_raw_fd());
            if fd < 0 { return Err(std::io::Error::last_os_error().to_string()); }
            let d = libc::fdopendir(fd);
            if d.is_null() { libc::close(fd); return Err(std::io::Error::last_os_error().to_string()); }
            let mut names = vec![];
            loop {
                let e = libc::readdir(d);
                if e.is_null() { break; }
                let name = CStr::from_ptr((*e).d_name.as_ptr());
                if name.to_bytes() != b"." && name.to_bytes() != b".." { names.push(name.to_owned()); }
            }
            libc::closedir(d);
            Ok(names)
        }
    }
    fn open(f: &std::fs::File, name: &CStr, directory: bool) -> Result<std::fs::File, String> {
        let fd = unsafe { libc::openat(f.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | if directory { libc::O_DIRECTORY } else { 0 }) };
        if fd < 0 { Err(std::io::Error::last_os_error().to_string()) } else { Ok(unsafe { std::fs::File::from_raw_fd(fd) }) }
    }
    fn trusted(f: &std::fs::File) -> bool {
        f.metadata().map(|m| m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o022 == 0).unwrap_or(false)
    }
    fn empty(f: &std::fs::File) -> Result<(), String> {
        for name in entries(f)? {
            let flags = if let Ok(child) = open(f, &name, true) { empty(&child)?; libc::AT_REMOVEDIR } else { 0 };
            if unsafe { libc::unlinkat(f.as_raw_fd(), name.as_ptr(), flags) } != 0 { return Err(std::io::Error::last_os_error().to_string()); }
        }
        Ok(())
    }
    let root = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(root).map_err(|e| e.to_string())?;
    if !trusted(&root) { return Err("untrusted login root".into()); }
    for name in entries(&root)? {
        if !name.to_bytes().starts_with(b"login-") { continue; }
        let Ok(dir) = open(&root, &name, true) else { continue };
        if !trusted(&dir) { continue; }
        let Ok(marker) = open(&dir, &CString::new("attempt.json").unwrap(), false) else { continue };
        if !marker.metadata().map(|m| m.is_file() && m.uid() == unsafe { libc::geteuid() }).unwrap_or(false) { continue; }
        let mut text = String::new();
        if marker.take(4096).read_to_string(&mut text).is_err() { continue; }
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if v["kind"] != "keelson-login" || v["pid"].as_u64().is_none() || v["at"].as_u64().is_none() { continue; }
        let Ok(f) = open(&dir, &CString::new("attempt.lock").unwrap(), false) else { continue };
        let Ok(_guard) = lock_file(f, true) else { continue };
        empty(&dir)?;
        if unsafe { libc::unlinkat(root.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } != 0 { return Err(std::io::Error::last_os_error().to_string()); }
    }
    Ok(())
}

/// Runs `cloudflared tunnel login` in a folder of its own: its home is that
/// folder, so the certificate lands there, never in the user's ~/.cloudflared,
/// and its PATH is that folder too, so it cannot open a browser itself: the
/// approval link goes to `on_url` instead. Waits for approval (or
/// `cancelled`), reads the certificate, lists the domains, and removes the folder.
pub fn run_login(exe: &Path, root: &Path, t: &dyn Transport, on_url: &dyn Fn(&str), cancelled: &dyn Fn() -> bool) -> Result<SignIn, String> {
    let parent = root.parent().unwrap_or(Path::new("."));
    ensure_dir(parent)?;
    ensure_dir(root)?;
    let root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    let exe = tunnel::find_cloudflared(exe.to_str())?;
    let dir = root.join(format!("login-{}", random_hex(12)));
    let mut b = std::fs::DirBuilder::new();
    b.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    let _attempt = file_lock(&dir.join("attempt.lock"), false)?;
    write_private(&dir.join("attempt.json"), &json!({"kind":"keelson-login", "pid":std::process::id(), "at":now_ms()}).to_string())?;
    let slot: Slot = Arc::new(Mutex::new(None));
    {
        let mut all = lock(&LOGINS);
        all.retain(|w| w.strong_count() > 0);
        all.push(Arc::downgrade(&slot));
    }
    let out = login_in(&exe, &dir, &slot, t, on_url, cancelled);
    end(&slot);
    // only ever the folder made above
    if dir.starts_with(&root) && dir.file_name().map(|n| n.to_string_lossy().starts_with("login-")).unwrap_or(false) {
        let _ = std::fs::remove_dir_all(&dir);
    }
    out
}

fn login_in(exe: &Path, dir: &Path, slot: &Mutex<Option<Child>>, t: &dyn Transport, on_url: &dyn Fn(&str), cancelled: &dyn Fn() -> bool) -> Result<SignIn, String> {
    let mut cmd = Command::new(exe);
    cmd.args(["tunnel", "--config=", "--no-autoupdate", "login"]).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, _) in std::env::vars_os() {
        let low = k.to_string_lossy().to_ascii_lowercase();
        if matches!(low.as_str(), "home" | "userprofile" | "path" | "xdg_config_home") || low.starts_with("tunnel_") {
            cmd.env_remove(&k);
        }
    }
    cmd.env("HOME", dir).env("USERPROFILE", dir).env("PATH", dir);
    let mut child = cmd.spawn().map_err(|e| format!("cannot start {}: {}", exe.display(), e))?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>)].into_iter().flatten() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(pipe).lines().map_while(Result::ok) {
                if let Some(u) = login_url(&line) {
                    let _ = tx.send(u);
                }
            }
        });
    }
    *lock(slot) = Some(child);
    log("Cloudflare sign-in started");
    let started = Instant::now();
    let mut shown = false;
    let status = loop {
        while let Ok(u) = rx.try_recv() {
            if !shown {
                shown = true;
                on_url(&u);
            }
        }
        if cancelled() {
            return Err("the sign-in was cancelled".into());
        }
        if started.elapsed() > LOGIN_TIMEOUT {
            return Err("the sign-in was not approved in time. Start again and approve your domain in Cloudflare.".into());
        }
        let done = match lock(slot).as_mut() {
            Some(c) => c.try_wait().ok().flatten(),
            None => return Err("the sign-in was cancelled".into()),
        };
        if let Some(s) = done {
            break s;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    // a link printed just before it ended
    std::thread::sleep(Duration::from_millis(50));
    while let Ok(u) = rx.try_recv() {
        if !shown {
            shown = true;
            on_url(&u);
        }
    }
    let pem = std::fs::read_to_string(dir.join(".cloudflared").join("cert.pem"));
    let pem = match (status.success(), pem) {
        (true, Ok(p)) => p,
        _ => {
            log("Cloudflare sign-in did not finish");
            return Err("the Cloudflare sign-in was not completed. Start again and approve your domain in Cloudflare.".into());
        }
    };
    let creds = decode_cert(&pem)?;
    let zones = load_zones(t, &creds).map_err(|(_, _, m)| m)?;
    log(&format!("Cloudflare sign-in approved ({} domain(s))", zones.len()));
    Ok(SignIn { creds, zones, at: now_ms() })
}

// ------------------------------------------------------------ the server's manager

#[derive(Default)]
struct Login {
    gen: u64,
    /// idle, waiting (for the link or the approval), approved, failed
    state: &'static str,
    url: Option<String>,
    error: Option<String>,
}

struct Running {
    mode: Mode,
    tunnel: Arc<Tunnel>,
}

struct Inner {
    running: Option<Running>,
    /// Size, time and content hash of the settings file last read.
    seen: Option<(u64, Option<SystemTime>, u64)>,
    settings: Settings,
    settings_error: Option<String>,
    /// Why the tunnel the settings ask for is not running.
    problem: Option<String>,
}

/// Remote access for one `keelson serve`, shared by its request threads.
pub struct Manager {
    pub paths: Paths,
    port: u16,
    dev: bool,
    host: String,
    /// `--trust-proxy` / KEELSON_TRUST_PROXY.
    trust_proxy_flag: bool,
    /// `--tunnel` / KEELSON_TUNNEL: which one, and what it asked for.
    fixed: Option<(String, Option<Mode>)>,
    cloudflared: Option<String>,
    transport: Arc<dyn Transport>,
    inner: Mutex<Inner>,
    login: Arc<Mutex<Login>>,
    /// One change at a time.
    busy: Mutex<()>,
    publication: Mutex<u64>,
    #[cfg(test)]
    login_workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl Manager {
    pub fn new(paths: Paths, port: u16, dev: bool, host: &str, remote: &Remote, transport: Arc<dyn Transport>) -> Arc<Manager> {
        if let Err(e) = paths.cleanup() { log(&e); }
        let fixed = remote.source.clone().map(|s| (s, remote.tunnel.clone()));
        let m = Manager {
            paths,
            port,
            dev,
            host: host.to_string(),
            trust_proxy_flag: remote.trust_proxy,
            fixed,
            cloudflared: remote.cloudflared.clone(),
            transport,
            inner: Mutex::new(Inner { running: None, seen: None, settings: Settings { mode: "off".into(), ..Settings::default() }, settings_error: None, problem: None }),
            login: Arc::new(Mutex::new(Login { state: "idle", ..Login::default() })),
            busy: Mutex::new(()),
            publication: Mutex::new(0),
            #[cfg(test)]
            login_workers: Mutex::new(vec![]),
        };
        Arc::new(m)
    }

    /// Applies what is asked for now, then keeps following the settings file
    /// (changed here or by `keelson remote-access`) and writes the state file.
    pub fn start(self: &Arc<Self>) {
        tunnel::on_stop(kill_login);
        self.reconcile(true);
        self.write_state();
        let me = self.clone();
        std::thread::spawn(move || {
            let mut n = 0u64;
            loop {
                std::thread::sleep(Duration::from_secs(2));
                me.reconcile(false);
                n += 1;
                if n.is_multiple_of(2) {
                    me.write_state();
                }
            }
        });
    }

    /// The client address from the tunnel's headers is used while a tunnel runs.
    pub fn trust_proxy(&self) -> bool {
        self.trust_proxy_flag || lock(&self.inner).running.is_some()
    }

    fn file_sig(&self) -> Option<(u64, Option<SystemTime>, u64)> {
        std::fs::metadata(self.paths.settings()).ok().map(|m| {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            std::fs::read(self.paths.settings()).ok().hash(&mut hash);
            (m.len(), m.modified().ok(), hash.finish())
        })
    }

    /// Reads the settings when they changed (or `force`), and starts, stops or
    /// replaces cloudflared to match.
    pub fn reconcile(&self, force: bool) {
        let prepared = self.paths.cleanup();
        let mut inner = lock(&self.inner);
        let sig = if prepared.is_ok() { self.file_sig() } else { None };
        let changed = force || prepared.is_err() || sig != inner.seen;
        if changed {
            inner.seen = sig;
            match prepared.and_then(|_| Settings::load(&self.paths.settings())) {
                Ok(s) => {
                    inner.settings = s;
                    inner.settings_error = None;
                }
                Err(e) => {
                    log(&e);
                    inner.settings = Settings::default().off("invalid settings");
                    inner.settings_error = Some(e);
                }
            }
        }
        let want = match &self.fixed {
            Some((_, m)) => m.clone(),
            None => inner.settings.tunnel_mode(),
        };
        let want = if self.dev || inner.settings_error.is_some() { None } else { want };
        if inner.running.as_ref().map(|r| &r.mode) == want.as_ref() {
            if want.is_none() {
                inner.problem = None;
            }
            return;
        }
        // it could not start (no cloudflared, wrong host): try again when the settings change
        if !changed && inner.problem.is_some() && inner.running.is_none() {
            return;
        }
        if let Some(r) = inner.running.take() {
            log("stopping cloudflared");
            r.tunnel.stop();
        }
        inner.problem = None;
        let Some(mode) = want else { return };
        if !matches!(self.host.as_str(), "127.0.0.1" | "0.0.0.0") {
            inner.problem = Some(format!("the server listens on {}, but the tunnel points cloudflared at 127.0.0.1; start Keelson with --host 127.0.0.1", self.host));
            return;
        }
        match tunnel::find_cloudflared(self.cloudflared.as_deref()) {
            Ok(exe) => {
                log(&format!("starting cloudflared: {}", mode.describe()));
                inner.running = Some(Running { tunnel: tunnel::start(exe, mode.clone(), self.port), mode });
            }
            Err(e) => {
                log(&e);
                inner.problem = Some(e);
            }
        }
    }

    pub fn status_value(&self) -> Value {
        let inner = lock(&self.inner);
        let s = &inner.settings;
        let (source, mode) = match &self.fixed {
            Some((src, m)) => (src.clone(), m.as_ref().map(|m| if *m == Mode::Quick { "quick" } else { "named" }).unwrap_or("off").to_string()),
            None if s.mode != "off" => ("settings".to_string(), s.mode.clone()),
            None => ("none".to_string(), "off".to_string()),
        };
        let from_settings = self.fixed.is_none();
        let st = inner.running.as_ref().map(|r| r.tunnel.state()).unwrap_or_default();
        let hostname = if from_settings && mode == "named" { s.hostname.clone() } else { None };
        let public_url = match mode.as_str() {
            "quick" => st.url.clone(),
            "named" => hostname.as_ref().map(|h| format!("https://{}", h)),
            _ => None,
        };
        let login = lock(&self.login);
        json!({
            "available": true,
            "mode": mode,
            "source": source,
            "public_url": public_url,
            "hostname": hostname,
            "tunnel_name": if from_settings && mode == "named" { s.tunnel_name.clone() } else { None },
            "tunnel_id": if from_settings && mode == "named" { s.tunnel_id.clone() } else { None },
            "set_up_by": if from_settings && mode == "named" { s.how.clone() } else { None },
            "running": st.running,
            "connected": st.connected,
            "healthy": st.running && st.connected,
            "started_at": st.started_at.map(keelson_core::iso),
            "last_restart": st.last_restart.map(keelson_core::iso),
            "restarts": st.restarts,
            "last_error": st.last_error.as_deref().map(redact),
            "problem": inner.problem.clone().or_else(|| inner.settings_error.clone()).or_else(|| self.dev.then(|| "dev mode: a tunnel is never run".to_string())),
            "dev": self.dev,
            "port": self.port,
            "updated_at": if from_settings { s.updated_at.clone() } else { None },
            "updated_by": if from_settings { s.updated_by.clone() } else { None },
            "settings_file": "remote-access/remote-access.json",
            "signin": login.state,
        })
    }

    /// The state for `keelson remote-access status`, without secrets.
    pub fn write_state(&self) {
        let mut revision = lock(&self.publication);
        *revision += 1;
        let mut v = self.status_value();
        v["revision"] = json!(*revision);
        v["pid"] = json!(std::process::id());
        v["written_at"] = json!(now_ms());
        v["overridden_by"] = json!(self.fixed.as_ref().map(|f| f.0.clone()));
        if let Err(e) = self.paths.prepare().and_then(|_| write_private(&self.paths.state(), &v.to_string())) { log(&format!("state publication failed: {e}")); }
    }

    fn settings_now(&self) -> Result<Settings, Refusal> {
        Settings::load(&self.paths.settings()).map_err(|e| (500, "settings", e))
    }

    fn save(&self, s: &Settings, tx: &Mutation) -> Result<Value, Refusal> {
        tx.commit(|| s.save_preserving_owned(&self.paths.settings())).map_err(|e| (409, "changed", e))?;
        self.reconcile(true);
        self.write_state();
        let mut v = self.status_value();
        v["saved"] = json!(true);
        Ok(v)
    }

    fn cancel_login(&self) {
        let mut l = lock(&self.login);
        l.gen += 1;
        l.state = "idle";
        l.url = None;
        l.error = None;
        // a sign-in running notices within a moment, and ends its cloudflared
    }

    /// Starts a Cloudflare sign-in in the background; returns once the
    /// approval link is known (or after a while, or on failure).
    fn begin_login(&self, tx: Mutation) -> Result<Value, Refusal> {
        let exe = tunnel::find_cloudflared(self.cloudflared.as_deref()).map_err(|e| (503, "cloudflared_missing", e))?;
        self.cancel_login();
        tx.commit(|| { let _ = std::fs::remove_file(self.paths.signin()); Ok(()) }).map_err(|e| (409, "changed", e))?;
        let gen = {
            let mut l = lock(&self.login);
            l.state = "waiting";
            l.gen
        };
        let (login, root, t, signin) = (self.login.clone(), self.paths.login_root(), self.transport.clone(), self.paths.signin());
        let worker = std::thread::spawn(move || {
            let l2 = login.clone();
            let on_url = move |u: &str| {
                let mut l = lock(&l2);
                if l.gen == gen {
                    l.url = Some(u.to_string());
                }
            };
            let l3 = login.clone();
            let cancelled = move || lock(&l3).gen != gen;
            let r = run_login(&exe, &root, t.as_ref(), &on_url, &cancelled);
            let mut l = lock(&login);
            if l.gen == gen {
                let r = r.and_then(|s| tx.commit(|| s.save(&signin)));
                match r {
                    Ok(_) => {
                        l.state = "approved";
                        l.url = None;
                    }
                    Err(e) => {
                        l.state = "failed";
                        l.url = None;
                        l.error = Some(redact(&e));
                    }
                }
            }
        });
        #[cfg(test)]
        lock(&self.login_workers).push(worker);
        #[cfg(not(test))]
        drop(worker);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(20) {
            {
                let l = lock(&self.login);
                if l.gen != gen || l.url.is_some() || l.state != "waiting" {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(self.login_value())
    }

    #[cfg(test)]
    pub(crate) fn wait_for_login_workers(&self) {
        for worker in std::mem::take(&mut *lock(&self.login_workers)) { worker.join().unwrap(); }
    }

    fn login_value(&self) -> Value {
        let l = lock(&self.login);
        let signin = if l.state == "approved" || l.state == "idle" { SignIn::load(&self.paths.signin()) } else { None };
        let state = match (l.state, &signin) {
            ("idle", Some(_)) => "approved",
            ("approved", None) => "idle",
            (s, _) => s,
        };
        json!({
            "state": state,
            "approval_url": l.url,
            "error": l.error,
            "zones": signin.as_ref().map(|s| s.zone_names()).unwrap_or_default(),
            "note": match state {
                "waiting" if l.url.is_some() => "Open the approval link, sign in to Cloudflare and choose the domain to use. This page updates when it is approved.",
                "waiting" => "Starting the Cloudflare sign-in ...",
                "approved" => "Signed in to Cloudflare. Choose the address and a tunnel name, then create and connect.",
                "failed" => "The sign-in did not finish. Start it again.",
                _ => "Not signed in to Cloudflare.",
            },
        })
    }

    fn create_named(&self, body: &Value, by: &str, tx: &Mutation) -> Result<Value, Refusal> {
        let hostname = body["hostname"].as_str().unwrap_or("").trim().to_string();
        let name = body["tunnel_name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or("keelson").to_string();
        if hostname.is_empty() {
            return Err((422, "invalid_hostname", "give the address to use, e.g. crm.example.com".into()));
        }
        let signin = SignIn::load(&self.paths.signin()).ok_or((409, "not_signed_in", "Sign in to Cloudflare first (it is valid for an hour).".to_string()))?;
        let mut settings = self.settings_now()?;
        let owned = settings.owned.clone();
        let made = {
            let mut remember = |o: Owned| -> Result<(), String> {
                settings.owned.push(o.clone());
                remember_owned(&self.paths, o)
            };
            provision(self.transport.as_ref(), &signin, &owned, &hostname, &name, self.port, &mut remember)?
        };
        let s = Settings {
            mode: "named".into(),
            hostname: Some(made.hostname.clone()),
            tunnel_id: Some(made.tunnel_id.clone()),
            tunnel_name: Some(made.tunnel_name.clone()),
            account_id: Some(made.account_id.clone()),
            zone_id: Some(made.zone_id.clone()),
            token: Some(made.token.clone()),
            how: Some("setup".into()),
            owned: settings.owned.clone(),
            ..Settings::default()
        }
        .touched(by);
        let v = self.save(&s, tx)?;
        // the sign-in is used up: its API token is not kept
        tx.commit(|| { let _ = std::fs::remove_file(self.paths.signin()); Ok(()) }).map_err(|e| (409, "changed", e))?;
        self.cancel_login();
        log(&format!("{} now reaches this server through tunnel {}", made.hostname, made.tunnel_name));
        Ok(v)
    }
}

// ------------------------------------------------------------ read from the files

/// What the running server last wrote, if it is running (its state file is fresh).
pub fn running_state(paths: &Paths) -> Option<Value> {
    paths.prepare().ok()?;
    let v: Value = serde_json::from_str(&std::fs::read_to_string(paths.state()).ok()?).ok()?;
    let at = v["written_at"].as_u64()?;
    (now_ms().saturating_sub(at) <= STATE_FRESH_MS).then_some(v)
}

/// The status from the files alone: the running server's report when there
/// is one, else the saved settings (for `keelson remote-access status` and
/// `keelson mcp`, which run beside the server, not in it).
pub fn offline_status(paths: &Paths) -> Value {
    if let Some(mut v) = running_state(paths) {
        v["settings_file"] = json!("remote-access/remote-access.json");
        v["server_running"] = json!(true);
        return v;
    }
    let (s, err) = match paths.prepare().and_then(|_| Settings::load(&paths.settings())) {
        Ok(s) => (s, None),
        Err(e) => (Settings { mode: "off".into(), ..Settings::default() }, Some(e)),
    };
    let named = s.mode == "named";
    json!({
        "available": true, "server_running": false, "mode": s.mode, "source": if s.mode == "off" { "none" } else { "settings" },
        "public_url": if named { s.hostname.as_ref().map(|h| format!("https://{}", h)) } else { None },
        "hostname": if named { s.hostname.clone() } else { None }, "tunnel_name": if named { s.tunnel_name.clone() } else { None },
        "tunnel_id": if named { s.tunnel_id.clone() } else { None }, "set_up_by": if named { s.how.clone() } else { None },
        "running": false, "connected": false, "healthy": false, "problem": err,
        "updated_at": s.updated_at, "updated_by": s.updated_by, "settings_file": "remote-access/remote-access.json",
        "note": "The server is not running: this is what it will do when it starts (unless started with --tunnel or KEELSON_TUNNEL).",
    })
}

/// Status only, from the files (`keelson mcp`): nothing can be changed through it.
pub struct FromFiles(pub Paths);

impl Host for FromFiles {
    fn status(&self) -> Value {
        offline_status(&self.0)
    }
    fn overridden_by(&self) -> Option<String> {
        running_state(&self.0).and_then(|v| v["overridden_by"].as_str().map(String::from))
    }
    fn login_state(&self) -> Value {
        json!({"state": "idle"})
    }
    fn change(&self, _: &str, _: &Value, _: &str) -> Result<Value, Refusal> {
        Err((403, "local_only", keelson_core::remote_access::LOCAL_ONLY.into()))
    }
}

impl Host for Manager {
    fn status(&self) -> Value {
        self.status_value()
    }

    fn overridden_by(&self) -> Option<String> {
        self.fixed.as_ref().map(|f| f.0.clone())
    }

    fn login_state(&self) -> Value {
        self.login_value()
    }

    fn change(&self, action: &str, body: &Value, by: &str) -> Result<Value, Refusal> {
        if self.dev {
            return Err((409, "dev_mode", "dev mode never runs a tunnel: it lets requests from this machine in without signing in. Use `keelson serve`.".into()));
        }
        let _one = if action == "off" { None } else {
            Some(self.busy.try_lock().map_err(|_| (409, "busy", "another remote-access change is being made; wait for it to finish".into()))?)
        };
        let tx = Mutation::begin(&self.paths).map_err(|e| (409, "changed", e))?;
        match action {
            "login" => self.begin_login(tx),
            "named" => self.create_named(body, by, &tx),
            "quick" => {
                self.cancel_login();
                let s = self.settings_now()?.quick(by);
                log("turned on a temporary address (quick tunnel)");
                self.save(&s, &tx)
            }
            "off" => {
                self.cancel_login();
                tx.commit(|| { let _ = std::fs::remove_file(self.paths.signin()); Ok(()) }).map_err(|e| (409, "changed", e))?;
                let s = Settings::load_for_off(&self.paths.settings()).off(by);
                log("turned remote access off");
                self.save(&s, &tx)
            }
            "token" => {
                let token = body["token"].as_str().unwrap_or("").trim().to_string();
                let hostname = body["hostname"].as_str().map(str::trim).filter(|h| !h.is_empty()).map(String::from);
                let s = self.settings_now()?.with_token(&token, hostname, by)?;
                log("named tunnel set from a pasted token");
                self.save(&s, &tx)
            }
            _ => Err((404, "not_found", "no such remote-access action".into())),
        }
    }
}
