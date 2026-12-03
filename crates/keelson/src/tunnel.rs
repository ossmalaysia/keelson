//! Remote access for `keelson serve`: `--trust-proxy` and `--tunnel`.
//!
//! `--tunnel quick` or `--tunnel <token>` runs Cloudflare's `cloudflared`
//! beside the server, pointed at it on 127.0.0.1, restarts it (with a growing
//! pause) whenever it exits, and stops it when the server stops (Ctrl-C,
//! SIGTERM from launchd/systemd, or the server ending). A tunnel is never on
//! unless asked for, and never in dev mode. It turns `--trust-proxy` on, so the
//! client address cloudflared reports is used for the audit log and the
//! per-address sign-in brake.
use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq)]
pub enum Mode {
    /// A temporary `https://<random>.trycloudflare.com` address, no account needed.
    Quick,
    /// A named tunnel set up in the Cloudflare dashboard, run with its token.
    Named(String),
}

/// Never prints the token.
impl std::fmt::Debug for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Mode::Quick => write!(f, "Quick"),
            Mode::Named(_) => write!(f, "Named(<token>)"),
        }
    }
}

impl Mode {
    /// `quick`, a tunnel token, or off (`""`, `off`, `none`, `0`, `false`).
    pub fn parse(v: &str) -> Result<Option<Mode>, String> {
        let v = v.trim();
        match v {
            "" | "off" | "none" | "0" | "false" => Ok(None),
            "quick" => Ok(Some(Mode::Quick)),
            t if t.starts_with('-') => Err("--tunnel needs a value: `quick`, or the token of a tunnel made in the Cloudflare dashboard".into()),
            t if t.len() >= 32 && t.chars().all(|c| c.is_ascii_alphanumeric() || "+/=-_.".contains(c)) => Ok(Some(Mode::Named(t.to_string()))),
            _ => Err("--tunnel must be `quick`, or a tunnel token (the long string after --token in the dashboard's install command)".into()),
        }
    }

    pub fn describe(&self) -> &'static str {
        match self {
            Mode::Quick => "quick (cloudflared, temporary trycloudflare.com address, printed when ready)",
            Mode::Named(_) => "named (cloudflared with a tunnel token; the address is the one set in the Cloudflare dashboard)",
        }
    }
}

/// What `serve` was asked for about remote access.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Remote {
    pub trust_proxy: bool,
    pub tunnel: Option<Mode>,
    /// Where cloudflared is, when not on PATH.
    pub cloudflared: Option<String>,
    /// What set `tunnel`: `--tunnel` or KEELSON_TUNNEL (even when set to off).
    /// Then the saved remote-access settings are not used.
    pub source: Option<String>,
}

impl Remote {
    /// From the command line, with environment variables as the fallback:
    /// `--trust-proxy` / KEELSON_TRUST_PROXY=1, `--tunnel` / KEELSON_TUNNEL,
    /// `--cloudflared` / KEELSON_CLOUDFLARED. A tunnel implies trust-proxy.
    pub fn from_args(args: &[String], env: impl Fn(&str) -> Option<String>) -> Result<Remote, String> {
        let truthy = |v: Option<String>| v.map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")).unwrap_or(false);
        let mut trust_proxy = args.iter().any(|a| a == "--trust-proxy") || truthy(env("KEELSON_TRUST_PROXY"));
        let mut source = None;
        let tunnel = match args.iter().position(|a| a == "--tunnel") {
            Some(i) => match args.get(i + 1) {
                Some(v) => {
                    source = Some("--tunnel".to_string());
                    Mode::parse(v)?
                }
                None => return Err("--tunnel needs a value: `quick`, or a tunnel token".into()),
            },
            None => {
                let v = env("KEELSON_TUNNEL").unwrap_or_default();
                if !v.trim().is_empty() {
                    source = Some("KEELSON_TUNNEL".to_string());
                }
                Mode::parse(&v)?
            }
        };
        if tunnel.is_some() {
            trust_proxy = true;
        }
        let cloudflared = match args.iter().position(|a| a == "--cloudflared") {
            Some(i) => Some(args.get(i + 1).filter(|v| !v.starts_with("--")).cloned().ok_or("--cloudflared needs the path to the cloudflared program")?),
            None => env("KEELSON_CLOUDFLARED"),
        };
        Ok(Remote { trust_proxy, tunnel, cloudflared, source })
    }
}

