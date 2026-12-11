//! The Files page: `GET /api/v1/files` (MCP `list_files`) lists, in one place,
//! every file the person may open: files kept in a record's `file` field (an
//! uploaded document, a mail attachment) and the kept versions of documents
//! (an issued quotation's PDF). Nothing is stored for it and nothing is
//! copied: each item points at the file where it lives and at its record.
//!
//! ```yaml
//! entities:
//!   Document:
//!     file_kind: kind        # its files' document type is the record's `kind` (RFP, PO, ...)
//! ```
//!
//! - Who sees what: a file in a record field when the person may read that
//!   record and that field (what `GET /api/v1/files/{id}` checks); a kept
//!   version when they may read the record and open that version (what
//!   `GET /api/v1/documents/...` checks). Pending uploads, files a record let
//!   go of, and files linked into another record (`reuse`) are not listed
//!   again: a file appears once, with the record that owns it.
//! - Each item: `{key, source: file|document, name, mime, type, size, at,
//!   kind, entity, entity_title, record_id, record_label, url}`, plus
//!   `file_id` and `field` for a file, `doc` and `version` for a kept version.
//!   `type` is the file type worked out from the media type and name (pdf,
//!   image, spreadsheet, document, presentation, text, archive, email, other).
//!   `kind` is the document type: a kept version's document title
//!   (Quotation), the `file_kind` field's value of the record when its entity
//!   names one and it is set, else the entity's title. `record_label` is null
//!   when the person may not read a field the record's name is made from.
//! - Query: `q` (text in the name, the record's name or the kind, ignoring
//!   case), `type`, `kind`, `entity` (exact), `sort` (`name`, `at`, `size`,
//!   `kind`, `type`, `-` first for descending; default `-at`), `limit`
//!   (default 50, at most 200) and `offset`. The answer has `items`, `total`
//!   (after the filters), `next_offset` when more follow, and `types` and
//!   `kinds`: each with how many files the person may see, for the filters.
use crate::auth::Actor;
use crate::{access, labels, pct, ApiErr, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};

const LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;

/// The file type of a media type and file name, for filtering.
pub fn file_type(mime: &str, name: &str) -> &'static str {
    let m = mime.to_ascii_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let is = |exts: &[&str]| exts.contains(&ext.as_str());
    if m == "application/pdf" || ext == "pdf" {
        "pdf"
    } else if m.starts_with("image/") || is(&["png", "jpg", "jpeg", "gif", "webp", "heic", "svg"]) {
        "image"
    } else if m.contains("spreadsheet") || m.contains("excel") || m == "text/csv" || is(&["xlsx", "xls", "csv", "ods", "numbers"]) {
        "spreadsheet"
    } else if m.contains("presentation") || m.contains("powerpoint") || is(&["pptx", "ppt", "odp", "key"]) {
        "presentation"
    } else if m.contains("wordprocessing") || m == "application/msword" || m == "application/rtf" || is(&["docx", "doc", "odt", "rtf", "pages"]) {
        "document"
    } else if m == "message/rfc822" || m == "application/vnd.ms-outlook" || is(&["eml", "msg"]) {
        "email"
    } else if m.contains("zip") || m.contains("compressed") || is(&["zip", "7z", "rar", "gz", "tar"]) {
        "archive"
    } else if m.starts_with("text/") || is(&["txt", "md", "json", "xml", "html", "htm"]) {
        "text"
    } else {
        "other"
    }
}

/// Contract checks for `file_kind`.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (name, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        let Some(k) = edef.get("file_kind") else { continue };
        let at = format!("{}.file_kind", name);
        let Some(f) = k.as_str() else {
            errs.push(format!("{}: name a field of {}", at, name));
            continue;
        };
        match edef.get("fields").and_then(|fs| fs.get(f)).and_then(|d| d.get("type")).and_then(|t| t.as_str()) {
            Some("enum" | "text") => {}
            Some(t) => errs.push(format!("{}: `{}` is a {} field; the document type needs an enum or text field", at, f, t)),
            None => errs.push(format!("{}: {} has no field `{}`", at, name, f)),
        }
    }
    errs
}

fn entity_title(edef: &Value, ent: &str) -> String {
    edef.get("title").and_then(|t| t.as_str()).unwrap_or(ent).to_string()
}

/// What one person may see of one entity, worked out once.
struct Seen {
    hidden: std::collections::BTreeSet<String>,
    label: Option<String>,
}

