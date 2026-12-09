//! `keelson import`: load records from another system (docs/import.md). The
//! work is done by `keelson_core::import`; this reads the command line, the
//! input file and the files it names.
use keelson_core::import::{self, Options, Report};
use std::path::{Path, PathBuf};

pub const USAGE: &str = "usage: keelson import [--contract contract.yaml] [--db keelson.db | --database-url postgres://...] <import.jsonl>
                      [--files-dir <dir>] [--dry-run] [--replace] [--lenient] [--check-refs] [--actor <name>]
       keelson import --from <source> --map map.yaml [--also extra.jsonl] [--files-dir <dir>] [--dry-run] [--replace] [--check-refs] [--json]
       keelson import --verify --from <source> --map map.yaml [--also extra.jsonl] [--files-dir <dir>] [--all | --sample N] [--json]";

/// Options that take a value; every other `--option` stands alone.
const WITH_VALUE: [&str; 9] = ["--contract", "--db", "--database-url", "--files-dir", "--from", "--map", "--also", "--sample", "--actor"];

#[derive(Debug, PartialEq, Default)]
pub struct Args {
    pub input: Option<String>,
    pub files_dir: Option<String>,
    pub opts_lenient: bool,
    pub opts_replace: bool,
    pub opts_dry_run: bool,
    pub opts_check_refs: bool,
    /// `--from`: a source to read through a map (docs/migrate.md).
    pub from: Option<String>,
    pub map: Option<String>,
    pub also: Vec<String>,
    pub json: bool,
    pub verify: bool,
    pub all: bool,
    pub sample: Option<usize>,
    /// `--actor`: the name the audit log gives the import's writes (default `local`).
    pub actor: Option<String>,
}

/// Reads the command line. The input file may come before or after the options.
pub fn parse_args(rest: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut i = 0;
    while i < rest.len() {
        let s = rest[i].as_str();
        match s {
            "--dry-run" => a.opts_dry_run = true,
            "--replace" => a.opts_replace = true,
            "--lenient" => a.opts_lenient = true,
            "--check-refs" => a.opts_check_refs = true,
            "--json" => a.json = true,
            "--verify" => a.verify = true,
            "--all" => a.all = true,
            _ if WITH_VALUE.contains(&s) => {
                let v = rest.get(i + 1).ok_or_else(|| format!("{} needs a value", s))?;
                match s {
                    "--files-dir" => a.files_dir = Some(v.clone()),
                    "--from" => a.from = Some(v.clone()),
                    "--map" => a.map = Some(v.clone()),
                    "--also" => a.also.push(v.clone()),
                    "--sample" => a.sample = Some(v.parse().map_err(|_| format!("--sample takes a number of rows, not {}", v))?),
                    "--actor" => {
                        let name = v.trim();
                        if name.is_empty() || name.chars().count() > 64 || name.chars().any(|c| c.is_control()) {
                            return Err("--actor takes a short name for the audit log, such as topup".to_string());
                        }
                        a.actor = Some(name.to_string());
                    }
                    _ => {}
                }
                i += 1;
            }
            _ if s.starts_with("--") => return Err(format!("unknown option {}", s)),
            _ if a.input.is_some() => return Err(format!("only one input file, not also {}", s)),
            _ => a.input = Some(s.to_string()),
        }
        i += 1;
    }
    Ok(a)
}

pub fn main(rest: &[String]) -> i32 {
    let args = match parse_args(rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}\n{}", e, USAGE);
            return 2;
        }
    };
    if let Some(name) = &args.actor {
        // only a label in the audit log: whoever runs the command already has the database
        keelson_core::set_ctx(name, "cli");
    }
    if args.from.is_some() || args.map.is_some() || args.verify {
        return crate::migrate_cli::main(&args, rest);
    }
    if !args.also.is_empty() || args.json || args.all || args.sample.is_some() {
        eprintln!("error: --also, --json, --all and --sample go with --from and --map\n{}", USAGE);
        return 2;
    }
    let Some(input) = args.input.clone() else {
        eprintln!("{}", USAGE);
        return 2;
    };
    let text = match std::fs::read_to_string(&input) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read {}: {}", input, e);
            return 1;
        }
    };
    let contract_path = crate::opt(rest, "--contract", "contract.yaml");
    if !Path::new(&contract_path).exists() {
        eprintln!("error: no contract at {}", contract_path);
        return 1;
    }
    let db_path = crate::database_target(rest, "keelson.db");
    let app = match crate::open_app(&contract_path, &db_path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let files_dir = args.files_dir.clone().map(PathBuf::from);
    let read_file = |rel: &str| -> Result<Vec<u8>, String> { read_under(files_dir.as_deref(), rel) };
    let opts = Options { lenient: args.opts_lenient, replace: args.opts_replace, dry_run: args.opts_dry_run, check_refs: args.opts_check_refs };
    match import::run(&app.db, &app.contract, app.files.as_deref(), &read_file, &text, &opts) {
        Ok(report) => {
            print_report(&report, &opts);
            0
        }
        Err(errs) => {
            for e in &errs {
                eprintln!("error: {}", e);
            }
            eprintln!("import failed: nothing was written");
            1
        }
    }
}

