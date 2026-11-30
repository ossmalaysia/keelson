//! The asset library: named, versioned files an admin uploads once and the
//! app uses by name, such as `logo`, `stamp`, `signature` or `letterhead`.
//!
//! ```yaml
//! assets:
//!   logo:  { kind: image, title: Company logo, required: true }
//!   stamp: { kind: image, title: Company stamp, use: documents }
//! ```
//!
//! - The contract declares what the app needs; only a declared name can be
//!   uploaded, and a document template may only name declared assets.
//! - The bytes go through the same `FileStore` as attachments, under an id of
//!   their own with no `_files` row, so `/api/v1/files/{id}` never serves them.
//! - Every upload is a new version. No version is ever deleted: frozen
//!   documents record which version they used. Restoring an old version makes
//!   it current again.
//! - Only an admin (`owner` scope) uploads or restores. Anyone signed in may
//!   list them and download one, unless it is `use: documents` (stamps,
//!   signatures): then only the document renderer reads it.
//! - Images must really be PNG, JPEG or WebP: the bytes are checked, not the
//!   name or the type the client claims, so SVG or HTML is refused.
//! - Fonts (`kind: font`, TrueType or OpenType, checked by reading them) are
//!   for documents drawn as PDF (`style: { font: name }`), for scripts the
//!   built-in Latin font lacks (Chinese, Tamil). A document embeds only the
//!   letters it uses. They may be larger than images (`MAX_FONT_BYTES`).
use crate::auth::{Actor, Scope};
use crate::{audit, need, new_id, now, params, ApiErr, App, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _assets (name TEXT PRIMARY KEY, kind TEXT NOT NULL, title TEXT, current_version INTEGER NOT NULL, flags TEXT);\
CREATE TABLE IF NOT EXISTS _asset_versions (name TEXT NOT NULL, version INTEGER NOT NULL, file_id TEXT NOT NULL, sha256 TEXT NOT NULL, mime TEXT NOT NULL, size BIGINT NOT NULL, original_name TEXT, uploaded_by TEXT, uploaded_at TEXT, PRIMARY KEY (name, version));";

/// The largest asset accepted. Assets end up inside every document that uses
/// them (as `data:` URLs), so they are kept small.
pub const MAX_BYTES: usize = 2 * 1024 * 1024;

/// The largest font accepted: a CJK font is several megabytes.
pub const MAX_FONT_BYTES: usize = 20 * 1024 * 1024;

/// Kinds an asset may be.
pub const KINDS: [&str; 2] = ["image", "font"];

/// What the bytes really are, for a font: TrueType or OpenType that parses.
pub fn sniff_font(bytes: &[u8]) -> Option<&'static str> {
    let mime = match bytes.get(0..4)? {
        [0, 1, 0, 0] | b"true" => "font/ttf",
        b"OTTO" => "font/otf",
        _ => return None,
    };
    ttf_parser::Face::parse(bytes, 0).ok().map(|_| mime)
}

/// One stored version of an asset.
#[derive(Debug, Clone)]
pub struct Version {
    pub name: String,
    pub version: i64,
    pub file_id: String,
    pub sha256: String,
    pub mime: String,
    pub size: i64,
    pub original_name: String,
    pub uploaded_by: String,
    pub uploaded_at: String,
}

impl Version {
    fn json(&self, current: i64) -> Value {
        json!({"version": self.version, "mime": self.mime, "size": self.size, "sha256": self.sha256, "file_name": self.original_name,
            "uploaded_by": self.uploaded_by, "uploaded_at": self.uploaded_at, "current": self.version == current})
    }
}

/// The assets the contract declares, by name.
pub fn declared(contract: &Value) -> Map<String, Value> {
    contract.get("assets").and_then(|a| a.as_object()).cloned().unwrap_or_default()
}

fn documents_only(def: &Value) -> bool {
    def.get("use").and_then(|u| u.as_str()) == Some("documents")
}

