//! `keelson asset`: upload and list the contract's named assets (logo, stamp,
//! fonts) from the machine that holds the database, without a running server
//! or a browser. Uses the same upload path as `PUT /api/v1/assets/{name}`, so
//! the same checks (declared name, image/font sniffing, size) and the same
//! versioning apply; the upload is audited as the local operator.

use keelson_core::assets;
use keelson_core::auth::{Actor, Scope};
use std::path::Path;

pub const USAGE: &str = "usage: keelson asset put <name> <file> [--contract contract.yaml] [--db keelson.db | --database-url URL]
       keelson asset list [--contract contract.yaml] [--db keelson.db | --database-url URL]";

/// Whoever can open the database file is its operator: the same trust as `keelson user add`.
fn operator() -> Actor {
    Actor { via: keelson_core::auth::Via::Api, client: None, owner: None, name: "local operator (cli)".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: false }
}

/// Positional arguments, skipping `--flag value` pairs.
fn positionals(rest: &[String]) -> Vec<&str> {
    let mut out = vec![];
    let mut i = 0;
    while i < rest.len() {
        if rest[i].starts_with("--") {
            i += 2;
        } else {
            out.push(rest[i].as_str());
            i += 1;
        }
    }
    out
}

pub fn main(rest: &[String]) -> i32 {
    let pos = positionals(rest);
    if !matches!(pos.as_slice(), ["put", _, _] | ["list"]) {
        eprintln!("{}", USAGE);
        return 2;
    }
    let contract_path = crate::opt(rest, "--contract", "contract.yaml");
    if !Path::new(&contract_path).exists() {
        eprintln!("error: no contract at {}", contract_path);
        return 1;
    }
    let db_path = crate::database_target(rest, "keelson.db");
    let open = || crate::open_app(&contract_path, &db_path);
    match pos.as_slice() {
        ["put", name, file] => {
            let bytes = match std::fs::read(file) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("error: cannot read {}: {}", file, e);
                    return 1;
                }
            };
            let app = match open() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return 1;
                }
            };
            let file_name = Path::new(file).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| file.to_string());
            match assets::upload(&app, &operator(), name, &file_name, &bytes) {
                Ok(v) => {
                    println!("{}", v);
                    0
                }
                Err((_, _, msg, _)) => {
                    eprintln!("error: {}", msg);
                    1
                }
            }
        }
        ["list"] => {
            let app = match open() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return 1;
                }
            };
            for (name, def) in assets::declared(&app.contract) {
                let kind = def.get("kind").and_then(|k| k.as_str()).unwrap_or("image");
                match assets::current_version(&app.db, &name) {
                    Some(v) => println!("{}\t{}\tversion {}", name, kind, v),
                    None => println!("{}\t{}\tmissing (not uploaded)", name, kind),
                }
            }
            0
        }
        _ => {
            eprintln!("{}", USAGE);
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::main;
    use crate::documents_tests::{png, SAMPLE};

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn put_and_list_assets_without_a_server() {
        let dir = std::env::temp_dir().join(format!("keelson-asset-cli-{}-{}", std::process::id(), keelson_core::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let contract = dir.join("contract.yaml");
        std::fs::write(&contract, SAMPLE).unwrap();
        let db = dir.join("k.db");
        let logo = dir.join("logo.png");
        std::fs::write(&logo, png("cli")).unwrap();
        let bad = dir.join("logo.svg");
        std::fs::write(&bad, b"<svg/>").unwrap();
        let (c, d) = (contract.to_str().unwrap(), db.to_str().unwrap());
        assert_eq!(main(&args(&["put", "logo", logo.to_str().unwrap(), "--contract", c, "--db", d])), 0);
        assert_eq!(main(&args(&["put", "logo", logo.to_str().unwrap(), "--contract", c, "--db", d])), 0, "a second upload is version 2");
        assert_eq!(main(&args(&["put", "logo", bad.to_str().unwrap(), "--contract", c, "--db", d])), 1, "SVG is refused from the bytes");
        assert_eq!(main(&args(&["put", "nope", logo.to_str().unwrap(), "--contract", c, "--db", d])), 1, "undeclared asset");
        assert_eq!(main(&args(&["list", "--contract", c, "--db", d])), 0);
        assert_eq!(main(&args(&["frobnicate"])), 2);
        let app = crate::open_app(c, d).unwrap();
        assert_eq!(keelson_core::assets::current_version(&app.db, "logo"), Some(2));
        let stored = std::fs::read_dir(dir.join("files")).unwrap().count();
        assert_eq!(stored, 2, "both versions' bytes are kept, the refused one is not");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
