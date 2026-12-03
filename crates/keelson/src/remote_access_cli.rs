//! `keelson remote-access`: the same settings as Settings > Remote access, for
//! an admin or a local agent on the computer running Keelson. It works on the
//! files in the data folder, so it needs no sign-in, only the right to write
//! that folder (as `keelson user` needs the database). A running server picks
//! a change up within seconds; a stopped one uses it when it starts.
use crate::remote_access::{self as ra, Paths, Settings, SignIn};
use serde_json::Value;

fn paths(rest: &[String]) -> Paths {
    let dir = std::env::var("KEELSON_DATA_DIR").ok().filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let in_dir = |file: &str| dir.as_ref().map(|d| d.join(file).to_string_lossy().to_string()).unwrap_or_else(|| file.to_string());
    let contract = crate::opt(rest, "--contract", &in_dir("contract.yaml"));
    Paths::for_server(&contract, &crate::database_target(rest, &in_dir("keelson.db")))
}

fn print_status(v: &Value) {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let running = v["server_running"].as_bool().unwrap_or(true);
    println!("remote access: {}{}", s("mode"), match s("source").as_str() {
        "settings" => " (saved settings)".to_string(),
        "none" | "" => String::new(),
        other => format!(" (set by {} when the server started)", other),
    });
    if !s("public_url").is_empty() {
        println!("  address:   {}   (MCP: {}/mcp)", s("public_url"), s("public_url"));
    } else if s("mode") == "quick" {
        println!("  address:   not known yet (a quick tunnel's address is printed once cloudflared is connected)");
    }
    if !s("tunnel_name").is_empty() {
        println!("  tunnel:    {} ({})", s("tunnel_name"), s("tunnel_id"));
    }
    if running {
        println!("  server:    running; cloudflared {}{}", if v["running"] == true { "running" } else { "not running" }, if v["connected"] == true { ", connected to Cloudflare" } else { "" });
    } else {
        println!("  server:    not running (this is what it will do when it starts)");
    }
    if !s("last_restart").is_empty() {
        println!("  last (re)start: {} ({} restarts)", s("last_restart"), v["restarts"]);
    }
    for k in ["problem", "last_error"] {
        if !s(k).is_empty() {
            println!("  {}: {}", k.replace('_', " "), s(k));
        }
    }
    println!("  settings:  {}", s("settings_file"));
}

/// Refuses a change the running server would ignore (started with --tunnel / KEELSON_TUNNEL).
fn check_not_overridden(p: &Paths) -> Result<(), String> {
    match ra::running_state(p).and_then(|v| v["overridden_by"].as_str().map(String::from)) {
        Some(src) => Err(format!("the running server's remote access is set by {} when it starts; remove it there (and restart Keelson) to manage it with `keelson remote-access`", src)),
        None => Ok(()),
    }
}

fn save(p: &Paths, s: &Settings, tx: &ra::Mutation) -> Result<(), String> {
    tx.commit(|| s.save_preserving_owned(&p.settings()))?;
    let before = ra::running_state(p).and_then(|v| v["written_at"].as_u64());
    if let Some(b) = before {
        // the running server reads the file within a few seconds
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if ra::running_state(p).and_then(|v| v["written_at"].as_u64()).map(|w| w > b + 2_000).unwrap_or(false) {
                break;
            }
        }
    }
    print_status(&ra::offline_status(p));
    Ok(())
}

fn login(p: &Paths, rest: &[String], tx: &ra::Mutation) -> Result<SignIn, String> {
    let exe = crate::tunnel::find_cloudflared(Some(crate::opt(rest, "--cloudflared", &std::env::var("KEELSON_CLOUDFLARED").unwrap_or_default())).as_deref().filter(|x| !x.is_empty()))?;
    tx.commit(|| { let _ = std::fs::remove_file(p.signin()); Ok(()) })?;
    crate::tunnel::on_stop(ra::kill_login);
    crate::tunnel::install_signals();
    let on_url = |u: &str| {
        println!("Open this link, sign in to Cloudflare and choose the domain to use:\n\n  {}\n", u);
        println!("Waiting for the approval (up to 8 minutes) ...");
    };
    let s = ra::run_login(&exe, &p.login_root(), &ra::Ureq, &on_url, &|| false)?;
    tx.commit(|| s.save(&p.signin()))?;
    println!("Signed in to Cloudflare. Domains you can use:");
    for z in &s.zones {
        println!("  {}", z.name);
    }
    Ok(s)
}