/// A name an asset may have: lower-case letters, digits, `_` and `-`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Checks the `assets` section of a contract.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    let Some(a) = contract.get("assets") else { return errs };
    let Some(map) = a.as_object() else {
        errs.push("assets: must be a map of names, e.g. { logo: { kind: image, title: Company logo } }".to_string());
        return errs;
    };
    for (name, def) in map {
        let at = format!("assets.{}", name);
        if !valid_name(name) {
            errs.push(format!("{}: an asset name must be lower-case letters, digits, '_' or '-'", at));
        }
        if !def.is_object() {
            errs.push(format!("{}: must be a map such as {{ kind: image, title: Company logo }}", at));
            continue;
        }
        match def.get("kind").and_then(|k| k.as_str()) {
            Some(k) if KINDS.contains(&k) => {}
            Some(k) => errs.push(format!("{}.kind: `{}` is not supported yet; use {}", at, k, KINDS.join(", "))),
            None => errs.push(format!("{}: needs a `kind` ({})", at, KINDS.join(", "))),
        }
        if let Some(u) = def.get("use") {
            if u.as_str() != Some("documents") {
                errs.push(format!("{}.use: the only value is `documents` (only documents may show it); leave it out to let everyone signed in download it", at));
            }
        }
        if let Some(r) = def.get("required") {
            if !r.is_boolean() {
                errs.push(format!("{}.required: must be true or false", at));
            }
        }
        if let Some(t) = def.get("title") {
            if !t.is_string() {
                errs.push(format!("{}.title: must be text", at));
            }
        }
        for k in def.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
            if !["kind", "title", "use", "required"].contains(&k.as_str()) {
                errs.push(format!("{}: unknown option `{}` (use kind, title, use, required)", at, k));
            }
        }
    }
    errs
}

