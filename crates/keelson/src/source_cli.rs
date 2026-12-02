//! `keelson source inspect`: what is in the system being moved off
//! (docs/migrate.md). Read-only; prints JSON for an AI or a short summary.
use crate::source::{self, Source};
use serde_json::Value;

pub const USAGE: &str = "usage: keelson source inspect <postgres://... | env:NAME | file.sqlite | csv-folder> [--json] [--no-samples]";

pub fn main(rest: &[String]) -> i32 {
    if rest.first().map(|s| s.as_str()) != Some("inspect") {
        eprintln!("{}", USAGE);
        return 2;
    }
    let mut target = None;
    let (mut as_json, mut samples) = (false, true);
    for a in &rest[1..] {
        match a.as_str() {
            "--json" => as_json = true,
            "--no-samples" => samples = false,
            s if s.starts_with("--") => {
                eprintln!("error: unknown option {}\n{}", s, USAGE);
                return 2;
            }
            s if target.is_some() => {
                eprintln!("error: one source only, not also {}\n{}", s, USAGE);
                return 2;
            }
            s => target = Some(s.to_string()),
        }
    }
    let Some(target) = target else {
        eprintln!("{}", USAGE);
        return 2;
    };
    let mut src = match Source::open(&target) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let result = src.inspect(samples);
    src.close();
    match result {
        Ok(v) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            } else {
                print!("{}", summary(&v, &source::describe(&target)));
            }
            0
        }
        Err(e) => {
            eprintln!("error: {}", e);
            1
        }
    }
}

/// A few lines per table: rows, key, links, columns with their types.
pub fn summary(v: &Value, shown: &str) -> String {
    let mut out = format!("{} ({}), read-only\n", shown, v["source"].as_str().unwrap_or(""));
    for t in v["tables"].as_array().into_iter().flatten() {
        let pk: Vec<&str> = t["primary_key"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
        out.push_str(&format!("\n{} ({} rows{})\n", t["name"].as_str().unwrap_or(""), t["rows"], if pk.is_empty() { String::new() } else { format!(", key {}", pk.join("+")) }));
        for fk in t["foreign_keys"].as_array().into_iter().flatten() {
            let cols: Vec<&str> = fk["columns"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            let refs: Vec<&str> = fk["references"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            out.push_str(&format!("  link {} -> {}({})\n", cols.join("+"), fk["table"].as_str().unwrap_or(""), refs.join("+")));
        }
        for c in t["columns"].as_array().into_iter().flatten() {
            let mut line = format!("  {:<28} {}{}", c["name"].as_str().unwrap_or(""), c["type"].as_str().unwrap_or(""), if c["nullable"] == false { " not null" } else { "" });
            if let Some(e) = c["enum"].as_array() {
                let vals: Vec<&str> = e.iter().filter_map(|x| x.as_str()).collect();
                line.push_str(&format!("  enum: {}", vals.join(", ")));
            } else if let Some(vals) = c["values"].as_array() {
                let vals: Vec<String> = vals.iter().map(|x| format!("{} ({})", x["value"].as_str().unwrap_or(""), x["count"])).collect();
                line.push_str(&format!("  values: {}", vals.join(", ")));
            }
            if let Some(k) = c["json_keys"].as_array().filter(|k| !k.is_empty()) {
                let keys: Vec<&str> = k.iter().filter_map(|x| x.as_str()).collect();
                line.push_str(&format!("  keys: {}", keys.join(", ")));
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}
