//! Private settings, scheduled copies and public status for the native host.
use crate::{backup::{self, detail, detailed_error, error, fixed_message, remap, Provider}, backup_s3::{Credentials, S3}, remote_access};
use keelson_core::{backups::Host, remote_access::Refusal};
use serde_json::{json, Value};
use std::{fs, io::{self, Read}, path::{Path, PathBuf}, sync::{Arc, Condvar, Mutex, PoisonError}, thread, time::{Duration, Instant}};

const CACHE_TTL: Duration = Duration::from_secs(300);
const LIST_ERROR: &str = "Cannot list backups. Check the provider connection.";

fn refusal(err: io::Error) -> Refusal {
    let message = err.to_string();
    // Only our fixed messages may reach a client, never a transport or filesystem error.
    let safe = ["cannot write backup folder", "cannot read backup folder", "cannot delete from backup folder",
        "cannot write to backup bucket", "cannot read from backup bucket", "cannot delete from backup bucket",
        "time must be HH:MM", "retention must be a positive number", "a backup is running", "set up backups first",
        "invalid backup settings", "unknown backup setting", "invalid S3 settings", "invalid storage endpoint",
        "invalid account", "choose a backup provider", "recovery keys are generated here",
        "Cloudflare sign-in is not set up on this server", "sign in to Cloudflare first", "sign in to Cloudflare again",
        "this sign-in has expired; start again", "sign-in was not completed", "the provider refused the sign-in",
        "sign in again: the provider refused to renew access", "sign in again: no refresh token was granted",
        "invalid sign-in address", "Wrangler is not installed on this server", "Wrangler did not answer",
        "run wrangler login on this server first", "Wrangler uses a global API key; run wrangler login or set an API token", "too many sign-ins in progress; try again in a few minutes",
        "backup is over 300 MB, the most a Cloudflare sign-in can upload; connect with a Cloudflare API token instead"];
    (400, "backup_failed", if safe.contains(&message.as_str()) { message } else {
        "Backup operation failed. Check the saved provider settings and local file permissions.".into()
    })
}
fn read(path: &Path) -> io::Result<Option<Value>> {
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(error("cannot read backup state")),
    };
    if !m.is_file() || m.file_type().is_symlink() { return Err(error("backup state must be a regular file")); }
    #[cfg(unix)] {
        use std::os::unix::fs::MetadataExt;
        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 { return Err(error("backup state must be private")); }
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.custom_flags(libc::O_NOFOLLOW); }
    let mut file = options.open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes).map(Some).map_err(|_| error("invalid backup state"))
}
fn save(path: &Path, value: &Value) -> io::Result<()> {
    remote_access::write_private(path, &serde_json::to_string(value)?).map_err(|_| error("cannot save backup state"))
}
#[derive(Clone)]
pub(crate) struct Settings {
    provider: String, path: String, endpoint: String, region: String, bucket: String,
    account: String, access_key: String, secret_key: String, token: String,
    /// R2 only: `token` (a pasted API token, S3 API) or `signin` (Cloudflare sign-in, REST API)
    auth: String,
    path_style: bool, enabled: bool, time: String, keep: usize, recovery_key: String,
    enabled_at: u64,
}
impl Default for Settings {
    fn default() -> Self {
        Self { provider: "folder".into(), path: String::new(), endpoint: String::new(), region: "auto".into(), bucket: String::new(), account: String::new(), access_key: String::new(), secret_key: String::new(), token: String::new(), auth: "token".into(), path_style: false, enabled: false, time: "02:00".into(), keep: 30, recovery_key: String::new(), enabled_at: 0 }
    }
}
impl Settings {
    fn parse(v: Value) -> io::Result<Self> {
        let mut s = Self::default();
        for (k, v) in v.as_object().ok_or_else(|| error("invalid backup settings"))? {
            match k.as_str() {
                "provider" => s.provider = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "path" => s.path = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "endpoint" => s.endpoint = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "region" => s.region = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "bucket" => s.bucket = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "account" => s.account = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "access_key" => s.access_key = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "secret_key" => s.secret_key = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "token" => s.token = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "auth" => s.auth = v.as_str().filter(|a| matches!(*a, "token" | "signin" | "wrangler")).ok_or_else(|| error("invalid backup settings"))?.into(),
                "time" => s.time = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "recovery_key" => s.recovery_key = v.as_str().ok_or_else(|| error("invalid backup settings"))?.into(),
                "path_style" => s.path_style = v.as_bool().ok_or_else(|| error("invalid backup settings"))?,
                "enabled" => s.enabled = v.as_bool().ok_or_else(|| error("invalid backup settings"))?,
                "keep" => s.keep = v.as_u64().ok_or_else(|| error("invalid backup settings"))? as _,
                "enabled_at" => s.enabled_at = v.as_u64().ok_or_else(|| error("invalid backup settings"))? as _,
                _ => return Err(error("unknown backup setting")),
            }
        }
        Ok(s)
    }
    fn value(&self) -> Value { json!({"provider": self.provider, "path": self.path, "endpoint": self.endpoint, "region": self.region, "bucket": self.bucket, "account": self.account, "access_key": self.access_key, "secret_key": self.secret_key, "token": self.token, "auth": self.auth, "time": self.time, "recovery_key": self.recovery_key, "path_style": self.path_style, "enabled": self.enabled, "keep": self.keep, "enabled_at": self.enabled_at}) }

