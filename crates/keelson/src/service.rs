//! Run Keelson as an operating-system service that starts at boot:
//! systemd on Linux, launchd on macOS, the Service Control Manager on Windows.
//! `keelson service install|start|stop|status|uninstall`.
#[allow(unused_imports)]
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Spec {
    pub name: String,
    pub exe: PathBuf,
    pub dir: PathBuf,
    /// Arguments after `serve`: --contract, --db, --host, --port, [--public-url]
    pub serve_args: Vec<String>,
}

fn opt(args: &[String], name: &str, default: &str) -> String {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| default.to_string())
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn spec(args: &[String]) -> Result<Spec, String> {
    let name = opt(args, "--name", "keelson");
    if !valid_name(&name) {
        return Err("--name must be letters, digits, '-' or '_'".into());
    }
    let dir = PathBuf::from(opt(args, "--dir", "."));
    let created = !dir.exists();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    // Under sudo a new folder would belong to root, and the service (which runs
    // as the person who ran sudo) could not write its database there.
    #[cfg(unix)]
    if created {
        if let Some(user) = run_as() {
            run("chown", &[&user, &dir.to_string_lossy()])?;
        }
    }
    #[cfg(not(unix))]
    let _ = created;
    let dir = std::fs::canonicalize(&dir).map_err(|e| format!("cannot resolve {}: {}", dir.display(), e))?;
    let dir = strip_verbatim(dir);
    let exe = strip_verbatim(std::env::current_exe().map_err(|e| e.to_string())?);
    let port = opt(args, "--port", "8080");
    port.parse::<u16>().map_err(|_| "--port must be a number".to_string())?;
    let mut serve_args = vec![
        "--contract".into(),
        dir.join("contract.yaml").to_string_lossy().to_string(),
        "--db".into(),
        dir.join("keelson.db").to_string_lossy().to_string(),
        "--host".into(),
        opt(args, "--host", "127.0.0.1"),
        "--port".into(),
        port,
    ];
    let public = opt(args, "--public-url", "");
    if !public.is_empty() {
        serve_args.push("--public-url".into());
        serve_args.push(public);
    }
    // remote access (see `keelson help serve`); a service has a short PATH, so
    // cloudflared is found now and its full path kept
    if args.iter().any(|a| a == "--trust-proxy") {
        serve_args.push("--trust-proxy".into());
    }
    let tunnel = opt(args, "--tunnel", "");
    if let Some(mode) = crate::tunnel::Mode::parse(&tunnel)? {
        // the service definition is readable by every user, and so is a service's command line
        if let crate::tunnel::Mode::Named(_) = mode {
            return Err("a tunnel token would be readable by every user in the service definition. Install cloudflared as its own service \
                        (`sudo cloudflared service install <token>`, route to http://127.0.0.1:<port>) and this one with --trust-proxy instead"
                .into());
        }
        let exe = crate::tunnel::find_cloudflared(Some(&opt(args, "--cloudflared", "")))?;
        serve_args.extend(["--tunnel".into(), tunnel, "--cloudflared".into(), exe.to_string_lossy().to_string()]);
    }
    if serve_args.iter().any(|a| a.contains('"') || a.contains('\n')) {
        return Err("paths and URLs must not contain quotes or line breaks".into());
    }
    Ok(Spec { name, exe, dir, serve_args })
}

/// Windows canonical paths come back as `\\?\C:\...`; services and people prefer `C:\...`.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

fn run(cmd: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(cmd).args(args).output().map_err(|e| format!("cannot run {}: {}", cmd, e))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        Ok(text)
    } else {
        Err(format!("`{} {}` failed: {}", cmd, args.join(" "), text.trim()))
    }
}

fn port_of(s: &Spec) -> String {
    s.serve_args.iter().position(|a| a == "--port").and_then(|i| s.serve_args.get(i + 1)).cloned().unwrap_or_default()
}

fn installed_note(s: &Spec) {
    println!("installed service `{}`: starts at boot, running now", s.name);
    println!("  data folder : {}", s.dir.display());
    println!("  open        : http://localhost:{}  (create the admin account there first)", port_of(s));
    println!("  setup code  : {}  (only needed to create the admin from another machine)", s.dir.join("keelson-setup-code.txt").display());
    println!("  the program must stay at {}", s.exe.display());
}

pub fn main(args: &[String]) -> i32 {
    let action = args.first().map(|s| s.as_str()).unwrap_or("");
    let name = opt(args, "--name", "keelson");
    if !valid_name(&name) {
        eprintln!("error: --name must be letters, digits, '-' or '_'");
        return 2;
    }
    let result = match action {
        "install" => spec(args).and_then(|s| os::install(&s).map(|_| installed_note(&s))),
        "uninstall" => os::uninstall(&name).map(|_| println!("removed service `{}` (data folder left untouched)", name)),
        "start" => os::start(&name).map(|_| println!("started `{}`", name)),
        "stop" => os::stop(&name).map(|_| println!("stopped `{}`", name)),
        "status" => os::status(&name).map(|t| println!("{}", t.trim())),
        _ => {
            eprintln!("usage: keelson service install [--dir <data folder>] [--port 8080] [--host 127.0.0.1] [--public-url https://...] [--name keelson]");
            eprintln!("       keelson service start|stop|status|uninstall [--name keelson]");
            eprintln!("       (needs administrator rights: sudo on Linux and macOS, an elevated prompt on Windows)");
            return 2;
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {}", e);
            eprintln!("       service commands need administrator rights: use sudo on Linux and macOS, or an elevated prompt on Windows");
            1
        }
    }
}