/// What the bytes really are, for the image types an asset may hold.
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Reads what `base64` wrote.
pub fn unbase64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| B64.iter().position(|x| *x == c).map(|p| p as u32);
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for c in s.chunks(4) {
        let mut n = 0u32;
        for (i, b) in c.iter().enumerate() {
            n |= val(*b)? << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if c.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if c.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

/// `data:<mime>;base64,...`, for putting an image inside a document.
pub fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{};base64,{}", mime, base64(bytes))
}

fn version_row(r: &crate::db::Row) -> Result<Version, crate::db::DbErr> {
    Ok(Version {
        name: r.get(0)?,
        version: r.get(1)?,
        file_id: r.get(2)?,
        sha256: r.get(3)?,
        mime: r.get(4)?,
        size: r.get(5)?,
        original_name: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
        uploaded_by: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
        uploaded_at: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
    })
}

const COLS: &str = "name, version, file_id, sha256, mime, size, original_name, uploaded_by, uploaded_at";

/// Every version of an asset, oldest first.
pub fn versions(db: &Connection, name: &str) -> Vec<Version> {
    let mut out = vec![];
    if let Ok(mut st) = db.prepare(&format!("SELECT {} FROM _asset_versions WHERE name = ?1 ORDER BY version", COLS)) {
        if let Ok(rows) = st.query_map(params![name], version_row) {
            out.extend(rows.flatten());
        }
    }
    out
}

/// The version an asset is at now (`None` before its first upload).
pub fn current_version(db: &Connection, name: &str) -> Option<i64> {
    db.query_row("SELECT current_version FROM _assets WHERE name = ?1", params![name], |r| r.get::<_, i64>(0)).ok()
}

/// One version of an asset: `version`, or the current one.
pub fn version(db: &Connection, name: &str, version: Option<i64>) -> Option<Version> {
    let v = match version {
        Some(v) => v,
        None => current_version(db, name)?,
    };
    db.query_row(&format!("SELECT {} FROM _asset_versions WHERE name = ?1 AND version = ?2", COLS), params![name, v], version_row).ok()
}

/// The largest request body a host accepts for this request: the upload of
/// an asset the contract declares as a font may be as large as a font
/// (`MAX_FONT_BYTES`) even when the host's own cap (`KEELSON_MAX_UPLOAD_MB`)
/// is lower; every other request keeps the host's cap.
pub fn body_limit(contract: &Value, method: &str, path: &str, host_max: u64) -> u64 {
    let font = method == "PUT" && path.strip_prefix("/api/v1/assets/").and_then(|n| declared(contract).get(n).cloned()).and_then(|d| d.get("kind").and_then(|k| k.as_str()).map(|k| k == "font")).unwrap_or(false);
    if font {
        host_max.max(MAX_FONT_BYTES as u64)
    } else {
        host_max
    }
}

/// The message for a body over `body_limit`.
pub fn too_large_message(limit: u64, host_max: u64, host_max_mb: f64) -> String {
    if limit > host_max {
        format!("a font asset may be at most {} MB", limit / (1024 * 1024))
    } else {
        format!("the request is larger than the {} MB limit (KEELSON_MAX_UPLOAD_MB)", host_max_mb)
    }
}

fn no_store() -> ApiErr {
    (501, "files_not_configured", "this Keelson server has no file storage set up, so assets are not available".to_string(), None)
}

fn undeclared(name: &str) -> ApiErr {
    (404, "not_found", format!("asset `{}` is not declared in the contract; add it under `assets` first", name), None)
}

/// Upload a new version of an asset (admin only). The name must be declared.
pub fn upload(app: &App, actor: &Actor, name: &str, raw_file_name: &str, bytes: &[u8]) -> Result<Value, ApiErr> {
    need(actor, Scope::Owner)?;
    let decl = declared(&app.contract);
    let def = decl.get(name).ok_or_else(|| undeclared(name))?;
    let store = app.files.as_ref().ok_or_else(no_store)?;
    if bytes.is_empty() {
        return Err((400, "empty_file", "the upload is empty: send the image's bytes as the request body".to_string(), None));
    }
    let font = def.get("kind").and_then(|k| k.as_str()) == Some("font");
    let max = if font { MAX_FONT_BYTES } else { MAX_BYTES };
    if bytes.len() > max {
        return Err((413, "file_too_large", format!("{} asset may be at most {} MB", if font { "a font" } else { "an image" }, max / (1024 * 1024)), None));
    }
    // what the bytes are, never what the client says they are
    let mime = if font {
        sniff_font(bytes).ok_or((422, "file_type_not_allowed", "a font asset must be a TrueType (.ttf) or OpenType (.otf) font; collections (.ttc) and web fonts (.woff) are refused".to_string(), None))?
    } else {
        sniff(bytes).ok_or((422, "file_type_not_allowed", "an image asset must be a PNG, JPEG or WebP image (SVG and other types are refused)".to_string(), None))?
    };
    let file_name = crate::files::clean_name(raw_file_name);
    let sha: String = Sha256::digest(bytes).iter().map(|b| format!("{:02x}", b)).collect();
    let file_id = new_id();
    store.put(&file_id, bytes).map_err(|e| (500, "file_store_error", format!("could not store the asset: {}", e), None))?;
    let kind = def.get("kind").and_then(|k| k.as_str()).unwrap_or("image").to_string();
    let title = def.get("title").and_then(|t| t.as_str()).unwrap_or(name).to_string();
    let flags = json!({"use": def.get("use").cloned().unwrap_or(Value::Null)}).to_string();
    let at = now();
    let v = app.db.transaction(|| -> Result<i64, ApiErr> {
            let v: i64 = app.db.query_row("SELECT COALESCE(MAX(version), 0) FROM _asset_versions WHERE name = ?1", params![name], |r| r.get::<_, i64>(0)).map_err(crate::dberr)? + 1;
            app.db
                .execute(
                    &format!("INSERT INTO _asset_versions ({}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)", COLS),
                    params![name, v, file_id, sha, mime, bytes.len(), file_name, actor.name, at],
                )
                .map_err(crate::dberr)?;
            if current_version(&app.db, name).is_some() {
                app.db.execute("UPDATE _assets SET current_version = ?1, kind = ?2, title = ?3, flags = ?4 WHERE name = ?5", params![v, kind, title, flags, name]).map_err(crate::dberr)?;
            } else {
                app.db.execute("INSERT INTO _assets (name, kind, title, current_version, flags) VALUES (?1, ?2, ?3, ?4, ?5)", params![name, kind, title, v, flags]).map_err(crate::dberr)?;
            }
            audit(&app.db, "_asset", name, &format!("upload version {} ({}, {} bytes)", v, file_name, bytes.len()));
            Ok(v)
        });
    if !matches!(v, Ok(Ok(_))) {
        // not recorded, so its bytes are not kept either
        let _ = store.delete(&file_id);
    }
    let v = v.map_err(crate::dberr)??;
    Ok(json!({"name": name, "version": v, "mime": mime, "size": bytes.len(), "sha256": sha}))
}

/// Make an earlier version current again (admin only). Nothing is deleted.
pub fn restore(app: &App, actor: &Actor, name: &str, body: &Map<String, Value>) -> Result<Value, ApiErr> {
    need(actor, Scope::Owner)?;
    if !declared(&app.contract).contains_key(name) {
        return Err(undeclared(name));
    }
    let v = body.get("version").and_then(|v| v.as_i64()).ok_or((422, "bad_request", "send {\"version\": N}, the version to make current".to_string(), Some("version".to_string())))?;
    let found = version(&app.db, name, Some(v)).ok_or((404, "not_found", format!("asset `{}` has no version {}", name, v), Some("version".to_string())))?;
    app.db.execute("UPDATE _assets SET current_version = ?1 WHERE name = ?2", params![found.version, name]).map_err(crate::dberr)?;
    audit(&app.db, "_asset", name, &format!("restore version {}", found.version));
    Ok(json!({"name": name, "current_version": found.version}))
}

/// Which documents use an asset, as `Entity.document`.
pub fn used_by(contract: &Value, name: &str) -> Vec<String> {
    let mut out = vec![];
    for (ent, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for (doc, ddef) in edef.get("documents").and_then(|d| d.as_object()).into_iter().flatten() {
            if crate::documents::doc_asset_names(ddef).iter().any(|a| a == name) {
                out.push(format!("{}.{}", ent, doc));
            }
        }
    }
    out
}

/// Every asset the contract declares or the database holds, with its versions.
pub fn list(db: &Connection, contract: &Value) -> Value {
    let decl = declared(contract);
    let mut names: Vec<String> = decl.keys().cloned().collect();
    if let Ok(mut st) = db.prepare("SELECT name FROM _assets ORDER BY name") {
        if let Ok(rows) = st.query_map(params![], |r| r.get::<_, String>(0)) {
            for n in rows.flatten() {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
        }
    }
    let items: Vec<Value> = names
        .iter()
        .map(|n| {
            let def = decl.get(n);
            let cur = current_version(db, n);
            let vs = versions(db, n);
            let now_v = cur.and_then(|c| vs.iter().find(|v| v.version == c));
            json!({
                "name": n,
                "kind": def.and_then(|d| d.get("kind")).cloned().unwrap_or(json!("image")),
                "title": def.and_then(|d| d.get("title")).and_then(|t| t.as_str()).unwrap_or(n),
                "use": if def.map(documents_only).unwrap_or(true) { "documents" } else { "download" },
                "required": def.and_then(|d| d.get("required")).and_then(|r| r.as_bool()).unwrap_or(false),
                "declared": def.is_some(),
                "missing": def.is_some() && cur.is_none(),
                "current_version": cur,
                "mime": now_v.map(|v| json!(v.mime)).unwrap_or(Value::Null),
                "size": now_v.map(|v| json!(v.size)).unwrap_or(Value::Null),
                "used_by": used_by(contract, n),
                "versions": vs.iter().map(|v| v.json(cur.unwrap_or(0))).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({"items": items, "max_bytes": MAX_BYTES, "max_font_bytes": MAX_FONT_BYTES})
}

/// An asset's bytes for a direct download. Anyone signed in may download a
/// declared asset, except one marked `use: documents`, which only documents
/// show. An undeclared one is not served at all.
pub fn download(app: &App, name: &str, v: Option<i64>) -> Result<(Version, Option<Vec<u8>>), ApiErr> {
    let decl = declared(&app.contract);
    let def = decl.get(name).ok_or_else(|| undeclared(name))?;
    if documents_only(def) {
        return Err((403, "documents_only", format!("asset `{}` is only shown on documents and cannot be downloaded", name), None));
    }
    let store = app.files.as_ref().ok_or_else(no_store)?;
    let found = version(&app.db, name, v).ok_or((404, "not_found", format!("asset `{}` has no {}", name, v.map(|v| format!("version {}", v)).unwrap_or_else(|| "upload yet".to_string())), None))?;
    let bytes = store.get(&found.file_id).map_err(|e| (500, "file_store_error", format!("could not read the asset: {}", e), None))?;
    Ok((found, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_decide_the_type() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(b"<svg xmlns='http://www.w3.org/2000/svg'/>"), None);
        assert_eq!(sniff(b"<html><script>alert(1)</script>"), None);
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        for s in [&b""[..], b"f", b"fo", b"foo", b"foob", b"\xff\x00\x10"] {
            assert_eq!(unbase64(&base64(s)).unwrap(), s);
        }
        assert_eq!(unbase64("!!"), None);
    }

    #[test]
    fn a_font_upload_may_be_larger_than_the_request_cap() {
        let c = json!({"assets": {"cjk": {"kind": "font"}, "logo": {"kind": "image"}}});
        let ten = 10 * 1024 * 1024;
        assert_eq!(body_limit(&c, "PUT", "/api/v1/assets/cjk", ten), MAX_FONT_BYTES as u64);
        assert_eq!(body_limit(&c, "PUT", "/api/v1/assets/logo", ten), ten);
        assert_eq!(body_limit(&c, "POST", "/api/v1/assets/cjk", ten), ten);
        assert_eq!(body_limit(&c, "PUT", "/api/v1/assets/nope", ten), ten);
        assert_eq!(body_limit(&c, "PUT", "/api/v1/assets/cjk", 64 * 1024 * 1024), 64 * 1024 * 1024, "a higher host cap stands");
        assert!(too_large_message(MAX_FONT_BYTES as u64, ten, 10.0).contains("font asset may be at most 20 MB"));
    }

    #[test]
    fn contract_section() {
        let ok = json!({"assets": {"logo": {"kind": "image", "title": "Logo", "required": true}, "stamp": {"kind": "image", "use": "documents"}}});
        assert!(check(&ok).is_empty(), "{:?}", check(&ok));
        assert_eq!(check(&json!({"assets": {"Logo": {"kind": "image"}}})).len(), 1);
        assert!(check(&json!({"assets": {"font": {"kind": "font"}}})).is_empty());
        assert_eq!(check(&json!({"assets": {"x": {"kind": "video"}}})).len(), 1);
        assert_eq!(check(&json!({"assets": {"x": {"kind": "image", "use": "everyone"}}})).len(), 1);
        assert_eq!(check(&json!({"assets": ["logo"]})).len(), 1);
    }
}