fn port(p: &Paths, rest: &[String]) -> u16 {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let given = crate::opt(rest, "--port", "");
    if let Ok(n) = given.parse() {
        return n;
    }
    ra::running_state(p).and_then(|v| v["port"].as_u64()).map(|n| n as u16).or_else(|| env("KEELSON_PORT").or_else(|| env("PORT")).and_then(|v| v.parse().ok())).unwrap_or(8080)
}

fn run(sub: &str, rest: &[String]) -> Result<(), String> {
    let p = paths(rest);
    p.cleanup()?;
    let who = format!("{} (keelson remote-access)", std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_else(|_| "local".into()));
    let mutation = if sub == "status" { None } else { Some(ra::Mutation::begin(&p)?) };
    let tx = mutation.as_ref();
    match sub {
        "status" => {
            let v = ra::offline_status(&p);
            if rest.iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            } else {
                print_status(&v);
            }
            Ok(())
        }
        "login" => {
            check_not_overridden(&p)?;
            login(&p, rest, tx.unwrap())?;
            println!("Next:  keelson remote-access named --hostname <address in one of them> [--name <tunnel name>]");
            Ok(())
        }
        "named" => {
            check_not_overridden(&p)?;
            let hostname = crate::opt(rest, "--hostname", "");
            if hostname.is_empty() || hostname.starts_with("--") {
                return Err("give the address: keelson remote-access named --hostname crm.example.com [--name keelson]".into());
            }
            let name = crate::opt(rest, "--name", "keelson");
            let signin = match SignIn::load(&p.signin()) {
                Some(s) => s,
                None => login(&p, rest, tx.unwrap())?,
            };
            let mut settings = Settings::load(&p.settings())?;
            let owned = settings.owned.clone();
            let made = {
                let mut remember = |o: ra::Owned| -> Result<(), String> {
                    settings.owned.push(o.clone());
                    ra::remember_owned(&p, o)
                };
                ra::provision(&ra::Ureq, &signin, &owned, &hostname, &name, port(&p, rest), &mut remember).map_err(|(_, _, m)| m)?
            };
            let s = Settings {
                mode: "named".into(),
                hostname: Some(made.hostname.clone()),
                tunnel_id: Some(made.tunnel_id),
                tunnel_name: Some(made.tunnel_name),
                account_id: Some(made.account_id),
                zone_id: Some(made.zone_id),
                token: Some(made.token),
                how: Some("setup".into()),
                owned: settings.owned.clone(),
                updated_at: Some(keelson_core::now()),
                updated_by: Some(who),
            };
            tx.unwrap().commit(|| { let _ = std::fs::remove_file(p.signin()); Ok(()) })?;
            println!("Created: https://{} now reaches this server.", made.hostname);
            save(&p, &s, tx.unwrap())
        }
        "quick" => {
            check_not_overridden(&p)?;
            save(&p, &Settings::load(&p.settings())?.quick(&who), tx.unwrap())
        }
        "off" => {
            check_not_overridden(&p)?;
            tx.unwrap().commit(|| { let _ = std::fs::remove_file(p.signin()); Ok(()) })?;
            save(&p, &Settings::load_for_off(&p.settings()).off(&who), tx.unwrap())
        }
        "token" => {
            check_not_overridden(&p)?;
            // never on the command line, where other users and the shell history see it
            let token = match std::env::var("KEELSON_TUNNEL_TOKEN").ok().filter(|t| !t.trim().is_empty()) {
                Some(t) => t,
                None => {
                    eprintln!("Paste the tunnel token (the long string after --token in the Cloudflare dashboard), then press Enter:");
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
                    line
                }
            };
            let hostname = Some(crate::opt(rest, "--hostname", "")).filter(|h| !h.is_empty());
            let s = Settings::load(&p.settings())?.with_token(token.trim(), hostname, &who).map_err(|(_, _, m)| m)?;
            save(&p, &s, tx.unwrap())
        }
        _ => Err(String::new()),
    }
}

pub fn main(rest: &[String]) -> i32 {
    let sub = rest.first().map(|s| s.as_str()).unwrap_or("");
    if !matches!(sub, "status" | "login" | "named" | "quick" | "off" | "token") {
        eprintln!("{}", crate::help::command("remote-access").unwrap_or_default());
        return 2;
    }
    match run(sub, &rest[1..]) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {}", ra::redact(&e));
            1
        }
    }
}
