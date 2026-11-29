//! `keelson update`: replace this program with the latest (or a chosen)
//! release from GitHub, after checking its SHA-256 checksum and that it runs.
//!
//! Data and the contract are not touched: the database creates any missing
//! tables and indexes when the new program starts.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

const REPO: &str = "ossmalaysia/keelson";
const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;

fn target() -> Option<&'static str> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("x86_64-pc-windows-msvc")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-musl")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("x86_64-apple-darwin")
    } else {
        None
    }
}

/// "v0.0.5" or "0.0.5" -> [0, 0, 5]. Anything after a '-' is ignored.
pub fn parse_version(v: &str) -> Option<Vec<u64>> {
    let core = v.trim().trim_start_matches('v').split('-').next()?;
    core.split('.').map(|p| p.parse().ok()).collect()
}

/// First word of a `sha256sum` line, lower-cased.
pub fn parse_checksum(text: &str) -> Option<String> {
    let s = text.split_whitespace().next()?.to_ascii_lowercase();
    (s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())).then_some(s)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{:02x}", b)).collect()
}

/// The tag GitHub's "latest release" link points at, e.g. "v0.0.5".
fn latest_tag() -> Result<String, String> {
    let agent = ureq::AgentBuilder::new().redirects(0).build();
    let url = format!("https://github.com/{}/releases/latest", REPO);
    let resp = agent.get(&url).call().map_err(|e| format!("cannot reach GitHub: {}", e))?;
    let loc = resp.header("location").ok_or("GitHub did not say which release is the latest")?;
    let tag = loc.rsplit('/').next().unwrap_or("").to_string();
    if parse_version(&tag).is_none() {
        return Err(format!("unexpected latest release link: {}", loc));
    }
    Ok(tag)
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    let resp = ureq::get(url).call().map_err(|e| match e {
        ureq::Error::Status(404, _) => format!("not found: {} (check the version on https://github.com/{}/releases)", url, REPO),
        ureq::Error::Status(code, _) => format!("cannot download {}: HTTP {}", url, code),
        other => format!("cannot download {}: {}", url, other),
    })?;
    let mut buf = Vec::new();
    resp.into_reader().take(MAX_DOWNLOAD).read_to_end(&mut buf).map_err(|e| format!("download of {} failed: {}", url, e))?;
    Ok(buf)
}

/// Where this program was installed from, when `keelson update` is the wrong tool.
fn managed_elsewhere(exe: &Path) -> Option<&'static str> {
    let p = exe.to_string_lossy();
    if p.contains("node_modules") {
        return Some("Keelson was installed with npm. Update it with:\n  npm install -g @ossmalaysia/keelson@latest\n(with npx, run  npx @ossmalaysia/keelson@latest ...)");
    }
    // Set by the official image's Dockerfile; a copy installed by hand inside
    // some other container updates normally.
    if std::env::var("KEELSON_IMAGE").map(|v| !v.is_empty()).unwrap_or(false) {
        return Some("Keelson is running in a container. Update the image instead:\n  docker pull ghcr.io/ossmalaysia/keelson\nthen recreate the container with the same data volume.");
    }
    None
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let name = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "keelson".into());
    exe.with_file_name(format!("{}{}", name, suffix))
}