/// The account the service should run as: the person who invoked sudo, so the
/// data folder stays theirs.
#[cfg(unix)]
fn run_as() -> Option<String> {
    std::env::var("SUDO_USER").ok().filter(|u| !u.is_empty() && u != "root")
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;

    fn unit(name: &str) -> PathBuf {
        Path::new("/etc/systemd/system").join(format!("{}.service", name))
    }

    pub fn install(s: &Spec) -> Result<(), String> {
        let q = |a: &str| format!("\"{}\"", a.replace('\\', "\\\\").replace('%', "%%").replace('$', "$$"));
        let exec = std::iter::once(s.exe.to_string_lossy().to_string()).chain(std::iter::once("serve".to_string())).chain(s.serve_args.iter().cloned()).map(|a| q(&a)).collect::<Vec<_>>().join(" ");
        let user = run_as().map(|u| format!("User={}\n", u)).unwrap_or_default();
        let text = format!(
            "[Unit]\nDescription=Keelson ({name})\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nExecStart={exec}\nWorkingDirectory={dir}\n{user}Restart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=multi-user.target\n",
            name = s.name,
            exec = exec,
            dir = s.dir.display(),
            user = user
        );
        std::fs::write(unit(&s.name), text).map_err(|e| format!("cannot write {}: {}", unit(&s.name).display(), e))?;
        run("systemctl", &["daemon-reload"])?;
        run("systemctl", &["enable", "--now", &format!("{}.service", s.name)]).map(|_| ())
    }
    pub fn uninstall(name: &str) -> Result<(), String> {
        if !unit(name).exists() {
            return Err(format!("no service named `{}` is installed", name));
        }
        let _ = run("systemctl", &["disable", "--now", &format!("{}.service", name)]);
        std::fs::remove_file(unit(name)).map_err(|e| e.to_string())?;
        run("systemctl", &["daemon-reload"]).map(|_| ())
    }
    pub fn start(name: &str) -> Result<(), String> {
        run("systemctl", &["start", &format!("{}.service", name)]).map(|_| ())
    }
    pub fn stop(name: &str) -> Result<(), String> {
        run("systemctl", &["stop", &format!("{}.service", name)]).map(|_| ())
    }
    pub fn status(name: &str) -> Result<String, String> {
        if !unit(name).exists() {
            return Err(format!("no service named `{}` is installed", name));
        }
        let active = Command::new("systemctl").args(["is-active", &format!("{}.service", name)]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        Ok(format!("{}: {}  (logs: journalctl -u {})", name, if active == "active" { "running" } else { &active }, name))
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;

    fn label(name: &str) -> String {
        format!("com.keelson.{}", name)
    }
    fn plist(name: &str) -> PathBuf {
        Path::new("/Library/LaunchDaemons").join(format!("{}.plist", label(name)))
    }
    fn x(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    pub fn install(s: &Spec) -> Result<(), String> {
        let args: String = std::iter::once(s.exe.to_string_lossy().to_string()).chain(std::iter::once("serve".to_string())).chain(s.serve_args.iter().cloned()).map(|a| format!("    <string>{}</string>\n", x(&a))).collect();
        let user = run_as().map(|u| format!("  <key>UserName</key><string>{}</string>\n", x(&u))).unwrap_or_default();
        let log = x(&s.dir.join("keelson.log").to_string_lossy());
        let text = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>{label}</string>\n  <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n  <key>WorkingDirectory</key><string>{dir}</string>\n{user}  <key>RunAtLoad</key><true/>\n  <key>KeepAlive</key><true/>\n  <key>StandardOutPath</key><string>{log}</string>\n  <key>StandardErrorPath</key><string>{log}</string>\n</dict>\n</plist>\n",
            label = label(&s.name),
            args = args,
            dir = x(&s.dir.to_string_lossy()),
            user = user,
            log = log
        );
        if plist(&s.name).exists() {
            let _ = run("launchctl", &["bootout", &format!("system/{}", label(&s.name))]);
        }
        std::fs::write(plist(&s.name), text).map_err(|e| format!("cannot write {}: {}", plist(&s.name).display(), e))?;
        run("launchctl", &["bootstrap", "system", &plist(&s.name).to_string_lossy()]).map(|_| ())
    }
    fn loaded(name: &str) -> bool {
        Command::new("launchctl").args(["print", &format!("system/{}", label(name))]).output().map(|o| o.status.success()).unwrap_or(false)
    }
    pub fn uninstall(name: &str) -> Result<(), String> {
        if !plist(name).exists() {
            return Err(format!("no service named `{}` is installed", name));
        }
        if loaded(name) {
            let _ = run("launchctl", &["bootout", &format!("system/{}", label(name))]);
        }
        std::fs::remove_file(plist(name)).map_err(|e| e.to_string())
    }
    pub fn start(name: &str) -> Result<(), String> {
        if !plist(name).exists() {
            return Err(format!("no service named `{}` is installed", name));
        }
        if loaded(name) {
            return Ok(());
        }
        run("launchctl", &["bootstrap", "system", &plist(name).to_string_lossy()]).map(|_| ())
    }
    pub fn stop(name: &str) -> Result<(), String> {
        if !loaded(name) {
            return Ok(());
        }
        run("launchctl", &["bootout", &format!("system/{}", label(name))]).map(|_| ())
    }
    pub fn status(name: &str) -> Result<String, String> {
        if !plist(name).exists() {
            return Err(format!("no service named `{}` is installed", name));
        }
        Ok(format!("{}: {}  (logs: keelson.log in the data folder)", name, if loaded(name) { "running" } else { "stopped" }))
    }
}

#[cfg(windows)]
mod os {
    use super::*;

    pub fn install(s: &Spec) -> Result<(), String> {
        // The service runs `keelson.exe service-run <name> <serve args>`.
        let q = |a: &str| if a.contains(' ') { format!("\"{}\"", a) } else { a.to_string() };
        let bin = std::iter::once(q(&s.exe.to_string_lossy())).chain(["service-run".to_string(), s.name.clone()]).chain(s.serve_args.iter().map(|a| q(a))).collect::<Vec<_>>().join(" ");
        run("sc.exe", &["create", &s.name, "binPath=", &bin, "start=", "auto", "DisplayName=", &format!("Keelson ({})", s.name)])?;
        let _ = run("sc.exe", &["description", &s.name, "Keelson contract-driven app backend"]);
        let _ = run("sc.exe", &["failure", &s.name, "reset=", "86400", "actions=", "restart/3000/restart/3000/restart/3000"]);
        run("sc.exe", &["start", &s.name]).map(|_| ())
    }
    pub fn uninstall(name: &str) -> Result<(), String> {
        let _ = run("sc.exe", &["stop", name]);
        run("sc.exe", &["delete", name]).map(|_| ())
    }
    pub fn start(name: &str) -> Result<(), String> {
        run("sc.exe", &["start", name]).map(|_| ())
    }
    pub fn stop(name: &str) -> Result<(), String> {
        run("sc.exe", &["stop", name]).map(|_| ())
    }
    pub fn status(name: &str) -> Result<String, String> {
        let t = run("sc.exe", &["query", name])?;
        let state = if t.contains("RUNNING") { "running" } else if t.contains("STOPPED") { "stopped" } else { "changing state" };
        Ok(format!("{}: {}", name, state))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod os {
    use super::*;
    const NO: &str = "service mode is supported on Linux (systemd), macOS (launchd) and Windows";
    pub fn install(_: &Spec) -> Result<(), String> { Err(NO.into()) }
    pub fn uninstall(_: &str) -> Result<(), String> { Err(NO.into()) }
    pub fn start(_: &str) -> Result<(), String> { Err(NO.into()) }
    pub fn stop(_: &str) -> Result<(), String> { Err(NO.into()) }
    pub fn status(_: &str) -> Result<String, String> { Err(NO.into()) }
}

/// Windows only: entry point the Service Control Manager launches.
#[cfg(windows)]
pub fn run_as_windows_service(name: &str) -> i32 {
    use std::ffi::OsString;
    use std::time::Duration;
    use windows_service::service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType};
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::{define_windows_service, service_dispatcher};

    define_windows_service!(ffi_service_main, service_main);

    fn status(state: ServiceState, accept: ServiceControlAccept) -> ServiceStatus {
        ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        }
    }

    fn service_main(_args: Vec<OsString>) {
        // argv of the process: keelson.exe service-run <name> <serve args...>
        let argv: Vec<String> = std::env::args().collect();
        let name = argv.get(2).cloned().unwrap_or_else(|| "keelson".into());
        let serve_args: Vec<String> = argv.iter().skip(3).cloned().collect();
        let (tx, rx) = std::sync::mpsc::channel::<i32>();
        let stop_tx = tx.clone();
        let handle = match service_control_handler::register(&name, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(0);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }) {
            Ok(h) => h,
            Err(_) => return,
        };
        let _ = handle.set_service_status(status(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN));
        // The server blocks, so it runs on its own thread; this thread waits for
        // Windows to ask for a stop (or for the server to exit by itself).
        std::thread::spawn(move || {
            let _ = tx.send(crate::serve_from_args(&serve_args));
        });
        let code = rx.recv().unwrap_or(1);
        crate::live_stream::stop_server();
        // SQLite commits are durable per write, so stopping is just exiting.
        let _ = handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty()));
        std::process::exit(code);
    }

    match service_dispatcher::start(name, ffi_service_main) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: `service-run` is started by Windows, not by hand ({}). Use `keelson service install`.", e);
            1
        }
    }
}