/// Every file and kept version this person may open, newest first.
pub fn all(db: &Connection, contract: &Value, actor: &Actor) -> Result<Vec<Value>, ApiErr> {
    let entities = contract.get("entities").and_then(|e| e.as_object()).cloned().unwrap_or_default();
    let mut seen: HashMap<String, Seen> = HashMap::new();
    let mut records: HashMap<(String, String), Option<Value>> = HashMap::new();
    let links = access::Links::new(db, contract);
    let mut record = |ent: &str, id: &str, edef: &Value| -> Option<Value> {
        records
            .entry((ent.to_string(), id.to_string()))
            .or_insert_with(|| crate::get_one(db, ent, id).ok().filter(|r| access::can_with(&links, edef, actor, "read", r)))
            .clone()
    };
    let mut seen_of = |ent: &str, edef: &Value| -> (std::collections::BTreeSet<String>, Option<String>) {
        let s = seen.entry(ent.to_string()).or_insert_with(|| Seen { hidden: access::hidden(contract, edef, actor), label: labels::template_for(contract, edef, actor) });
        (s.hidden.clone(), s.label.clone())
    };
    let mut out = vec![];
    // files kept in record fields
    let mut rows: Vec<(String, String, String, i64, String, String, String, String)> = vec![];
    let mut st = db
        .prepare("SELECT id, name, mime, size, created_at, entity, record_id, field FROM _files WHERE record_id IS NOT NULL AND detached_at IS NULL")
        .map_err(crate::dberr)?;
    let it = st
        .query_map(crate::params![], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?))
        })
        .map_err(crate::dberr)?;
    rows.extend(it.flatten());
    drop(st);
    for (fid, name, mime, size, at, ent, rid, field) in rows {
        let Some(edef) = entities.get(&ent) else { continue };
        if edef.get("fields").and_then(|fs| fs.get(&field)).is_none() {
            continue;
        }
        let (hidden, label) = seen_of(&ent, edef);
        if hidden.contains(&field) {
            continue;
        }
        let Some(rec) = record(&ent, &rid, edef) else { continue };
        let kind = edef
            .get("file_kind")
            .and_then(|k| k.as_str())
            .filter(|k| !hidden.contains(*k))
            .and_then(|k| rec.get(k))
            .and_then(|v| v.as_str())
            .filter(|v| !v.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| entity_title(edef, &ent));
        out.push(json!({"key": format!("file:{}", fid), "source": "file", "file_id": fid, "field": field,
            "name": name, "mime": mime, "type": file_type(&mime, &name), "size": size, "at": at, "kind": kind,
            "entity": ent, "entity_title": entity_title(edef, &ent), "record_id": rid,
            "record_label": label.as_deref().and_then(|t| labels::name(db, edef, t, &rec)), "url": format!("/api/v1/files/{}", fid)}));
    }
    // kept versions of documents
    for k in crate::documents::kept_files(db, contract, actor) {
        let ent = k["entity"].as_str().unwrap_or_default().to_string();
        let rid = k["record_id"].as_str().unwrap_or_default().to_string();
        let Some(edef) = entities.get(&ent) else { continue };
        let (_, label) = seen_of(&ent, edef);
        let rec = record(&ent, &rid, edef);
        let name = k["name"].as_str().unwrap_or_default().to_string();
        let mime = k["mime"].as_str().unwrap_or_default().to_string();
        let mut item = json!({"key": format!("doc:{}/{}/{}/{}", ent, rid, k["doc"].as_str().unwrap_or_default(), k["version"]), "source": "document",
            "doc": k["doc"], "version": k["version"], "name": name, "mime": mime, "type": file_type(&mime, &name), "size": k["size"],
            "at": k["at"], "kind": k["title"], "entity": ent, "entity_title": entity_title(edef, &ent), "record_id": rid,
            "record_label": rec.as_ref().and_then(|r| label.as_deref().and_then(|t| labels::name(db, edef, t, r))), "url": k["url"]});
        if let Some(template) = k.get("template") {
            item["template"] = template.clone();
        }
        out.push(item);
    }
    out.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
    Ok(out)
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string()
}