/// Put `new_file` in place of `exe`. Windows will not overwrite a running
/// program but does let it be renamed, so the old one is moved aside first.
fn swap_in(exe: &Path, new_file: &Path) -> Result<(), String> {
    if cfg!(windows) {
        let old = sibling(exe, ".old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(exe, &old).map_err(|e| format!("cannot move the current program aside: {}", e))?;
        if let Err(e) = std::fs::rename(new_file, exe) {
            let _ = std::fs::rename(&old, exe);
            return Err(format!("cannot put the new program in place: {}", e));
        }
        // Still running, so this usually fails; the next update cleans it up.
        let _ = std::fs::remove_file(&old);
        Ok(())
    } else {
        std::fs::rename(new_file, exe).map_err(|e| format!("cannot put the new program in place: {}", e))
    }
}

fn permission_hint(e: &str) -> String {
    if e.to_ascii_lowercase().contains("denied") {
        format!("{}\n(the program's folder is not writable by you: run the update as the user who installed it, e.g. with sudo)", e)
    } else {
        e.to_string()
    }
}

pub fn main(args: &[String]) -> i32 {
    let check_only = args.iter().any(|a| a == "--check");
    let wanted = args.iter().position(|a| a == "--version").and_then(|i| args.get(i + 1)).cloned();
    let current = env!("CARGO_PKG_VERSION");

    let Some(target) = target() else {
        eprintln!("keelson update: no release is built for this computer; build from source instead");
        return 1;
    };
    let exe = match std::env::current_exe() {
        Ok(p) => std::fs::canonicalize(&p).unwrap_or(p),
        Err(e) => {
            eprintln!("keelson update: cannot find this program's file: {}", e);
            return 1;
        }
    };
    if let Some(msg) = managed_elsewhere(&exe) {
        eprintln!("{}", msg);
        return 1;
    }
    let _ = std::fs::remove_file(sibling(&exe, ".old")); // left over from the last update on Windows

    // KEELSON_DOWNLOAD_BASE (same as the installers) points at a folder that
    // already holds one release; used by the tests.
    let override_base = std::env::var("KEELSON_DOWNLOAD_BASE").ok().filter(|s| !s.is_empty());
    let (tag, base) = match (&override_base, &wanted) {
        (Some(b), w) => (w.clone().unwrap_or_else(|| "the given release".into()), b.trim_end_matches('/').to_string()),
        (None, Some(w)) => {
            let t = if w.starts_with('v') { w.clone() } else { format!("v{}", w) };
            (t.clone(), format!("https://github.com/{}/releases/download/{}", REPO, t))
        }
        (None, None) => match latest_tag() {
            Ok(t) => (t.clone(), format!("https://github.com/{}/releases/download/{}", REPO, t)),
            Err(e) => {
                eprintln!("keelson update: {}", e);
                return 1;
            }
        },
    };

    if override_base.is_none() && wanted.is_none() {
        let (cur, new) = (parse_version(current), parse_version(&tag));
        if cur.is_some() && new.is_some() && new <= cur {
            println!("keelson {} is the latest version", current);
            return 0;
        }
    }
    if check_only {
        println!("keelson {} is installed; {} is available. Run  keelson update  to install it.", current, tag);
        return 0;
    }

    let asset = format!("keelson-{}{}", target, if cfg!(windows) { ".exe" } else { "" });
    println!("keelson: downloading {} {}", tag, asset);
    let bin = match download(&format!("{}/{}", base, asset)) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("keelson update: {}", e);
            return 1;
        }
    };
    let expected = match download(&format!("{}/{}.sha256", base, asset)).map(|b| parse_checksum(&String::from_utf8_lossy(&b))) {
        Ok(Some(s)) => s,
        Ok(None) => {
            eprintln!("keelson update: the checksum file is not valid, not installing");
            return 1;
        }
        Err(e) => {
            eprintln!("keelson update: {}", e);
            return 1;
        }
    };
    if sha256_hex(&bin) != expected {
        eprintln!("keelson update: checksum mismatch, not installing");
        return 1;
    }

    let new_file = sibling(&exe, ".new");
    if let Err(e) = std::fs::write(&new_file, &bin) {
        eprintln!("keelson update: cannot write {}: {}", new_file.display(), permission_hint(&e.to_string()));
        return 1;
    }
    // Same permissions as the program it replaces (it is executable already).
    if let Ok(meta) = std::fs::metadata(&exe) {
        let _ = std::fs::set_permissions(&new_file, meta.permissions());
    }
    // Make sure the download runs here before replacing anything.
    let new_version = std::process::Command::new(&new_file).arg("--version").output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| s.starts_with("keelson "));
    let Some(new_version) = new_version else {
        let _ = std::fs::remove_file(&new_file);
        eprintln!("keelson update: the downloaded program does not run on this computer, not installing");
        return 1;
    };
    if let Err(e) = swap_in(&exe, &new_file) {
        let _ = std::fs::remove_file(&new_file);
        eprintln!("keelson update: {}", permission_hint(&e));
        return 1;
    }
    println!("keelson: updated keelson {} -> {} at {}", current, new_version.trim_start_matches("keelson "), exe.display());
    println!("keelson: restart Keelson to use it (stop it with Ctrl+C and run  keelson serve  again, or  keelson service stop  then  keelson service start).");
    println!("keelson: your data and contract are unchanged.");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(parse_version("v0.0.5"), Some(vec![0, 0, 5]));
        assert_eq!(parse_version("0.0.10"), Some(vec![0, 0, 10]));
        assert!(parse_version("v0.0.10") > parse_version("v0.0.9"));
        assert_eq!(parse_version("v1.2.3-rc1"), Some(vec![1, 2, 3]));
        assert_eq!(parse_version("latest"), None);
    }

    #[test]
    fn checksum_lines_are_read_strictly() {
        let h = "A".repeat(64);
        assert_eq!(parse_checksum(&format!("{}  keelson-x86_64\n", h)), Some("a".repeat(64)));
        assert_eq!(parse_checksum("abc  file"), None);
        assert_eq!(parse_checksum(""), None);
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
