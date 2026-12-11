//! Native backup archive and folder storage. Plaintext stays in private scratch folders.
//!
//! KBAK1 bytes: magic (5), SHA-256(recovery key)[0..8], random salt (32).
//! HKDF-SHA256(salt, recovery key, info="KBAK1 AES-256-GCM") yields the AES key.
//! Frames: plaintext length (u32 big endian), final flag (u8), ciphertext,
//! GCM tag (16). Plaintext chunks are 1 MiB; the final chunk is shorter,
//! possibly empty. Nonce: four zero bytes + u64 big endian counter from zero.
//! AAD: the 45-byte header + counter (u64 big endian) + five-byte frame header.
//! EOF is required immediately after the final frame. A fresh salt prevents
//! nonce reuse across archives made with the same recovery key.
//!
//! Plaintext is gzip containing POSIX ustar regular files, padded to 512 bytes,
//! ending with two zero blocks. Members: keelson.db, contract.yaml, files/*,
//! manifest.json. The manifest hashes every other member (not itself).
use ring::{aead, hkdf, rand::{SecureRandom, SystemRandom}};
use sha2::{Digest, Sha256};
use std::{fmt, fs::{self, File, OpenOptions}, io::{self, Read, Write}, path::{Path, PathBuf}};
use serde_json::{json, Value};

