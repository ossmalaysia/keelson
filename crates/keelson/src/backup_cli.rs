use crate::backup::{self, Folder, Provider, Result, Scratch};
use std::{fs::{self, File}, io, path::{Path, PathBuf}};
use serde_json::Value;

fn env(name: &str) -> Result<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty()).ok_or_else(|| io::Error::other(format!("set {name}")))
}
fn provider(args: &[String]) -> Result<Box<dyn Provider>> {
    let to = crate::opt(args, "--to", "settings");
    if to == "settings" { return manager(args).saved_provider(); }
    if let Some(path) = to.strip_prefix("folder:").filter(|s| !s.is_empty()) { return Ok(Box::new(Folder(PathBuf::from(path)))); }
    match to.as_str() {
        "s3" => Ok(Box::new(crate::backup_s3::S3::new(
            crate::opt(args, "--endpoint", ""), crate::opt(args, "--region", "us-east-1"), crate::opt(args, "--bucket", ""),
            crate::backup_s3::Credentials { access: env("AWS_ACCESS_KEY_ID")?, secret: env("AWS_SECRET_ACCESS_KEY")? },
            args.iter().any(|s| s == "--path-style"))?)),
        "r2" => Ok(Box::new(crate::backup_r2::Cloudflare::new(env("CLOUDFLARE_API_TOKEN")?)
            .provider(&crate::opt(args, "--account", ""), crate::opt(args, "--bucket", ""))?)),
        _ => Err(io::Error::other("use --to settings, folder:<path>, s3 or r2")),
    }
}
fn r2(args: &[String]) -> Result<()> {
    let action = args.first().map(String::as_str).unwrap_or("");
    if action == "token-url" { println!("{}", crate::backup_r2::token_url()); return Ok(()); }
    let cf = crate::backup_r2::Cloudflare::new(env("CLOUDFLARE_API_TOKEN")?);
    let account = crate::opt(args, "--account", "");
    match action {
        "verify" => { cf.verify()?; println!("Cloudflare token is active"); }
        "accounts" => for (id, name) in cf.accounts()? { println!("{id}\t{name}"); },
        "buckets" => for name in cf.buckets(&account)? { println!("{name}"); },
        "create-bucket" => { cf.create_bucket(&account, &crate::opt(args, "--bucket", ""))?; println!("bucket created"); }
        _ => return Err(io::Error::other("use backup r2 token-url, verify, accounts, buckets or create-bucket")),
    }
    Ok(())
}
pub(crate) fn app_name(contract: &Value) -> Result<&str> {
    let name = contract["app"]["name"].as_str().ok_or_else(|| io::Error::other("contract needs app.name"))?;
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
        return Err(io::Error::other("app.name must use letters, digits, hyphens or underscores for backups"));
    }
    Ok(name)
}
pub(crate) fn run(args: &[String], restoring: bool) -> Result<()> {
    let action = args.first().map(String::as_str).unwrap_or("");
    if !restoring && action == "r2" { return r2(&args[1..]); }
    if restoring || action == "decrypt" {
        let source = args.get(usize::from(!restoring)).filter(|s| !s.starts_with('-')).ok_or_else(|| io::Error::other("provide a backup file or name"))?;
        let key = backup::parse_key(&crate::opt(args, "--key", ""))?;
        let out = crate::opt(args, "--out", "");
        if out.is_empty() { return Err(io::Error::other("provide --out <new folder>")); }
        let tmp = Scratch::new(&std::env::temp_dir())?;
        let path = if Path::new(source).is_file() { PathBuf::from(source) } else {
            let path = tmp.0.join("source.kbak");
            provider(args)?.get(source, &path)?;
            path
        };
        backup::restore(&path, &key, Path::new(&out))?;
        println!("backup opened in the requested folder");
        if restoring { println!("Stop the old server. Start keelson serve with --db <restored folder>/keelson.db --contract <restored folder>/contract.yaml."); }
        return Ok(());
    }
    if action != "list" && action != "check" && crate::opt(args, "--to", "settings") == "settings" {
        if args.iter().any(|a| a == "--out") { return Err(io::Error::other("choose --out or --to")); }
        let result = manager(args).run(false)?;
        println!("backup written: {}", result["name"].as_str().unwrap_or(""));
        return Ok(());
    }
    let provider = provider(args)?;
    if action == "check" { provider.check()?; println!("backup connection works"); return Ok(()); }
    if action == "list" {
        for (name, size) in provider.list()? {
            if name.starts_with("keelson-") && name.ends_with(".kbak") { println!("{name}\t{size}"); }
        }
        return Ok(());
    }
    if args.iter().any(|a| a == "--out") { return Err(io::Error::other("choose --out or --to")); }
    let keep: usize = crate::opt(args, "--keep", "30").parse().ok().filter(|n| *n > 0).ok_or_else(|| io::Error::other("--keep must be a positive number"))?;
    let key_arg = crate::opt(args, "--key", "");
    let key = if key_arg.is_empty() { backup::random()? } else { backup::parse_key(&key_arg)? };
    let dir = std::env::var("KEELSON_DATA_DIR").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| ".".into());
    let db_path = crate::database_target(args, &Path::new(&dir).join("keelson.db").to_string_lossy());
    let contract_path = crate::opt(args, "--contract", &Path::new(&dir).join("contract.yaml").to_string_lossy());
    let (name, _, app) = publish(&db_path, &contract_path, provider.as_ref(), &key)?;
    // Print a newly generated key before retention, which can fail after publication.
    if key_arg.is_empty() {
        println!("Recovery key: {}", backup::key_text(&key));
        println!("Without this key no one can open a backup. Store it in your password manager.");
    }
    backup::retain(provider.as_ref(), &app, keep)?;
    println!("backup written: {name}");
    Ok(())
}
pub fn main(args: &[String], restoring: bool) -> i32 {
    match run(args, restoring) {
        Ok(()) => 0,
        Err(e) => {
            // Library errors contain no paths, database URLs or supplied keys.
            eprintln!("error: {e}");
            1
        }
    }
}