/// The bytes of `rel`, a path inside `dir`.
pub fn read_under(dir: Option<&Path>, rel: &str) -> Result<Vec<u8>, String> {
    let dir = dir.ok_or("the file names files, so give the folder they are in with --files-dir")?;
    if !import::safe_path(rel) {
        return Err("the path must stay inside --files-dir".to_string());
    }
    std::fs::read(dir.join(rel)).map_err(|e| e.to_string())
}

fn print_report(r: &Report, opts: &Options) {
    for w in &r.warnings {
        eprintln!("warning: {}", w);
    }
    let mut ents: Vec<&String> = r.created.keys().chain(r.replaced.keys()).chain(r.merged.keys()).collect();
    ents.sort();
    ents.dedup();
    for e in ents {
        let (c, rp, m) = (r.created.get(e).copied().unwrap_or(0), r.replaced.get(e).copied().unwrap_or(0), r.merged.get(e).copied().unwrap_or(0));
        let mut line = format!("  {:<24} {} new", e, c);
        if rp > 0 {
            line += &format!(", {} replaced", rp);
        }
        if m > 0 {
            line += &format!(", {} changed by merge lines", m);
        }
        println!("{}", line);
    }
    for (ent, field, series, last) in &r.sequences {
        println!("  numbering {}.{} {}: next is {}", ent, field, series, last + 1);
    }
    for d in &r.dangling {
        println!("  dangling ref: {}", d);
    }
    for (e, n) in &r.documents {
        println!("  kept documents of {}: {}", e, n);
    }
    let what = format!("{} records, {} files", r.records(), r.files);
    if opts.dry_run {
        println!("dry run: {} would be imported; nothing was written", what);
    } else {
        println!("imported {}", what);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn the_input_may_come_before_or_after_the_flags() {
        let a = parse_args(&v(&["--dry-run", "in.jsonl", "--db", "x.db"])).unwrap();
        assert_eq!((a.input.as_deref(), a.opts_dry_run), (Some("in.jsonl"), true));
        let b = parse_args(&v(&["--contract", "c.yaml", "in.jsonl", "--files-dir", "f", "--replace", "--lenient", "--check-refs"])).unwrap();
        assert_eq!((b.input.as_deref(), b.files_dir.as_deref()), (Some("in.jsonl"), Some("f")));
        assert!(b.opts_replace && b.opts_lenient && b.opts_check_refs && !b.opts_dry_run);
        assert!(parse_args(&v(&["--files-dir"])).is_err());
        assert!(parse_args(&v(&["--force", "in.jsonl"])).is_err());
        assert!(parse_args(&v(&["a.jsonl", "b.jsonl"])).is_err());
        assert_eq!(parse_args(&v(&["in.jsonl", "--actor", "topup"])).unwrap().actor.as_deref(), Some("topup"));
        assert!(parse_args(&v(&["in.jsonl", "--actor", " "])).is_err());
        assert!(parse_args(&v(&["in.jsonl", "--actor"])).is_err());
    }

    #[test]
    fn files_are_read_only_from_inside_the_folder() {
        let dir = std::env::temp_dir().join(format!("keelson-import-cli-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("q")).unwrap();
        std::fs::write(dir.join("q/a.pdf"), b"%PDF").unwrap();
        assert_eq!(read_under(Some(&dir), "q/a.pdf").unwrap(), b"%PDF");
        assert!(read_under(Some(&dir), "../a.pdf").is_err());
        assert!(read_under(None, "q/a.pdf").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