pub type Result<T> = io::Result<T>;
const CHUNK: usize = 1024 * 1024;
#[derive(Debug)]
struct BackupError { message: &'static str, detail: Option<String> }
impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.message) }
}
impl std::error::Error for BackupError {}
fn fixed_error(kind: io::ErrorKind, message: &'static str) -> io::Error {
    io::Error::new(kind, BackupError { message, detail: None })
}
pub fn error(message: &'static str) -> io::Error { fixed_error(io::ErrorKind::Other, message) }
pub fn detailed_error(message: &'static str, detail: String) -> io::Error {
    io::Error::other(BackupError { message, detail: Some(detail) })
}
fn backup_error(err: &io::Error) -> Option<&BackupError> { err.get_ref()?.downcast_ref() }
pub fn detail(err: &io::Error) -> Option<&str> { backup_error(err)?.detail.as_deref() }
pub fn fixed_message(err: &io::Error) -> Option<&'static str> { Some(backup_error(err)?.message) }
pub fn remap(err: io::Error, message: &'static str) -> io::Error {
    match detail(&err) { Some(detail) => detailed_error(message, detail.into()), None => error(message) }
}
fn invalid() -> io::Error { fixed_error(io::ErrorKind::InvalidData, "invalid backup or recovery key") }
pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    SystemRandom::new().fill(&mut b).map_err(|_| invalid())?;
    Ok(b)
}
pub fn hex(b: &[u8]) -> String { b.iter().map(|v| format!("{v:02x}")).collect() }
pub fn key_text(key: &[u8; 32]) -> String {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::from("KBK1");
    for i in 0..52 {
        if i % 4 == 0 { out.push('-'); }
        let mut v = 0;
        for j in 0..5 {
            let bit = i * 5 + j;
            v = (v << 1) | if bit < 256 { (key[bit / 8] >> (7 - bit % 8)) & 1 } else { 0 };
        }
        out.push(alphabet[v as usize] as char);
    }
    out
}
pub fn parse_key(s: &str) -> Result<[u8; 32]> {
    let s = s.strip_prefix("KBK1-").ok_or_else(invalid)?;
    let groups: Vec<_> = s.split('-').collect();
    if groups.len() != 13 || groups.iter().any(|g| g.len() != 4) { return Err(invalid()); }
    let mut key = [0; 32];
    for (i, c) in groups.concat().bytes().enumerate() {
        let v = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".iter().position(|b| *b == c).ok_or_else(invalid)? as u8;
        if i == 51 && v & 15 != 0 { return Err(invalid()); }
        for j in 0..5 {
            let bit = i * 5 + j;
            if bit < 256 { key[bit / 8] |= ((v >> (4 - j)) & 1) << (7 - bit % 8); }
        }
    }
    Ok(key)
}
fn cipher(key: &[u8; 32], salt: &[u8]) -> Result<aead::LessSafeKey> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(key);
    let mut derived = [0; 32];
    prk.expand(&[b"KBAK1 AES-256-GCM"], hkdf::HKDF_SHA256).map_err(|_| invalid())?.fill(&mut derived).map_err(|_| invalid())?;
    Ok(aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &derived).map_err(|_| invalid())?))
}
fn nonce(counter: u64) -> aead::Nonce {
    let mut n = [0; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    aead::Nonce::assume_unique_for_key(n)
}
pub fn encrypt(mut input: impl Read, mut out: impl Write, key: &[u8; 32]) -> Result<()> {
    let mut header = b"KBAK1".to_vec();
    header.extend_from_slice(&Sha256::digest(key)[..8]);
    header.extend_from_slice(&random::<32>()?);
    out.write_all(&header)?;
    let cipher = cipher(key, &header[13..])?;
    for counter in 0..u64::MAX {
        let mut data = Vec::new();
        input.by_ref().take(CHUNK as u64).read_to_end(&mut data)?;
        let final_chunk = data.len() < CHUNK;
        let mut frame = (data.len() as u32).to_be_bytes().to_vec();
        frame.push(u8::from(final_chunk));
        let mut aad = header.clone();
        aad.extend_from_slice(&counter.to_be_bytes());
        aad.extend_from_slice(&frame);
        cipher.seal_in_place_append_tag(nonce(counter), aead::Aad::from(aad), &mut data).map_err(|_| invalid())?;
        out.write_all(&frame)?;
        out.write_all(&data)?;
        if final_chunk { return Ok(()); }
    }
    Err(invalid())
}
pub fn decrypt(mut input: impl Read, mut out: impl Write, key: &[u8; 32]) -> Result<()> {
    let mut header = [0; 45];
    input.read_exact(&mut header)?;
    if &header[..5] != b"KBAK1" || header[5..13] != Sha256::digest(key)[..8] { return Err(invalid()); }
    let cipher = cipher(key, &header[13..])?;
    for counter in 0..u64::MAX {
        let mut frame = [0; 5];
        input.read_exact(&mut frame)?;
        let len = u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize;
        if len > CHUNK || frame[4] > 1 || (frame[4] == 0 && len != CHUNK) || (frame[4] == 1 && len == CHUNK) { return Err(invalid()); }
        let mut data = vec![0; len + 16];
        input.read_exact(&mut data)?;
        let mut aad = header.to_vec();
        aad.extend_from_slice(&counter.to_be_bytes());
        aad.extend_from_slice(&frame);
        let plain = cipher.open_in_place(nonce(counter), aead::Aad::from(aad), &mut data).map_err(|_| invalid())?;
        out.write_all(plain)?;
        if frame[4] == 1 {
            if input.read(&mut [0])? != 0 { return Err(invalid()); }
            return Ok(());
        }
    }
    Err(invalid())
}
pub fn private_file(path: &Path) -> Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; o.mode(0o600); }
    o.open(path)
}
pub struct Scratch(pub PathBuf);
impl Scratch {
    pub fn new(parent: &Path) -> Result<Self> {
        let path = parent.join(format!(".keelson-backup-{}", hex(&random::<16>()?)));
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)] { use std::os::unix::fs::DirBuilderExt; b.mode(0o700); }
        b.create(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

pub fn members(root: &Path, dir: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() { out.extend(members(root, &e.path())?); }
        else if t.is_file() {
            out.push(e.path().strip_prefix(root).map_err(|_| invalid())?.to_str().ok_or_else(invalid)?.replace(std::path::MAIN_SEPARATOR, "/"));
        } else { return Err(invalid()); }
    }
    out.sort();
    Ok(out)
}
fn safe_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['\\', ':', '\0']) && name.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}
fn octal(dst: &mut [u8], n: u64) -> Result<()> {
    let s = format!("{:0width$o}", n, width = dst.len() - 1);
    if s.len() >= dst.len() { return Err(invalid()); }
    dst[..s.len()].copy_from_slice(s.as_bytes());
    Ok(())
}
fn tar_header(name: &str, size: u64) -> Result<[u8; 512]> {
    if !safe_name(name) { return Err(invalid()); }
    let mut h = [0; 512];
    let (prefix, base) = if name.len() <= 100 { ("", name) } else {
        name.char_indices().rev().find(|(i, c)| *c == '/' && *i <= 155 && name.len() - i - 1 <= 100)
            .map(|(i, _)| (&name[..i], &name[i + 1..])).ok_or_else(invalid)?
    };
    h[..base.len()].copy_from_slice(base.as_bytes());
    h[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    octal(&mut h[100..108], 0o600)?;
    octal(&mut h[108..116], 0)?;
    octal(&mut h[116..124], 0)?;
    octal(&mut h[124..136], size)?;
    octal(&mut h[136..148], 0)?;
    h[148..156].fill(b' ');
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let sum: u64 = h.iter().map(|b| *b as u64).sum();
    octal(&mut h[148..155], sum)?;
    Ok(h)
}
pub fn archive(root: &Path, out: impl Write, app: &str, created: &str, records: u64) -> Result<()> {
    let names = members(root, root)?;
    let mut hashes = serde_json::Map::new();
    let mut gzip = flate2::write::GzEncoder::new(out, flate2::Compression::default());
    for name in &names {
        let mut f = File::open(root.join(name))?;
        let size = f.metadata()?.len();
        gzip.write_all(&tar_header(name, size)?)?;
        let mut hash = Sha256::new();
        let mut left = size;
        let mut buf = [0; 65536];
        while left > 0 {
            let n = f.read(&mut buf[..left.min(65536) as usize])?;
            if n == 0 { return Err(invalid()); }
            hash.update(&buf[..n]);
            gzip.write_all(&buf[..n])?;
            left -= n as u64;
        }
        gzip.write_all(&vec![0; ((512 - size % 512) % 512) as usize])?;
        hashes.insert(name.clone(), json!(hex(&hash.finalize())));
    }
    let manifest = serde_json::to_vec(&json!({"app": app, "version": env!("CARGO_PKG_VERSION"), "created_at": created,
        "record_count": records, "file_count": names.iter().filter(|n| n.starts_with("files/")).count(), "sha256": hashes}))?;
    gzip.write_all(&tar_header("manifest.json", manifest.len() as u64)?)?;
    gzip.write_all(&manifest)?;
    gzip.write_all(&vec![0; (512 - manifest.len() % 512) % 512])?;
    gzip.write_all(&[0; 1024])?;
    gzip.finish()?;
    Ok(())
}
fn number(b: &[u8]) -> Result<u64> {
    u64::from_str_radix(std::str::from_utf8(b).map_err(|_| invalid())?.trim_matches(['\0', ' ']), 8).map_err(|_| invalid())
}
fn text(b: &[u8]) -> Result<&str> {
    std::str::from_utf8(b.split(|b| *b == 0).next().unwrap()).map_err(|_| invalid())
}
pub fn unpack(input: impl Read, dest: &Path) -> Result<()> {
    let mut gzip = flate2::read::MultiGzDecoder::new(input);
    let mut hashes = serde_json::Map::new();
    loop {
        let mut h = [0; 512];
        gzip.read_exact(&mut h)?;
        if h == [0; 512] {
            gzip.read_exact(&mut h)?;
            if h != [0; 512] || gzip.read(&mut [0])? != 0 { return Err(invalid()); }
            break;
        }
        let sum = number(&h[148..156])?;
        h[148..156].fill(b' ');
        if h.iter().map(|b| *b as u64).sum::<u64>() != sum || &h[257..263] != b"ustar\0" || h[156] != b'0' { return Err(invalid()); }
        let prefix = text(&h[345..500])?;
        let base = text(&h[..100])?;
        let name = if prefix.is_empty() { base.to_string() } else { format!("{prefix}/{base}") };
        if !safe_name(&name) || !(matches!(name.as_str(), "keelson.db" | "contract.yaml" | "manifest.json") || name.starts_with("files/")) { return Err(invalid()); }
        let size = number(&h[124..136])?;
        let path = dest.join(&name);
        fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
        let mut file = private_file(&path)?;
        let mut hash = Sha256::new();
        let mut left = size;
        let mut buf = [0; 65536];
        while left > 0 {
            let n = gzip.read(&mut buf[..left.min(65536) as usize])?;
            if n == 0 { return Err(invalid()); }
            hash.update(&buf[..n]);
            file.write_all(&buf[..n])?;
            left -= n as u64;
        }
        let mut pad = vec![0; ((512 - size % 512) % 512) as usize];
        gzip.read_exact(&mut pad)?;
        if pad.iter().any(|b| *b != 0) { return Err(invalid()); }
        if name != "manifest.json" { hashes.insert(name, json!(hex(&hash.finalize()))); }
    }
    let manifest: Value = serde_json::from_slice(&fs::read(dest.join("manifest.json"))?)?;
    if manifest["sha256"] != Value::Object(hashes) || !dest.join("keelson.db").is_file() { return Err(invalid()); }
    Ok(())
}

pub trait Provider {
    fn put(&self, name: &str, source: &Path) -> Result<()>;
    fn list(&self) -> Result<Vec<(String, u64)>>;
    fn get(&self, name: &str, dest: &Path) -> Result<()>;
    fn delete(&self, name: &str) -> Result<()>;
    fn check(&self) -> Result<()>;
}
pub struct Folder(pub PathBuf);
impl Folder {
    fn path(&self, name: &str) -> Result<PathBuf> {
        if !safe_name(name) || name.contains('/') { return Err(invalid()); }
        let p = self.0.join(name);
        if let Ok(m) = fs::symlink_metadata(&p) { if !m.is_file() || m.file_type().is_symlink() { return Err(invalid()); } }
        Ok(p)
    }
}
impl Provider for Folder {
    fn put(&self, name: &str, source: &Path) -> Result<()> {
        fs::create_dir_all(&self.0)?;
        let tmp = Scratch::new(&self.0)?;
        let stage = tmp.0.join("object");
        let mut f = private_file(&stage)?;
        io::copy(&mut File::open(source)?, &mut f)?;
        f.sync_all()?;
        // A hard link publishes the whole file without replacing an existing object.
        fs::hard_link(stage, self.path(name)?)
    }
    fn list(&self) -> Result<Vec<(String, u64)>> {
        let mut out = Vec::new();
        for e in fs::read_dir(&self.0)? {
            let e = e?;
            if e.file_type()?.is_file() {
                if let Some(name) = e.file_name().to_str() { out.push((name.to_string(), e.metadata()?.len())); }
            }
        }
        out.sort();
        Ok(out)
    }
    fn get(&self, name: &str, dest: &Path) -> Result<()> {
        io::copy(&mut File::open(self.path(name)?)?, &mut private_file(dest)?)?;
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<()> { fs::remove_file(self.path(name)?) }
    fn check(&self) -> Result<()> {
        fs::create_dir_all(&self.0)?;
        let tmp = Scratch::new(&self.0)?;
        let source = tmp.0.join("check");
        fs::write(&source, b"Keelson backup check")?;
        let name = format!(".check-{}", hex(&random::<16>()?));
        self.put(&name, &source).map_err(|_| error("cannot write backup folder"))?;
        let read = self.get(&name, &tmp.0.join("read")).and_then(|_| {
            if fs::read(tmp.0.join("read"))? != b"Keelson backup check" { return Err(invalid()); }
            Ok(())
        });
        let delete = self.delete(&name);
        read.map_err(|_| error("cannot read backup folder"))?;
        delete.map_err(|_| error("cannot delete from backup folder"))
    }
}
pub fn matches_app(name: &str, app: &str) -> bool {
    name.strip_prefix(&format!("keelson-{app}-")).and_then(|s| s.strip_suffix(".kbak"))
        .is_some_and(|s| s.len() == 15 && s.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() }))
}
pub fn retain(provider: &(impl Provider + ?Sized), app: &str, keep: usize) -> Result<()> {
    if keep == 0 { return Err(invalid()); }
    let mut names: Vec<_> = provider.list()?.into_iter().filter(|(n, _)| matches_app(n, app)).collect();
    names.sort();
    let remove = names.len().saturating_sub(keep);
    for (name, _) in names.into_iter().take(remove) { provider.delete(&name)?; }
    Ok(())
}
pub fn restore(source: &Path, key: &[u8; 32], out: &Path) -> Result<()> {
    if let Ok(m) = fs::symlink_metadata(out) {
        if !m.is_dir() || m.file_type().is_symlink() || fs::read_dir(out)?.next().is_some() { return Err(io::Error::other("restore needs a new or empty folder")); }
    }
    let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let tmp = Scratch::new(parent)?;
    let compressed = tmp.0.join("archive.gz");
    decrypt(File::open(source)?, private_file(&compressed)?, key)?;
    let dest = tmp.0.join("restored");
    fs::create_dir(&dest)?;
    unpack(File::open(compressed)?, &dest)?;
    let contract_file = dest.join("contract.yaml");
    if contract_file.is_file() {
        let yaml = fs::read_to_string(contract_file)?;
        let has_templates = serde_yaml::from_str::<Value>(&yaml).is_ok_and(|contract| keelson_core::documents::has_record_templates(&contract));
        if has_templates {
            let contract = keelson_core::changes::parse_and_check(&yaml).map_err(|errors| io::Error::other(errors.join("\n")))?;
            let db_file = dest.join("keelson.db");
            let db = crate::backends::open(db_file.to_str().ok_or_else(|| io::Error::other("database path must be UTF-8"))?).map_err(|e| io::Error::other(e.to_string()))?;
            keelson_core::stored_rollups::rebuild_all(&db, &contract).map_err(|e| io::Error::other(e.to_string()))?;
            let old_clock = keelson_engine::clock();
            keelson_core::set_clock(&contract);
            let checked = keelson_core::documents::check_restored_templates(&db, &contract);
            keelson_engine::set_clock(old_clock);
            checked.map_err(|e| io::Error::other(e.2))?;
        }
    }
    if out.exists() { fs::remove_dir(out)?; }
    fs::rename(dest, out)
}