pub(crate) fn publish(db_path: &str, contract_path: &str, provider: &dyn Provider, key: &[u8; 32]) -> Result<(String, u64, String)> {
    if crate::backends::is_postgres_url(db_path) { return Err(io::Error::other("PostgreSQL backups use the database's own tools")); }
    if !Path::new(&db_path).is_file() { return Err(io::Error::other("database does not exist")); }
    let contract_bytes = fs::read(contract_path)?;
    let contract: Value = serde_yaml::from_slice(&contract_bytes).map_err(|_| io::Error::other("cannot read contract"))?;
    let app = app_name(&contract)?;
    provider.check()?;
    let tmp = Scratch::new(&std::env::temp_dir())?;
    let snapshot = tmp.0.join("snapshot");
    fs::create_dir(&snapshot)?;
    let db_dest = snapshot.join("keelson.db");
    crate::backends::open(db_path).and_then(|db| db.backup_to(&db_dest.to_string_lossy())).map_err(|_| io::Error::other("cannot copy database"))?;
    fs::write(snapshot.join("contract.yaml"), contract_bytes)?;
    let files = crate::filestore::files_dir(db_path);
    if files.exists() {
        for name in backup::members(&files, &files)? {
            let dest = snapshot.join("files").join(&name);
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::copy(files.join(name), dest)?;
        }
    }
    let db = rusqlite::Connection::open_with_flags(&db_dest, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|_| io::Error::other("cannot read snapshot"))?;
    let mut count = 0u64;
    if let Some(entities) = contract["entities"].as_object() {
        for name in entities.keys() {
            count += db.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", name.replace('"', "\"\"")), [], |r| r.get::<_, u64>(0)).map_err(|_| io::Error::other("cannot count snapshot records"))?;
        }
    }
    let created = keelson_core::now();
    let stamp = format!("{}-{}", created[..10].replace('-', ""), created[11..19].replace(':', ""));
    let name = format!("keelson-{app}-{stamp}.kbak");
    let compressed = tmp.0.join("archive.gz");
    backup::archive(&snapshot, backup::private_file(&compressed)?, app, &created, count)?;
    let encrypted = tmp.0.join("archive.kbak");
    backup::encrypt(File::open(compressed)?, backup::private_file(&encrypted)?, key)?;
    let size = fs::metadata(&encrypted)?.len();
    provider.put(&name, &encrypted)?;
    Ok((name, size, app.into()))
}

fn manager(args: &[String]) -> std::sync::Arc<crate::backup_server::Manager> {
    let dir = std::env::var("KEELSON_DATA_DIR").unwrap_or_else(|_| ".".into());
    let db = crate::database_target(args, &Path::new(&dir).join("keelson.db").to_string_lossy());
    let contract = crate::opt(args, "--contract", &Path::new(&dir).join("contract.yaml").to_string_lossy());
    crate::backup_server::Manager::new(&contract, &db)
}