/// `GET /api/v1/files?q=&type=&kind=&entity=&sort=&limit=&offset=`.
pub fn run(db: &Connection, contract: &Value, actor: &Actor, query: &str) -> Result<Value, ApiErr> {
    let mut q: Map<String, Value> = Map::new();
    for kv in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        q.insert(pct(k), Value::String(pct(v)));
    }
    let known = ["q", "type", "kind", "entity", "sort", "limit", "offset"];
    if let Some(k) = q.keys().find(|k| !known.contains(&k.as_str())) {
        return Err((400, "bad_request", format!("unknown parameter `{}`; use {}", k, known.join(", ")), None));
    }
    list(db, contract, actor, &Value::Object(q))
}

/// The same, from a JSON object (MCP `list_files`).
pub fn list(db: &Connection, contract: &Value, actor: &Actor, a: &Value) -> Result<Value, ApiErr> {
    let s = |k: &str| a.get(k).map(|v| match v { Value::String(s) => s.trim().to_string(), Value::Number(n) => n.to_string(), _ => String::new() }).unwrap_or_default();
    let bad = |m: String| -> ApiErr { (400, "bad_request", m, None) };
    let num = |k: &str, def: usize| -> Result<usize, ApiErr> {
        let v = s(k);
        if v.is_empty() { Ok(def) } else { v.parse::<usize>().map_err(|_| bad(format!("`{}` must be a whole number", k))) }
    };
    let limit = num("limit", LIMIT)?.clamp(1, MAX_LIMIT);
    let offset = num("offset", 0)?;
    let sort = { let v = s("sort"); if v.is_empty() { "-at".to_string() } else { v } };
    let (desc, key) = match sort.strip_prefix('-') { Some(k) => (true, k.to_string()), None => (false, sort.clone()) };
    if !["name", "at", "size", "kind", "type"].contains(&key.as_str()) {
        return Err(bad(format!("`sort` takes name, at, size, kind or type (with - first for descending), not `{}`", sort)));
    }
    let every = all(db, contract, actor)?;
    let mut types: BTreeMap<String, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for f in &every {
        *types.entry(text(f, "type")).or_default() += 1;
        *kinds.entry(text(f, "kind")).or_default() += 1;
    }
    let needle = s("q").to_lowercase();
    let (ty, kind, ent) = (s("type"), s("kind"), s("entity"));
    let mut items: Vec<Value> = every
        .into_iter()
        .filter(|f| ty.is_empty() || text(f, "type") == ty)
        .filter(|f| kind.is_empty() || text(f, "kind") == kind)
        .filter(|f| ent.is_empty() || text(f, "entity") == ent)
        .filter(|f| needle.is_empty() || ["name", "record_label", "kind"].iter().any(|k| text(f, k).to_lowercase().contains(&needle)))
        .collect();
    if key != "at" || !desc {
        items.sort_by(|a, b| {
            let o = if key == "size" { a["size"].as_i64().cmp(&b["size"].as_i64()) } else { text(a, &key).to_lowercase().cmp(&text(b, &key).to_lowercase()) };
            let o = o.then_with(|| b["at"].as_str().cmp(&a["at"].as_str()));
            if desc { o.reverse() } else { o }
        });
    }
    let total = items.len();
    let page: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
    let next = (offset + page.len() < total).then_some(offset + page.len());
    let count = |m: BTreeMap<String, usize>| -> Vec<Value> { m.into_iter().map(|(k, n)| json!({"value": k, "count": n})).collect() };
    Ok(json!({"items": page, "total": total, "next_offset": next, "types": count(types), "kinds": count(kinds)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_types_come_from_the_media_type_or_the_name() {
        assert_eq!(file_type("application/pdf", "x"), "pdf");
        assert_eq!(file_type("application/octet-stream", "Quote.PDF"), "pdf");
        assert_eq!(file_type("image/jpeg", "card"), "image");
        assert_eq!(file_type("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "a.xlsx"), "spreadsheet");
        assert_eq!(file_type("text/csv", "a.csv"), "spreadsheet");
        assert_eq!(file_type("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "a.docx"), "document");
        assert_eq!(file_type("application/vnd.openxmlformats-officedocument.presentationml.presentation", "a.pptx"), "presentation");
        assert_eq!(file_type("message/rfc822", "a.eml"), "email");
        assert_eq!(file_type("application/zip", "a.zip"), "archive");
        assert_eq!(file_type("text/plain", "a.txt"), "text");
        assert_eq!(file_type("application/octet-stream", "a.bin"), "other");
    }
}