    fn provider(&self, manager: &Manager) -> io::Result<Box<dyn Provider + Send>> {
        match self.provider.as_str() {
            "folder" if !self.path.is_empty() => Ok(Box::new(backup::Folder(self.path.clone().into()))),
            "r2" if self.auth == "signin" => Ok(Box::new(crate::backup_r2::Rest::new(self.account.clone(), self.bucket.clone(), signed_in_token(manager.root.clone()))?)),
            "r2" if self.auth == "wrangler" => Ok(Box::new(crate::backup_r2::Rest::new(self.account.clone(), self.bucket.clone(), cached_wrangler_token(manager.wrangler.clone(), manager.wrangler_cache.clone()))?)),
            "s3" | "r2" => Ok(Box::new(S3::new(self.endpoint.clone(), self.region.clone(), self.bucket.clone(), Credentials { access: self.access_key.clone(), secret: self.secret_key.clone() }, self.path_style)?)),
            _ => Err(error("choose a backup provider")),
        }
    }
    fn public(&self) -> Value {
        json!({"provider": self.provider, "path": self.path, "endpoint": self.endpoint, "region": self.region,
            "bucket": self.bucket, "account": self.account, "auth": self.auth, "path_style": self.path_style, "enabled": self.enabled,
            "time": self.time, "keep": self.keep})
    }
    fn minute(&self) -> io::Result<u64> {
        let b = self.time.as_bytes();
        if b.len() != 5 || b[2] != b':' || ![b[0], b[1], b[3], b[4]].iter().all(u8::is_ascii_digit) { return Err(error("time must be HH:MM")); }
        let h = (b[0] - b'0') as u64 * 10 + (b[1] - b'0') as u64;
        let m = (b[3] - b'0') as u64 * 10 + (b[4] - b'0') as u64;
        if h > 23 || m > 59 { return Err(error("time must be HH:MM")); }
        Ok(h * 60 + m)
    }
}
#[derive(Default)]
struct Status {
    last_attempt: Option<String>, last_success: Option<String>, last_error: Option<String>,
    size: u64, duration_ms: u64, next_run: Option<String>, success_ms: Option<u64>,
    runs: Vec<Value>, pending_notification: Option<String>,
    failures: u32, retry_at: Option<u64>, outage: bool, attempt_ms: Option<u64>, notification_seq: u64,
}
impl Status {
    fn parse(v: Value) -> io::Result<Self> {
        let last_error: Option<String> = serde_json::from_value(v["last_error"].clone()).map_err(|_| error("invalid backup status"))?;
        let outage = last_error.as_deref().is_some_and(|err| err != INTERRUPTED);
        Ok(Self {
            last_attempt: serde_json::from_value(v["last_attempt"].clone()).map_err(|_| error("invalid backup status"))?,
            last_success: serde_json::from_value(v["last_success"].clone()).map_err(|_| error("invalid backup status"))?,
            last_error,
            size: serde_json::from_value(v["size"].clone()).map_err(|_| error("invalid backup status"))?,
            duration_ms: serde_json::from_value(v["duration_ms"].clone()).map_err(|_| error("invalid backup status"))?,
            next_run: serde_json::from_value(v["next_run"].clone()).map_err(|_| error("invalid backup status"))?,
            success_ms: serde_json::from_value(v["success_ms"].clone()).map_err(|_| error("invalid backup status"))?,
            runs: serde_json::from_value(v["runs"].clone()).map_err(|_| error("invalid backup status"))?,
            pending_notification: serde_json::from_value(v["pending_notification"].clone()).map_err(|_| error("invalid backup status"))?,
            failures: serde_json::from_value::<Option<_>>(v["failures"].clone()).map_err(|_| error("invalid backup status"))?.unwrap_or_default(),
            retry_at: serde_json::from_value(v["retry_at"].clone()).map_err(|_| error("invalid backup status"))?,
            outage: serde_json::from_value::<Option<_>>(v["outage"].clone()).map_err(|_| error("invalid backup status"))?.unwrap_or(outage),
            attempt_ms: serde_json::from_value(v["attempt_ms"].clone()).map_err(|_| error("invalid backup status"))?,
            notification_seq: serde_json::from_value::<Option<_>>(v["notification_seq"].clone()).map_err(|_| error("invalid backup status"))?.unwrap_or_default(),
        })
    }
    fn value(&self) -> Value { json!({"last_attempt": self.last_attempt, "last_success": self.last_success, "last_error": self.last_error, "size": self.size, "duration_ms": self.duration_ms, "next_run": self.next_run, "success_ms": self.success_ms, "runs": self.runs, "pending_notification": self.pending_notification,
        "failures": self.failures, "retry_at": self.retry_at, "outage": self.outage, "attempt_ms": self.attempt_ms, "notification_seq": self.notification_seq}) }
    fn clear_retry(&mut self) { self.failures = 0; self.retry_at = None; }
    fn queue_notification(&mut self, title: &str) {
        self.notification_seq = self.notification_seq.saturating_add(1);
        self.pending_notification = Some(title.into());
    }
    fn fail(&mut self, message: &str) {
        self.last_error = Some(message.into());
        if !self.outage { self.queue_notification("Backup failed"); }
        self.outage = true;
    }
}
const INTERRUPTED: &str = "Backup interrupted before completion.";
const DAY: u64 = 86_400_000;
const MINUTE: u64 = 60_000;
fn local_midnight(now: u64, off_ms: i64) -> u64 {
    ((now as i64 + off_ms).div_euclid(DAY as i64) * DAY as i64 - off_ms).max(0) as u64
}
/// The next run: `s.time` is a time of day in the app's own time zone (`app.timezone`, `off_ms` from UTC).
fn next(s: &Settings, status: &Status, now: u64, off_ms: i64) -> Option<u64> {
    if !s.enabled { return None; }
    if status.retry_at.is_some() { return status.retry_at; }
    let today = local_midnight(now, off_ms);
    let time = s.minute().ok()? * MINUTE;
    if status.success_ms.is_some_and(|last| last >= today) { return Some(today + DAY + time); }
    let yesterday = today.saturating_sub(DAY);
    let missed = today >= DAY && s.enabled_at <= yesterday + time
        && !status.success_ms.is_some_and(|last| last >= yesterday);
    Some(if missed { now } else { (today + time).max(now) })
}
fn begin_retry(s: &Settings, status: &mut Status, now: u64, off_ms: i64) -> io::Result<(u64, u64)> {
    let slot = local_midnight(now, off_ms) + s.minute()? * MINUTE;
    let upcoming = if now < slot { slot } else { slot + DAY };
    // A retry from an earlier slot may be overdue or have been clipped to this slot.
    if status.retry_at.is_some_and(|retry| retry <= upcoming.saturating_sub(DAY)) { status.clear_retry(); }
    status.failures = status.failures.saturating_add(1);
    let delay = [5, 15, 30, 60][status.failures.min(4) as usize - 1] * MINUTE;
    status.retry_at = Some((now + delay).min(upcoming));
    Ok((delay, upcoming))
}
#[derive(Default)]
struct WranglerToken { generation: u64, value: Option<(String, Instant)> }
type WranglerCache = Arc<Mutex<WranglerToken>>;
type Archives = Arc<[(String, u64)]>;
type ArchiveKey = (Value, Vec<Value>);
#[derive(Clone)]
struct ArchiveListing { at: Instant, listed_at: String, items: Archives, failed: bool }
#[derive(Default)]
struct ArchiveCache {
    generation: u64, key: Option<ArchiveKey>, entry: Option<ArchiveListing>, listing: bool,
    #[cfg(test)]
    completed: usize,
    #[cfg(test)]
    started: usize,
}
impl ArchiveCache {
    fn clear(&mut self) {
        self.generation += 1;
        self.key = None;
        self.entry = None;
        self.listing = false;
    }
}
#[derive(Default)]
struct ArchiveLists { cache: Mutex<ArchiveCache>, ready: Condvar }
impl ArchiveLists {
    fn select(&self, cache: &mut ArchiveCache, key: Option<ArchiveKey>) {
        if cache.key != key {
            cache.clear();
            cache.key = key;
            self.ready.notify_all();
        }
    }
    fn begin(self: &Arc<Self>, cache: &mut ArchiveCache) -> ArchiveFetch {
        cache.listing = true;
        #[cfg(test)]
        { cache.started += 1; }
        ArchiveFetch { lists: self.clone(), generation: Some(cache.generation) }
    }
}
struct ArchiveFetch { lists: Arc<ArchiveLists>, generation: Option<u64> }
impl ArchiveFetch {
    fn list(mut self, provider: io::Result<Box<dyn Provider + Send>>, wrangler: &WranglerCache) -> Option<io::Result<ArchiveListing>> {
        let items = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| provider.and_then(|p| p.list())))
            .unwrap_or_else(|_| Err(error("backup listing panicked")));
        let result = items.map(|items| ArchiveListing {
            at: Instant::now(), listed_at: keelson_core::now(), items: items.into(), failed: false,
        }).inspect_err(|_| forget_wrangler_token(wrangler));
        self.finish(Some(&result)).then_some(result)
    }
    fn finish(&mut self, result: Option<&io::Result<ArchiveListing>>) -> bool {
        let Some(generation) = self.generation.take() else { return false; };
        let mut cache = self.lists.cache.lock().unwrap_or_else(PoisonError::into_inner);
        // A clear or key change can let a new listing start before this one finishes.
        let current = cache.generation == generation;
        if current {
            cache.listing = false;
            match result {
                Some(Ok(entry)) => cache.entry = Some(entry.clone()),
                Some(Err(_)) => { if let Some(entry) = &mut cache.entry { entry.failed = true; } }
                None => {}
            }
        }
        #[cfg(test)]
        { cache.completed += 1; }
        self.lists.ready.notify_all();
        current
    }
}
impl Drop for ArchiveFetch { fn drop(&mut self) { self.finish(None); } }