/// One line saying how this server can be reached, printed at start.
pub fn exposure_summary(host: &str, port: u16, public_url: &str, remote: &Remote) -> String {
    let reach = match host {
        "127.0.0.1" | "localhost" | "::1" => "this machine only",
        "0.0.0.0" | "::" => "every network interface: other devices can connect",
        _ => "that network interface",
    };
    let public = if public_url.is_empty() { "not set (taken from each request's Host and X-Forwarded-Proto)" } else { public_url };
    let trust = if remote.trust_proxy { "on (client address from Cf-Connecting-Ip / X-Forwarded-For, for connections from this machine only)" } else { "off" };
    let tunnel = remote.tunnel.as_ref().map(Mode::describe).unwrap_or("off");
    format!("keelson: exposure: listening on {}:{} ({}); public URL: {}; trust-proxy: {}; tunnel: {}", host, port, reach, public, trust, tunnel)
}

/// Refuses combinations that would expose the wrong thing.
pub fn check(remote: &Remote, dev: bool, host: &str) -> Result<(), String> {
    if remote.tunnel.is_some() {
        if dev {
            return Err("a tunnel is not allowed in dev mode: dev mode lets requests from this machine in without signing in. Use `keelson serve`.".into());
        }
        if !matches!(host, "127.0.0.1" | "0.0.0.0") {
            return Err(format!("--tunnel points cloudflared at 127.0.0.1, but the server listens on {}; use --host 127.0.0.1", host));
        }
    }
    Ok(())
}

/// cloudflared's command line for `mode`, and environment to add. The token
/// goes in TUNNEL_TOKEN, not the command line, where other users could see it.
pub fn command_line(mode: &Mode, port: u16) -> (Vec<String>, Vec<(String, String)>) {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    match mode {
        Mode::Quick => (s(&["tunnel", "--no-autoupdate", "--url", &format!("http://127.0.0.1:{}", port)]), vec![]),
        Mode::Named(token) => (s(&["tunnel", "--no-autoupdate", "run"]), vec![("TUNNEL_TOKEN".into(), token.clone())]),
    }
}

/// The cloudflared program: `explicit` if given, else the first on PATH or in
/// the usual install folders (a service starts with a short PATH).
pub fn find_cloudflared(explicit: Option<&str>) -> Result<PathBuf, String> {
    if let Some(p) = explicit.filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        if p.is_file() { return std::fs::canonicalize(p).map_err(|e| e.to_string()); }
        if p.components().count() == 1 {
            if let Some(found) = std::env::var_os("PATH").into_iter().flat_map(|v| std::env::split_paths(&v).collect::<Vec<_>>()).map(|d| d.join(&p)).find(|p| p.is_file()) {
                return std::fs::canonicalize(found).map_err(|e| e.to_string());
            }
        }
        return Err(format!("cloudflared not found at {} (from --cloudflared / KEELSON_CLOUDFLARED)", p.display()));
    }
    let name = if cfg!(windows) { "cloudflared.exe" } else { "cloudflared" };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].iter().map(PathBuf::from));
    dirs.iter().map(|d| d.join(name)).find(|p| p.is_file()).and_then(|p| std::fs::canonicalize(p).ok()).ok_or_else(|| {
        "--tunnel needs cloudflared, which was not found on PATH. Install it (macOS: `brew install cloudflared`; others: \
         https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/) or pass --cloudflared /path/to/cloudflared"
            .to_string()
    })
}

