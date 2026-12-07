//! Using the Cloudflare login of the server itself: whoever installs Keelson
//! runs `wrangler login` once on the server, and Keelson asks Wrangler for a
//! current token (`wrangler auth token --json`) when it needs one. Wrangler
//! renews its own login, so nothing is pasted and no OAuth client is needed.
use crate::backup::Result;
use crate::backup_s3::error;
use serde_json::Value;
use std::{io::Read, path::Path, process::{Command, Stdio}, time::{Duration, Instant}};

/// How long Wrangler may take to answer (it may renew its login over the network).
const WAIT: Duration = Duration::from_secs(60);

/// The Wrangler program: `KEELSON_WRANGLER` (an absolute path when the service's
/// PATH does not have it, as under launchd or systemd), else `wrangler` on PATH.
pub fn command() -> String {
    std::env::var("KEELSON_WRANGLER").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| "wrangler".into())
}

/// Whether the program can be found, without running it.
pub fn available(program: &str) -> bool {
    if program.contains(std::path::MAIN_SEPARATOR) || program.contains('/') { return Path::new(program).is_file(); }
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| {
        dir.join(program).is_file() || (cfg!(windows) && ["cmd", "exe"].iter().any(|ext| dir.join(format!("{program}.{ext}")).is_file()))
    }))
}

/// A current Cloudflare token from Wrangler's login on this server.
pub fn token(program: &str) -> Result<String> {
    let spawn = || Command::new(program).args(["auth", "token", "--json"])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    // "Text file busy" (ETXTBSY) passes once a just-written program is closed everywhere.
    let mut child = (0..3).find_map(|_| match spawn() {
        Err(e) if e.raw_os_error() == Some(26) => { std::thread::sleep(Duration::from_millis(50)); None }
        other => Some(other),
    }).unwrap_or_else(spawn).map_err(|_| error("Wrangler is not installed on this server"))?;
    let stdout = child.stdout.take().ok_or_else(|| error("Wrangler is not installed on this server"))?;
    let reader = std::thread::spawn(move || { let mut out = Vec::new(); let _ = stdout.take(1 << 20).read_to_end(&mut out); out });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < WAIT => std::thread::sleep(Duration::from_millis(50)),
            _ => { let _ = child.kill(); let _ = child.wait(); return Err(error("Wrangler did not answer")); }
        }
    };
    let out = reader.join().unwrap_or_default();
    if !status.success() { return Err(error("run wrangler login on this server first")); }
    parse(&out)
}

/// Wrangler's answer: `{"type":"oauth"|"api_token","token":"..."}`. A global
/// API key (`{"type":"api_key",...}`) cannot call the R2 API as a bearer token.
pub fn parse(out: &[u8]) -> Result<String> {
    let start = out.iter().position(|&b| b == b'{')
        .ok_or_else(|| error("run wrangler login on this server first"))?;
    let v: Value = serde_json::from_slice(&out[start..]).map_err(|_| error("run wrangler login on this server first"))?;
    match v["type"].as_str() {
        Some("oauth" | "api_token") => {}
        Some("api_key") => return Err(error("Wrangler uses a global API key; run wrangler login or set an API token")),
        _ => return Err(error("run wrangler login on this server first")),
    }
    let token = v["token"].as_str().unwrap_or("");
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) { return Err(error("run wrangler login on this server first")); }
    Ok(token.into())
}