fn spawn_backup_thread(f: impl FnOnce() + Send + 'static) -> io::Result<thread::JoinHandle<()>> {
    #[cfg(test)]
    let f = crate::backup_s3::Http::inherit_stub(f);
    thread::Builder::new().spawn(f)
}
fn forget_wrangler_token(cache: &WranglerCache) {
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    cache.generation += 1;
    cache.value = None;
}

/// `wrangler` is the Wrangler program for the server's own Cloudflare login.
pub struct Manager {
    root: PathBuf, db: String, contract: String, signins: crate::signin::Signins, wrangler: String,
    wrangler_cache: WranglerCache, archives: Arc<ArchiveLists>,
}
impl Manager {
    pub fn new(contract: &str, db: &str) -> Arc<Self> { Self::with_wrangler(contract, db, crate::wrangler::command()) }
    pub(crate) fn with_wrangler(contract: &str, db: &str, wrangler: String) -> Arc<Self> {
        Arc::new(Self { root: remote_access::Paths::for_server(contract, db).dir.join("backups"), db: db.into(), contract: contract.into(),
            signins: Default::default(), wrangler, wrangler_cache: Default::default(), archives: Default::default() })
    }
    fn prepare(&self) -> io::Result<()> {
        let parent = self.root.parent().unwrap_or(Path::new("."));
        let m = fs::symlink_metadata(parent)?;
        if !m.is_dir() || m.file_type().is_symlink() { return Err(error("data directory must not be a symlink")); }
        #[cfg(unix)] {
            use std::os::unix::fs::MetadataExt;
            if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o002 != 0 { return Err(error("data directory must be owned by us and not world-writable")); }
        }
        // The same checked private directory and atomic writes as remote access.
        remote_access::ensure_dir(&self.root).map_err(|_| error("cannot prepare private backups directory"))
    }
    fn run_lock(&self) -> io::Result<fs::File> {
        let file = remote_access::file_lock(&self.root.join("run.lock"), true).map_err(|_| error("a backup is running"))?;
        #[cfg(not(unix))]
        file.try_lock().map_err(|_| error("a backup is running"))?;
        Ok(file)
    }
    fn settings(&self) -> io::Result<Option<Settings>> { read(&self.root.join("settings.json"))?.map(Settings::parse).transpose() }
    fn state(&self) -> io::Result<Status> { Ok(read(&self.root.join("status.json"))?.map(Status::parse).transpose()?.unwrap_or_default()) }
    fn write_status(&self, state: &Status) -> io::Result<()> { save(&self.root.join("status.json"), &state.value()) }
    pub(crate) fn saved_provider(&self) -> io::Result<Box<dyn Provider>> {
        self.prepare()?;
        Ok(self.settings()?.ok_or_else(|| error("set up backups first"))?.provider(self)?)
    }
    fn clear_wrangler_token(&self) { forget_wrangler_token(&self.wrangler_cache); }
    fn clear_archives(&self) {
        self.archives.cache.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.archives.ready.notify_all();
    }
    fn warm_archives(&self) -> io::Result<()> {
        self.prepare()?;
        let mut cache = self.archives.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(settings) = self.settings()? else { return Ok(()); };
        self.archives.select(&mut cache, Some((settings.public(), self.state()?.runs)));
        if cache.entry.is_some() || cache.listing { return Ok(()); }
        let fetch = self.archives.begin(&mut cache);
        drop(cache);
        let provider = settings.provider(self);
        drop(settings);
        let _ = fetch.list(provider, &self.wrangler_cache);
        Ok(())
    }
    pub(crate) fn warm_in_background(self: &Arc<Self>) {
        if crate::backends::is_postgres_url(&self.db) || !self.root.join("settings.json").exists() { return; }
        let manager = self.clone();
        let _ = spawn_backup_thread(move || { let _ = manager.warm_archives(); });
    }
    #[cfg(test)]
    pub(crate) fn age_archive_list(&self) {
        let mut cache = self.archives.cache.lock().unwrap();
        cache.entry.as_mut().unwrap().at = Instant::now() - CACHE_TTL - Duration::from_secs(1);
    }
    #[cfg(test)]
    pub(crate) fn wait_for_archive_listings(&self, completed: usize) -> usize {
        let cache = self.archives.cache.lock().unwrap();
        let (cache, _) = self.archives.ready.wait_timeout_while(cache, Duration::from_secs(5), |cache| cache.completed < completed).unwrap();
        assert!(cache.completed >= completed, "timed out waiting for archive listings");
        cache.started
    }
    /// The app's time zone (`app.timezone`, a fixed offset) in milliseconds from UTC; UTC when unreadable.
    fn offset_ms(&self) -> i64 {
        fs::read(&self.contract).ok().and_then(|b| serde_yaml::from_slice::<Value>(&b).ok())
            .and_then(|c| keelson_core::timezone_offset(&c).ok()).unwrap_or(0) as i64 * 60_000
    }
    fn app(&self) -> io::Result<String> {
        let value: Value = serde_yaml::from_slice(&fs::read(&self.contract)?).map_err(|_| error("cannot read contract"))?;
        Ok(crate::backup_cli::app_name(&value)?.into())
    }
    /// R2 keys for the saved settings: none with a sign-in, derived from a new pasted token, or kept.
    fn r2_credentials(&self, s: &mut Settings, old: Option<&Settings>) -> io::Result<()> {
        if s.provider == "r2" && (s.auth == "signin" || s.auth == "wrangler") {
            // A sign-in (ours or Wrangler's) replaces any pasted token: keep no key that is no longer used.
            if s.auth == "signin" && read(&self.root.join(SIGNIN_FILE))?.is_none() { return Err(error("sign in to Cloudflare first")); }
            if s.auth == "wrangler" { crate::wrangler::token(&self.wrangler)?; }
            if s.account.len() != 32 || !s.account.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(error("invalid account")); }
            s.token.clear(); s.access_key.clear(); s.secret_key.clear();
        } else if s.provider == "r2" && !old.is_some_and(|o| o.provider == "r2" && o.auth == "token" && o.token == s.token && o.account == s.account) {
            let cf = crate::backup_r2::Cloudflare::new(s.token.clone());
            let id = cf.verify()?;
            let credentials = crate::backup_r2::credentials(&id, &s.token);
            if s.account.len() != 32 || !s.account.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(error("invalid account")); }
            s.access_key = credentials.access; s.secret_key = credentials.secret;
        } else if s.provider == "r2" {
            if let Some(old) = old { s.access_key = old.access_key.clone(); s.secret_key = old.secret_key.clone(); }
        }
        if s.provider != "r2" { s.auth = "token".into(); }
        Ok(())
    }
    fn update(&self, body: &Value) -> io::Result<Value> {
        self.prepare()?;
        let _lock = self.run_lock()?;
        let old = self.settings()?;
        let mut value = old.clone().unwrap_or_default().value();
        let fields = body.as_object().ok_or_else(|| error("settings must be an object"))?;
        for (k, v) in fields {
            if matches!(k.as_str(), "recovery_key" | "enabled_at") { return Err(error("recovery keys are generated here")); }
            if k == "rotate_key" {
                if !v.is_boolean() { return Err(error("invalid backup settings")); }
                continue;
            }
            if matches!(k.as_str(), "token" | "access_key" | "secret_key") && v == "" { continue; }
            value[k] = v.clone();
        }
        let mut s: Settings = Settings::parse(value)?;
        s.minute()?;
        if s.keep == 0 { return Err(error("retention must be a positive number")); }
        if s.enabled && !old.as_ref().is_some_and(|s| s.enabled) { s.enabled_at = keelson_core::unix_millis(); }
        self.r2_credentials(&mut s, old.as_ref())?;
        if s.provider == "r2" {
            s.endpoint = format!("https://{}.r2.cloudflarestorage.com", s.account); s.region = "auto".into(); s.path_style = true;
        }
        s.provider(self)?;
        let generated = old.is_none() || body["rotate_key"] == true;
        if generated { s.recovery_key = backup::key_text(&backup::random()?); }
        let mut status = self.state()?;
        status.clear_retry();
        status.next_run = next(&s, &status, keelson_core::unix_millis(), self.offset_ms()).map(keelson_core::iso);
        self.write_status(&status)?;
        save(&self.root.join("settings.json"), &s.value())?;
        self.clear_wrangler_token();
        self.clear_archives();
        let mut out = json!({"settings": s.public()});
        if generated { out["recovery_key"] = json!(s.recovery_key); }
        Ok(out)
    }
    fn notify(&self, state: &mut Status) -> io::Result<()> {
        let Some(title) = state.pending_notification.as_deref() else { return Ok(()); };
        let db = crate::backends::open(&self.db).map_err(|_| error("cannot notify admins"))?;
        keelson_core::push::ensure(&db).map_err(|_| error("cannot notify admins"))?;
        // A stable id makes retrying delivery safe if writing status failed.
        let mut query = db.prepare("SELECT name FROM _users WHERE role = 'owner'").map_err(|_| error("cannot find backup admins"))?;
        let owners = query.query_map([], |r| r.get::<_, String>(0)).map_err(|_| error("cannot find backup admins"))?
            .collect::<Result<Vec<_>, _>>().map_err(|_| error("cannot find backup admins"))?;
        let at = state.last_attempt.as_deref().unwrap_or("unknown");
        // Keep the original id for pending notifications from older status files.
        let event = if state.notification_seq == 0 { at.into() } else { format!("{at}-{}", state.notification_seq) };
        for name in owners {
            let id = format!("backup-{event}-{title}-{name}");
            db.execute("INSERT INTO _notifications (id, \"user\", title, body, url, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (id) DO NOTHING",
                keelson_core::params![id, name, title, "Open Settings > Backups for details.", "#/Backups", keelson_core::now()]).map_err(|_| error("cannot notify admins"))?;
        }
        state.pending_notification = None;
        self.write_status(state)
    }
    pub(crate) fn run(&self, scheduled: bool) -> io::Result<Value> {
        self.run_once(scheduled)?.unwrap_or_else(|| Ok(json!({"skipped": true})))
    }
    // Once an attempt starts, even a failed run may leave a new archive to list.
    fn run_once(&self, scheduled: bool) -> io::Result<Option<io::Result<Value>>> {
        self.prepare()?;
        let _lock = self.run_lock()?;
        let s = self.settings()?.ok_or_else(|| error("set up backups first"))?;
        let mut status = self.state()?;
        let offset = self.offset_ms();
        if status.last_error.as_deref() == Some(INTERRUPTED) {
            status.fail("Backup was interrupted. Check the server and run again.");
            status.runs.insert(0, json!({"created_at": status.last_attempt, "size": null, "duration_ms": null, "error": status.last_error, "detail": INTERRUPTED}));
            status.runs.truncate(s.keep);
            let now = keelson_core::unix_millis();
            status.next_run = next(&s, &status, now, offset).map(keelson_core::iso);
            self.write_status(&status)?;
            let secs = status.attempt_ms.map_or(0, |start| now.saturating_sub(start) / 1000);
            eprintln!("keelson: backups: run failed after {secs} s: {INTERRUPTED}");
        }
        self.notify(&mut status)?;
        let now = keelson_core::unix_millis();
        if scheduled && !next(&s, &status, now, offset).is_some_and(|t| t <= now) { return Ok(None); }
        let retry = if scheduled { Some(begin_retry(&s, &mut status, now, offset)?) } else { None };
        self.clear_wrangler_token();
        status.attempt_ms = Some(now);
        status.last_attempt = Some(keelson_core::iso(now));
        status.last_error = Some(INTERRUPTED.into());
        status.next_run = next(&s, &status, now, offset).map(keelson_core::iso);
        self.write_status(&status)?;
        let started = Instant::now();
        let result = (|| {
            let provider = s.provider(self)?;
            let result = crate::backup_cli::publish(&self.db, &self.contract, provider.as_ref(), &backup::parse_key(&s.recovery_key)?)?;
            backup::retain(provider.as_ref(), &result.2, s.keep)?;
            Ok::<_, io::Error>(result)
        })();
        let finished = keelson_core::unix_millis();
        status.duration_ms = started.elapsed().as_millis() as u64;
        let failure_detail = match &result {
            Ok((_, size, _)) => {
                status.size = *size; status.success_ms = Some(now); status.last_success = Some(keelson_core::iso(now)); status.last_error = None;
                status.clear_retry();
                if status.outage { status.queue_notification("Backups are working again"); }
                status.outage = false;
                None
            }
            Err(err) => {
                if let Some((delay, slot)) = retry { status.retry_at = Some((finished + delay).min(slot)); }
                status.fail("Backup failed. Check the provider connection and local file permissions.");
                let detail = detail(err).or_else(|| fixed_message(err)).unwrap_or("backup failed; see backup status");
                eprintln!("keelson: backups: run failed after {} s: {detail}", status.duration_ms / 1000);
                Some(detail)
            }
        };
        status.runs.insert(0, json!({"created_at": status.last_attempt, "size": result.as_ref().ok().map(|r| r.1), "duration_ms": status.duration_ms, "error": status.last_error, "detail": failure_detail}));
        status.runs.truncate(s.keep);
        status.next_run = next(&s, &status, finished, offset).map(keelson_core::iso);
        let written = self.write_status(&status);
        self.clear_archives();
        if let Err(err) = written.and_then(|_| self.notify(&mut status)) {
            if let Some(detail) = failure_detail {
                let message = fixed_message(&err).unwrap_or("cannot save backup state");
                return Ok(Some(Err(detailed_error(message, detail.into()))));
            }
            return Err(err);
        }
        Ok(Some(result.map(|(name, size, _)| json!({"name": name, "size": size}))
            .map_err(|err| remap(err, "backup failed; see backup status"))))
    }
    pub fn start(self: &Arc<Self>) {
        if crate::backends::is_postgres_url(&self.db) { return; }
        self.warm_in_background();
        let manager = self.clone();
        let _ = spawn_backup_thread(move || loop {
            let mut wait = MINUTE;
            if manager.root.join("settings.json").exists() {
                let result = manager.run_once(true);
                match result {
                    Err(_) => eprintln!("keelson: backups: could not process the schedule; check Settings > Backups and private state files"),
                    Ok(attempt) => {
                        if attempt.is_some() { manager.warm_in_background(); }
                        if let (Ok(Some(s)), Ok(status)) = (manager.settings(), manager.state()) {
                            let now = keelson_core::unix_millis();
                            if let Some(at) = next(&s, &status, now, manager.offset_ms()) { wait = wait.min(at.saturating_sub(now)); }
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(wait));
        }).expect("cannot start backup scheduler");
    }
    fn status(&self) -> io::Result<Value> {
        self.prepare()?;
        loop {
            // Read the key and select the listing together so requests cannot install snapshots out of order.
            let mut cache = self.archives.cache.lock().unwrap_or_else(PoisonError::into_inner);
            let settings = self.settings()?;
            let state = self.state()?;
            let key = settings.as_ref().map(|s| (s.public(), state.runs.clone()));
            self.archives.select(&mut cache, key);
            let entry = cache.entry.clone();
            if entry.is_none() && cache.listing {
                drop(self.archives.ready.wait(cache).unwrap_or_else(PoisonError::into_inner));
                continue;
            }
            let fetch = (settings.is_some() && !cache.listing && entry.as_ref().is_none_or(|entry| entry.at.elapsed() > CACHE_TTL || entry.failed))
                .then(|| self.archives.begin(&mut cache));
            drop(cache);

            let mut out = self.status_value(settings.as_ref(), &state);
            let Some(s) = settings else { return Ok(out); };
            out["settings"] = s.public();
            let Ok(app) = self.app() else { out["list_error"] = json!(LIST_ERROR); return Ok(out); };
            let listed = if let Some(fetch) = fetch {
                let provider = s.provider(self);
                drop(s);
                if let Some(entry) = entry {
                    let wrangler = self.wrangler_cache.clone();
                    let _ = spawn_backup_thread(move || { let _ = fetch.list(provider, &wrangler); });
                    Ok(entry)
                } else {
                    let Some(listed) = fetch.list(provider, &self.wrangler_cache) else { continue; };
                    listed
                }
            } else {
                Ok(entry.expect("an archive listing was found or requested"))
            };
            match listed {
                Ok(entry) => {
                    out["listed_at"] = json!(entry.listed_at);
                    if entry.failed { out["list_error"] = json!(LIST_ERROR); }
                    out["backups"] = json!(entry.items.iter().filter(|(n, _)| backup::matches_app(n, &app)).map(|(name, size)| {
                        let stamp = &name[name.len()-20..name.len()-5];
                        let date = format!("{}-{}-{}T{}:{}:{}Z", &stamp[..4], &stamp[4..6], &stamp[6..8], &stamp[9..11], &stamp[11..13], &stamp[13..15]);
                        json!({"name": name, "size": size, "created_at": date})
                    }).collect::<Vec<_>>());
                }
                Err(_) => out["list_error"] = json!(LIST_ERROR),
            }
            return Ok(out);
        }
    }
    fn status_value(&self, settings: Option<&Settings>, state: &Status) -> Value {
        let running = self.run_lock().is_err();
        json!({"available": true, "configured": settings.is_some(), "running": running, "status": {
            "last_attempt": state.last_attempt, "last_success": state.last_success, "last_error": if running && state.last_error.as_deref() == Some(INTERRUPTED) { None } else { state.last_error.as_ref() },
            "size": state.size, "duration_ms": state.duration_ms, "runs": state.runs,
            "next_run": settings.and_then(|s| next(s, state, keelson_core::unix_millis(), self.offset_ms())).map(keelson_core::iso)
        }, "token_url": crate::backup_r2::token_url(), "backups": [],
            "cloudflare_signin": {"available": crate::signin::cloudflare().is_some(), "connected": read(&self.root.join(SIGNIN_FILE)).ok().flatten().is_some(),
                "callback_path": crate::signin::CALLBACK},
            "wrangler": {"available": crate::wrangler::available(&self.wrangler)}})
    }
}
impl Host for Manager {
    fn call(&self, action: &str, body: &Value) -> Result<Value, Refusal> {
        if crate::backends::is_postgres_url(&self.db) {
            return if action == "status" { Ok(json!({"available": false, "note": "PostgreSQL backups use the database's own tools."})) }
                else { Err((409, "unavailable", "PostgreSQL backups use the database's own tools.".into())) };
        }
        (|| match action {
            "status" => self.status(),
            "settings" => self.update(body),
            "run" => self.run(false),
            "check" => {
                self.clear_wrangler_token();
                let checked = self.saved_provider().and_then(|p| p.check());
                self.clear_archives();
                checked?;
                Ok(json!({"ok": true}))
            }
            "cloudflare-start" => {
                let client = crate::signin::cloudflare().ok_or_else(|| error("Cloudflare sign-in is not set up on this server"))?;
                let redirect = crate::signin::redirect_for(body["origin"].as_str().unwrap_or(""))?;
                Ok(json!({"url": self.signins.start(&client, redirect, keelson_core::unix_millis())?}))
            }
            "cloudflare-finish" => {
                self.prepare()?;
                let now = keelson_core::unix_millis();
                let (client, grant) = self.signins.finish(&crate::backup_s3::Http::new(), body["state"].as_str().unwrap_or(""), body["code"].as_str().unwrap_or(""), now)?;
                save_signin(&self.root, &client.id, &grant)?;
                self.clear_archives();
                let accounts = crate::backup_r2::Cloudflare::signed_in(grant.access).accounts()?;
                Ok(json!({"accounts": accounts.into_iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>()}))
            }
            "cloudflare-disconnect" => {
                self.prepare()?;
                let path = self.root.join(SIGNIN_FILE);
                if let (Some(client), Some(v)) = (crate::signin::cloudflare(), read(&path)?) {
                    if let Ok(grant) = crate::signin::Grant::parse(&v) { crate::signin::revoke(&crate::backup_s3::Http::new(), &client, &grant); }
                }
                match fs::remove_file(&path) { Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(error("cannot save backup state")), _ => {} }
                self.clear_archives();
                Ok(json!({"ok": true}))
            }
            "verify" | "buckets" | "create-bucket" => {
                let pasted = body["token"].as_str().unwrap_or("");
                // Without a pasted token: the server's Wrangler login when asked for, else our sign-in.
                let token = if body["wrangler"] == json!(true) {
                    crate::wrangler::token(&self.wrangler)?
                } else if pasted.is_empty() && read(&self.root.join(SIGNIN_FILE))?.is_some() {
                    signed_in_token(self.root.clone())()?
                } else { pasted.into() };
                let cf = crate::backup_r2::Cloudflare::new(token);
                let account = body["account"].as_str().unwrap_or("");
                match action {
                    "verify" => { if !pasted.is_empty() { cf.verify()?; } Ok(json!({"accounts": cf.accounts()?.into_iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>()})) }
                    "buckets" => Ok(json!({"buckets": cf.buckets(account)?})),
                    _ => { cf.create_bucket(account, body["bucket"].as_str().unwrap_or(""))?; Ok(json!({"ok": true})) }
                }
            }
            _ => Err(error("unknown backup action")),
        })().map_err(refusal)
    }
}

/// The Cloudflare sign-in, beside the settings: the client it belongs to and its tokens.
const SIGNIN_FILE: &str = "cloudflare.json";
fn save_signin(root: &Path, client_id: &str, grant: &crate::signin::Grant) -> io::Result<()> {
    let mut v = grant.value();
    v["client_id"] = json!(client_id);
    save(&root.join(SIGNIN_FILE), &v)
}
/// A current access token for the saved sign-in, renewed (and the renewal saved
/// before use, since providers rotate refresh tokens) when it is about to expire.
fn signed_in_token(root: PathBuf) -> crate::backup_r2::Token {
    let lock = std::sync::Mutex::new(());
    Box::new(move || {
        let _one = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = root.join(SIGNIN_FILE);
        let v = read(&path)?.ok_or_else(|| error("sign in to Cloudflare first"))?;
        let grant = crate::signin::Grant::parse(&v)?;
        let now = keelson_core::unix_millis();
        if grant.fresh(now) { return Ok(grant.access); }
        let client = crate::signin::cloudflare().ok_or_else(|| error("Cloudflare sign-in is not set up on this server"))?;
        if v["client_id"].as_str() != Some(client.id.as_str()) { return Err(error("sign in to Cloudflare again")); }
        let renewed = crate::signin::refresh(&crate::backup_s3::Http::new(), &client, &grant, now)?;
        save_signin(&root, &client.id, &renewed)?;
        Ok(renewed.access)
    })
}

/// A token from the server's Wrangler login, asked for again after five minutes
/// (Wrangler's own tokens last about an hour and it renews them itself).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn wrangler_token(program: String) -> crate::backup_r2::Token {
    cached_wrangler_token(program, Default::default())
}
fn cached_wrangler_token(program: String, cached: WranglerCache) -> crate::backup_r2::Token {
    Box::new(move || {
        let generation = {
            let mut cached = cached.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((token, at)) = &cached.value { if at.elapsed() < CACHE_TTL { return Ok(token.clone()); } }
            cached.value = None;
            cached.generation
        };
        // Wrangler may renew its login over the network. Let a run proceed independently of warming.
        let token = crate::wrangler::token(&program)?;
        let mut cached = cached.lock().unwrap_or_else(PoisonError::into_inner);
        if cached.generation == generation { cached.value = Some((token.clone(), Instant::now())); }
        Ok(token)
    })
}

#[cfg(test)]
mod schedule_tests {
    use super::*;
    #[test]
    fn the_daily_time_is_in_the_app_time_zone() {
        let now = 1_796_292_000_000u64;
        let s = Settings { enabled: true, time: "02:00".into(), enabled_at: now, ..Settings::default() };
        // today's backup is done (at 2026-12-03 10:00 UTC = 18:00 at +08:00): the next is 02:00 there, 2026-12-03 18:00 UTC
        let st = Status { success_ms: Some(now), ..Status::default() };
        assert_eq!(next(&s, &st, now, 8 * 3_600_000), Some(1_796_320_800_000));
        // with the app in UTC it is 2026-12-04 02:00 UTC
        assert_eq!(next(&s, &st, now, 0), Some(1_796_349_600_000));
    }
}