/// The quick tunnel's address in a line of cloudflared's output, if there is one.
pub fn parse_quick_url(line: &str) -> Option<String> {
    line.match_indices("https://").find_map(|(i, _)| {
        let rest = &line[i + "https://".len()..];
        let host: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '.').collect();
        let label = host.strip_suffix(".trycloudflare.com")?;
        // `api.trycloudflare.com` is where cloudflared asks for the address, not the address
        (!label.is_empty() && label != "api" && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then(|| format!("https://{}", host))
    })
}

/// What a running tunnel is doing, for the status (nothing secret in it).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// cloudflared is running now.
    pub running: bool,
    /// cloudflared reported a connection to Cloudflare since it last started.
    pub connected: bool,
    /// The quick tunnel's address, once cloudflared printed it.
    pub url: Option<String>,
    /// When this tunnel was started, and when cloudflared was last (re)started (ms since 1970).
    pub started_at: Option<u64>,
    pub last_restart: Option<u64>,
    /// How many times cloudflared had to be started again.
    pub restarts: u32,
    /// The last error cloudflared reported, or why it could not start.
    pub last_error: Option<String>,
}

/// One supervised cloudflared: started by `start`, ended for good by `stop`.
/// The server may run one after another (remote access changed in Settings).
pub struct Tunnel {
    stopping: AtomicBool,
    child: Mutex<Option<Child>>,
    state: Mutex<State>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Every tunnel started, so a signal stops them all; and what else to stop then.
static ALL: Mutex<Vec<Weak<Tunnel>>> = Mutex::new(Vec::new());
static ON_STOP: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Also run `f` when the server stops (e.g. to end a Cloudflare sign-in in progress).
pub fn on_stop(f: fn()) {
    let mut v = lock(&ON_STOP);
    if !v.iter().any(|g| *g as usize == f as usize) {
        v.push(f);
    }
}

impl Tunnel {
    pub fn state(&self) -> State {
        lock(&self.state).clone()
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Stops cloudflared for good and waits for it to end.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        if let Some(mut c) = lock(&self.child).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let mut s = lock(&self.state);
        s.running = false;
        s.connected = false;
    }
}

/// Starts cloudflared and keeps it running until its `stop` (or the server stops).
pub fn start(exe: PathBuf, mode: Mode, port: u16) -> Arc<Tunnel> {
    signals::install();
    let t = Arc::new(Tunnel { stopping: AtomicBool::new(false), child: Mutex::new(None), state: Mutex::new(State { started_at: Some(now_ms()), ..State::default() }) });
    {
        let mut all = lock(&ALL);
        all.retain(|w| w.strong_count() > 0);
        all.push(Arc::downgrade(&t));
    }
    let run = t.clone();
    std::thread::spawn(move || supervise(&run, exe, mode, port));
    t
}

/// Ctrl-C and SIGTERM also stop what `on_stop` registered.
pub fn install_signals() {
    signals::install();
}

/// Stops every cloudflared this server started (the server is stopping).
pub fn stop() {
    for f in lock(&ON_STOP).iter() {
        f();
    }
    let all: Vec<Arc<Tunnel>> = lock(&ALL).iter().filter_map(Weak::upgrade).collect();
    for t in all {
        t.stop();
    }
}

fn supervise(t: &Tunnel, exe: PathBuf, mode: Mode, port: u16) {
    let mut pause = 1u64;
    let mut first = true;
    loop {
        if t.is_stopping() {
            return;
        }
        let (args, env) = command_line(&mode, port);
        let mut cmd = Command::new(&exe);
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        // a token in the environment would turn a quick tunnel into a named one
        cmd.env_remove("TUNNEL_TOKEN");
        cmd.envs(env);
        let started = Instant::now();
        {
            let mut s = lock(&t.state);
            if !first {
                s.restarts += 1;
            }
            s.last_restart = Some(now_ms());
            s.connected = false;
            s.url = None;
        }
        first = false;
        match cmd.spawn() {
            Err(e) => {
                let msg = format!("cannot start {}: {}", exe.display(), e);
                eprintln!("keelson: tunnel: {}", msg);
                lock(&t.state).last_error = Some(msg);
            }
            Ok(mut c) => {
                let stderr = c.stderr.take();
                println!("keelson: tunnel: cloudflared started (pid {})", c.id());
                *lock(&t.child) = Some(c);
                lock(&t.state).running = true;
                // stopped while it was starting: do not leave it running
                if t.is_stopping() {
                    t.stop();
                    return;
                }
                // read everything it writes for as long as it runs: a full pipe would stall it
                let mut tail: std::collections::VecDeque<String> = Default::default();
                for line in stderr.map(|e| std::io::BufReader::new(e).lines()).into_iter().flatten().map_while(Result::ok) {
                    if mode == Mode::Quick {
                        if let Some(url) = parse_quick_url(&line) {
                            println!("keelson: tunnel address: {}   (MCP: {}/mcp)", url, url);
                            println!("         anyone with this address reaches the sign-in page; it changes each time cloudflared restarts");
                            lock(&t.state).url = Some(url);
                        }
                    }
                    if line.contains("Registered tunnel connection") {
                        let mut s = lock(&t.state);
                        if !s.connected {
                            s.connected = true;
                            println!("keelson: tunnel: connected to Cloudflare");
                        }
                    }
                    if line.contains(" ERR ") {
                        eprintln!("cloudflared: {}", line);
                        lock(&t.state).last_error = Some(line.chars().take(300).collect());
                    }
                    tail.push_back(line);
                    if tail.len() > 15 {
                        tail.pop_front();
                    }
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }
                let status = lock(&t.child).take().map(|mut c| c.wait());
                {
                    let mut s = lock(&t.state);
                    s.running = false;
                    s.connected = false;
                }
                if t.is_stopping() {
                    return;
                }
                let how = status.and_then(Result::ok).map(|s| s.to_string()).unwrap_or_else(|| "stopped".into());
                eprintln!("keelson: tunnel: cloudflared stopped ({}); its last output:", how);
                for l in &tail {
                    eprintln!("  {}", l);
                }
                let mut s = lock(&t.state);
                if s.last_error.is_none() {
                    s.last_error = Some(format!("cloudflared stopped ({})", how));
                }
            }
        }
        if started.elapsed() > Duration::from_secs(120) {
            pause = 1;
        }
        eprintln!("keelson: tunnel: restarting cloudflared in {} s", pause);
        for _ in 0..pause * 10 {
            if t.is_stopping() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        pause = (pause * 2).min(60);
    }
}

/// Ctrl-C, SIGTERM (launchd, systemd) and SIGHUP stop cloudflared before the
/// server exits, so no tunnel is left pointing at a stopped server. The
/// handler only notes the signal; a watcher thread does the rest.
#[cfg(unix)]
mod signals {
    use std::sync::atomic::{AtomicI32, Ordering};

    static CAUGHT: AtomicI32 = AtomicI32::new(0);

    extern "C" fn on_signal(sig: libc::c_int) {
        CAUGHT.store(sig, Ordering::SeqCst);
    }

    static ONCE: std::sync::Once = std::sync::Once::new();

    pub fn install() {
        ONCE.call_once(install_now);
    }

    fn install_now() {
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
            unsafe {
                libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
            }
        }
        std::thread::spawn(|| loop {
            let sig = CAUGHT.load(Ordering::SeqCst);
            if sig != 0 {
                eprintln!("keelson: stopping (signal {}); stopping cloudflared", sig);
                super::stop();
                std::process::exit(128 + sig);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        });
    }
}

/// Windows: Ctrl-C reaches cloudflared too (same console); the service stops it with the server.
#[cfg(not(unix))]
mod signals {
    pub fn install() {}
}
