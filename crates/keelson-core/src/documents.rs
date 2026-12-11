//! Documents: quotations, invoices, orders, certificates, described in the
//! contract as a `layout` of blocks (the default, see `blocks.rs`: drawn as
//! HTML and as a PDF Keelson makes itself) or, as the advanced option, a free
//! HTML `template` (screen and browser print only).
//!
//! ```yaml
//! entities:
//!   Quotation:
//!     documents:
//!       quotation:
//!         title: Quotation
//!         audience: customer            # internal (default) | customer | supplier
//!         lines: { entity: QuotationLine, via: quotation, sort: position }
//!         filename: "{number}.html"
//!         freeze_on: issue              # a move of the lifecycle
//!         layout:                       # or `template: |` (HTML, MiniJinja)
//!           - header: { logo: logo, title: QUOTATION }
//! ```
//!
//! - A document has exactly one of `layout` (with optional `page` and
//!   `style`) and `template`. A layout document is served as HTML and, with
//!   `?format=pdf`, as a PDF; a kept version keeps both.
//! - The template language is MiniJinja (Jinja2), HTML-escaped by default,
//!   with a fuel limit (a runaway loop stops) and no loader: no includes, no
//!   files, no network. Helpers: `money`, `date`, `asset`, `image`, `nl2br`.
//! - **What it shows.** A document never shows the viewer anything they could
//!   not read themselves: fields, computed values, rollups and lookups follow
//!   the viewer's read rules (entity `access` included), and `lines` are only
//!   the lines the viewer may read. For `customer` and `supplier` documents,
//!   a field with any `read` list is left out as well, and so is everything
//!   worked out from one (what someone with no role could not read, entity
//!   `access` set aside), even when an admin renders it. The HTML, the data
//!   object (`?format=json`) and MCP `get_document_data` carry exactly the
//!   same filtered data.
//! - **Freeze.** When the record makes the `freeze_on` move, the document is
//!   rendered once, inside the write, from the record exactly as that write
//!   stores it (its lines' values that read it through their link included),
//!   with the rights of whoever makes the move, and kept: the HTML in the
//!   file store (or in the database on a host without one) and a `_documents`
//!   row saying which contract and asset versions it used. A render that
//!   fails refuses the move, and nothing is written to the file store until
//!   every document of the move is rendered. In a batch, documents are
//!   rendered at its end, after its rules, from the records as it leaves
//!   them, and their files are deleted if the batch fails. Making the move
//!   again (a revised quotation re-issued) keeps a new version; older ones
//!   stay readable. A kept version opens, and the list names its file, hash
//!   and size, only for someone who could read every field and line it shows
//!   (see `may_open`).
//! - **Who may issue.** A customer or supplier document must not silently
//!   leave out what its audience would be shown: someone who may not read a
//!   field, total, lookup or line it would show cannot make the move (403).
//! - **File name.** `filename` is filled from the data object, so it never
//!   shows a viewer more than the document does: a customer or supplier
//!   document's may only name what its audience may see (checked with the
//!   contract), and an internal document's is made from the viewer's view.
//! - **Numbers.** Everything a write could be refused for (who may issue,
//!   bytes the host is still fetching) is checked before a number is taken
//!   (`prepare`). Where a failed write cannot be undone (the Cloudflare
//!   Worker), each document is also rendered first with the number the record
//!   will most likely get, so one that cannot be made uses no number. Still
//!   possible there: a template that fails only for the exact number given
//!   (another record took the likely one), or the database failing mid-write.
//! - **Deleted records.** Their kept documents stay in `_documents` and the
//!   file store, as the record of what was sent, but no route reaches them
//!   once the record is gone (404).
use crate::db::OptionalExtension;
use crate::auth::{Actor, Scope};
use crate::files::FileStore;
use crate::{access, audit, get_one, lookups, new_id, now, params, ApiErr, App, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;

mod templates;
pub(crate) use templates::{before_write as templates_before_write, check_contract_change, check_pending_write as check_pending_template_write, check_write as check_template_write, lock_writes as lock_template_writes};
pub(crate) use templates::{case_diagnostics, check_live_templates, log_diagnostic as log_template_diagnostic, scope_write_access as scope_template_write_access, TEMPLATE_ERROR_CODE, WRITE_ERROR};
pub use templates::{check_restore as check_restored_templates, enabled as has_record_templates, set_logger as set_template_logger, TemplateRef};
use templates::{combine_write_errors, resolve_definition, Disclosure, Resolved};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _documents (id TEXT PRIMARY KEY, entity TEXT NOT NULL, record_id TEXT NOT NULL, doc TEXT NOT NULL, version INTEGER NOT NULL, \
file_id TEXT, html TEXT, sha256 TEXT NOT NULL, size BIGINT NOT NULL, contract_version INTEGER, assets TEXT, data TEXT, hidden TEXT, filename TEXT, rendered_at TEXT NOT NULL, rendered_by TEXT, \
pdf_file_id TEXT, pdf TEXT, pdf_size BIGINT, origin TEXT, template_ref TEXT, UNIQUE (entity, record_id, doc, version));";

/// Adds PDF and provenance columns to older `_documents` tables.
pub fn migrate(db: &Connection) {
    if db.query_row("SELECT COUNT(pdf_size) FROM _documents", params![], |r| r.get::<_, i64>(0)).is_err() {
        for col in ["pdf_file_id TEXT", "pdf TEXT", "pdf_size BIGINT"] {
            let _ = db.execute(&format!("ALTER TABLE _documents ADD COLUMN {}", col), params![]);
        }
    }
    for col in ["origin", "template_ref"] {
        let missing = if db.is_postgres() {
            db.query_row(
                "SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = '_documents' AND column_name = ?1",
                params![col], |_| Ok(()),
            ).optional().is_ok_and(|found| found.is_none())
        } else {
            db.query_row(&format!("SELECT {col} FROM _documents WHERE 1 = 0"), params![], |_| Ok(())).optional().is_err()
        };
        if missing {
            let _ = db.execute(&format!("ALTER TABLE _documents ADD COLUMN {col} TEXT"), params![]);
        }
    }
}

/// Instructions a render may run (MiniJinja fuel): this much, plus
/// `FUEL_PER_LINE` for each line the document lists. The sample quotation uses
/// about 120 a line and 200 besides (measured in `fuel_scales_with_lines`), so
/// this leaves more than a hundredfold headroom at any length, for templates
/// that do more per line; a loop that never ends still uses it up.
pub const FUEL: u64 = 2_000_000;
pub const FUEL_PER_LINE: u64 = 20_000;
/// The largest template a contract may hold.
pub const MAX_TEMPLATE: usize = 256 * 1024;
pub const AUDIENCES: [&str; 3] = ["internal", "customer", "supplier"];

thread_local! {
    /// The file store of the workspace this thread is serving, for the record
    /// write path (which sees only the database and the contract). `route()`
    /// sets it on every request, as `set_ctx` does for the audit log.
    static STORE: RefCell<Option<Rc<dyn FileStore>>> = RefCell::new(None);
}

pub fn set_store(store: Option<Rc<dyn FileStore>>) {
    STORE.with(|s| *s.borrow_mut() = store);
}

/// The file store set on this thread (to put it back after a dry run).
pub fn current_store() -> Option<Rc<dyn FileStore>> {
    store()
}

fn store() -> Option<Rc<dyn FileStore>> {
    STORE.with(|s| s.borrow().clone())
}

/// The documents an entity declares.
pub fn defs(edef: &Value) -> Map<String, Value> {
    edef.get("documents").and_then(|d| d.as_object()).cloned().unwrap_or_default()
}

fn audience(ddef: &Value) -> &str {
    ddef.get("audience").and_then(|a| a.as_str()).unwrap_or("internal")
}

/// Someone with no role at all: what a customer or supplier document may show.
fn outsider() -> Actor {
    Actor { via: crate::auth::Via::Screen, client: None, owner: None, key: false, name: String::new(), scope: Scope::Use, roles: vec![], all_data: false }
}

/// The fields of `ent` a customer or supplier document leaves out whoever
/// prints it: those with a `read` list, and everything worked out from one,
/// as access.rs works it out for someone with no role. Entity `access` rules
/// are set aside here (they decide which records someone works with, and a
/// no-role actor reads no record of an entity with rules, which would hide
/// every lookup and rollup); they are applied with the viewer's own rights in
/// `hidden_for`, which adds the viewer's hidden fields to these.
fn outside_hidden(contract: &Value, ent: &str) -> BTreeSet<String> {
    let open = without_access(contract);
    match open.get("entities").and_then(|e| e.get(ent)) {
        Some(edef) => access::hidden(&open, edef, &outsider()),
        None => BTreeSet::new(),
    }
}

/// The contract with every entity's `access` rules set aside (see `outside_hidden`).
fn without_access(contract: &Value) -> Value {
    let mut open = contract.clone();
    for (_, e) in open.get_mut("entities").and_then(|e| e.as_object_mut()).into_iter().flatten() {
        if let Some(o) = e.as_object_mut() {
            o.remove("access");
        }
    }
    open
}

/// Would a customer or supplier document leave out the value `path` reads
/// through links from a record of `ent` (a field on the way has a `read` list)?
pub(crate) fn outside_path_hidden(contract: &Value, ent: &str, path: &[String]) -> bool {
    let open = without_access(contract);
    match open.get("entities").and_then(|e| e.get(ent)) {
        Some(edef) => access::lookup_hidden(&open, edef, &outsider(), path),
        None => true,
    }
}

/// The image paths through links (`issuing_company.logo`) a document shows
/// that this person may not read (a field with a `read` list on the way, or
/// an entity they may not read every record of), as `a.b`; for a customer
/// or supplier document also those its audience may not see.
fn hidden_paths_for(contract: &Value, ent: &str, edef: &Value, ddef: &Value, viewer: &Actor) -> BTreeSet<String> {
    let outside = audience(ddef) != "internal";
    crate::blocks::image_paths(ddef)
        .into_iter()
        .filter(|p| access::lookup_hidden(contract, edef, viewer, p) || (outside && outside_path_hidden(contract, ent, p)))
        .map(|p| p.join("."))
        .collect()
}

// ---- reading a template without running it

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The asset names a template asks for with `asset('name')`.
pub fn asset_names(t: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut rest = t;
    while let Some(i) = rest.find("asset(") {
        let before = rest[..i].chars().last();
        rest = &rest[i + "asset(".len()..];
        if before.map(is_ident).unwrap_or(false) {
            continue;
        }
        let r = rest.trim_start();
        let Some(q) = r.chars().next().filter(|c| *c == '\'' || *c == '"') else { continue };
        if let Some(end) = r[1..].find(q) {
            let name = r[1..1 + end].to_string();
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// The names read as `var.name` in a template.
fn attrs_of(t: &str, var: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let pat = format!("{}.", var);
    let mut start = 0;
    while let Some(i) = t[start..].find(&pat) {
        let at = start + i;
        start = at + pat.len();
        if t[..at].chars().last().map(|c| is_ident(c) || c == '.').unwrap_or(false) {
            continue;
        }
        let name: String = t[start..].chars().take_while(|c| is_ident(*c)).collect();
        if !name.is_empty() {
            out.insert(name);
        }
    }
    out
}

/// The loop variables a template binds to `lines` (`{% for line in lines %}`).
fn line_vars(t: &str) -> Vec<String> {
    let words: Vec<&str> = t.split(|c: char| !is_ident(c)).filter(|w| !w.is_empty()).collect();
    let mut out = vec![];
    for w in words.windows(4) {
        if w[0] == "for" && w[2] == "in" && w[3] == "lines" && !out.contains(&w[1].to_string()) {
            out.push(w[1].to_string());
        }
    }
    out
}

fn has_member(edef: &Value, name: &str) -> bool {
    crate::declared(edef, name)
}

/// Checks the `documents` of every entity: shape, template syntax, the
/// assets it names, the fields it reads, and what its audience may see.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    let ents = contract.get("entities").and_then(|e| e.as_object()).cloned().unwrap_or_default();
    let declared_assets = crate::assets::declared(contract);
    for (ename, edef) in &ents {
        let Some(docs) = edef.get("documents") else { continue };
        let Some(docs) = docs.as_object() else {
            errs.push(format!("{}.documents: must be a map of documents, e.g. {{ quotation: {{ title: Quotation, template: ... }} }}", ename));
            continue;
        };
        let moves: Vec<&str> = edef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).into_iter().flatten().filter_map(|t| t.get("name").and_then(|n| n.as_str())).collect();
        for (dname, ddef) in docs {
            let at = format!("{}.documents.{}", ename, dname);
            if dname.is_empty() || !dname.chars().all(is_ident) {
                errs.push(format!("{}: a document name must be letters, digits and '_'", at));
            }
            let Some(o) = ddef.as_object() else {
                errs.push(format!("{}: must be a map with at least a `layout` (or a `template`)", at));
                continue;
            };
            const OPTIONS: [&str; 11] = ["title", "audience", "layout", "page", "style", "template", "lines", "filename", "freeze_on", "layout_from", "when"];
            for k in o.keys() {
                if !OPTIONS.contains(&k.as_str()) {
                    errs.push(format!("{}: unknown option `{}` (use {})", at, k, OPTIONS.join(", ")));
                }
            }
            if let Some(from) = ddef.get("layout_from") {
                errs.extend(templates::check(contract, &at, ddef, from));
            }
            let aud = ddef.get("audience").map(|a| a.as_str().unwrap_or("?")).unwrap_or("internal");
            if !AUDIENCES.contains(&aud) {
                errs.push(format!("{}.audience: must be internal, customer or supplier, not `{}`", at, aud));
            }
            if let Some(f) = ddef.get("freeze_on") {
                match f.as_str() {
                    Some(m) if moves.contains(&m) => {}
                    _ => errs.push(format!("{}.freeze_on: must name a move of {}; use one of: {}", at, ename, if moves.is_empty() { "(it has no named moves)".to_string() } else { moves.join(", ") })),
                }
            }
            let fixed = aud != "internal";
            let hide = if fixed { outside_hidden(contract, ename) } else { BTreeSet::new() };
            if let Some(condition) = ddef.get("when") {
                let path = format!("{at}.when");
                if let Some(src) = condition.as_str() {
                    let errors = crate::changes::expr_errors(contract, &path, ename, edef, src, &crate::META);
                    if errors.is_empty() && fixed {
                        if let Ok(expr) = keelson_expr::parse(src) {
                            for field in keelson_expr::paths(&expr) {
                                let hidden = match field.as_slice() {
                                    [name] => hide.contains(name),
                                    _ => outside_path_hidden(contract, ename, &field),
                                };
                                if hidden {
                                    errs.push(format!("{path}: `{}` is not shown to a {aud}", field.join(".")));
                                }
                            }
                        }
                    }
                    errs.extend(errors);
                } else {
                    errs.push(format!("{path}: must be a record expression"));
                }
            }
            if let Some(f) = ddef.get("filename") {
                match f.as_str() {
                    None => errs.push(format!("{}.filename: must be text such as \"{{number}}.html\"", at)),
                    Some(p) => {
                        for name in placeholders(p) {
                            if !has_member(edef, &name) {
                                errs.push(format!("{}.filename: `{{{}}}` is not a field of {}", at, name, ename));
                            } else if hide.contains(&name) {
                                errs.push(format!("{}.filename: `{{{}}}` is not shown to a {} (it has a `read` list, or is worked out from one); a {} document's file name cannot show it", at, name, aud, aud));
                            }
                        }
                    }
                }
            }
            let mut line_def: Option<&Value> = None;
            if let Some(l) = ddef.get("lines") {
                let le = l.get("entity").and_then(|e| e.as_str()).unwrap_or("");
                let via = l.get("via").and_then(|e| e.as_str()).unwrap_or("");
                match ents.get(le) {
                    None => errs.push(format!("{}.lines.entity: must name an entity; `{}` is not one", at, le)),
                    Some(ld) => {
                        let v = ld.get("fields").and_then(|f| f.get(via));
                        if v.and_then(|v| v.get("type")).and_then(|t| t.as_str()) != Some("ref") || v.and_then(|v| v.get("entity")).and_then(|t| t.as_str()) != Some(ename.as_str()) {
                            errs.push(format!("{}.lines.via: must be a ref field on {} that points to {}", at, le, ename));
                        }
                        if let Some(s) = l.get("sort") {
                            let s = s.as_str().unwrap_or("");
                            if !has_member(ld, s.trim_start_matches('-')) {
                                errs.push(format!("{}.lines.sort: `{}` is not a field of {}", at, s, le));
                            }
                        }
                        line_def = Some(ld);
                    }
                }
            }
            match (ddef.get("layout"), ddef.get("template")) {
                (Some(_), Some(_)) => {
                    errs.push(format!("{}: has both `layout` and `template`; keep one (a layout of blocks is the default, a template is free HTML)", at));
                    continue;
                }
                (Some(_), None) => {
                    errs.extend(check_layout(contract, ename, dname, ddef));
                    continue;
                }
                (None, None) => {
                    errs.push(format!("{}: needs a `layout` (a list of blocks: {}) or, for free HTML, a `template`", at, crate::blocks::BLOCKS.join(", ")));
                    continue;
                }
                (None, Some(_)) => {
                    for k in ["page", "style"] {
                        if ddef.get(k).is_some() {
                            errs.push(format!("{}.{}: is for a `layout`; a template sets its page and style in its own HTML", at, k));
                        }
                    }
                }
            }
            let Some(t) = ddef.get("template").and_then(|t| t.as_str()) else {
                errs.push(format!("{}: needs a `template` (the document as HTML with {{{{ record.field }}}} placeholders)", at));
                continue;
            };
            if t.len() > MAX_TEMPLATE {
                errs.push(format!("{}.template: is longer than {} KB", at, MAX_TEMPLATE / 1024));
                continue;
            }
            if let Err(e) = environment(Arc::default()).template_from_str(t) {
                errs.push(format!("{}.template: {}", at, e));
                continue;
            }
            for a in asset_names(t) {
                if !declared_assets.contains_key(&a) {
                    errs.push(format!("{}.template: asset('{}') is not declared; add it under `assets` in the contract", at, a));
                }
            }
            // the fields it reads, and whether its audience may see them
            for f in attrs_of(t, "record") {
                if !has_member(edef, &f) {
                    errs.push(format!("{}.template: record.{} is not a field of {}", at, f, ename));
                } else if hide.contains(&f) {
                    errs.push(format!("{}.template: record.{} is not shown to a {} (it has a `read` list, or is worked out from one); a {} document cannot show it", at, f, aud, aud));
                }
            }
            let vars = line_vars(t);
            match line_def {
                Some(ld) => {
                    let le = ddef.pointer("/lines/entity").and_then(|e| e.as_str()).unwrap_or("");
                    let lhide = if fixed { outside_hidden(contract, le) } else { BTreeSet::new() };
                    let _ = ld;
                    for v in &vars {
                        for f in attrs_of(t, v) {
                            if !has_member(ld, &f) {
                                errs.push(format!("{}.template: {}.{} is not a field of {}", at, v, f, le));
                            } else if lhide.contains(&f) {
                                errs.push(format!("{}.template: {}.{} is not shown to a {} (it has a `read` list, or is worked out from one); a {} document cannot show it", at, v, f, aud, aud));
                            }
                        }
                    }
                }
                None if !vars.is_empty() => errs.push(format!("{}.template: loops over `lines`, but the document has no `lines` (add lines: {{ entity, via, sort }})", at)),
                None => {}
            }
        }
    }
    errs
}

/// The same block checks for the contract's fallback and a record's layout.
fn check_layout(contract: &Value, ent: &str, name: &str, ddef: &Value) -> Vec<String> {
    let edef = &contract["entities"][ent];
    let aud = audience(ddef);
    let line_ent = line_entity(contract, ddef).map(|(ent, def, _)| (ent, def));
    let hide = if aud != "internal" { outside_hidden(contract, ent) } else { BTreeSet::new() };
    let lhide = line_ent.filter(|_| aud != "internal").map(|(ent, _)| outside_hidden(contract, ent)).unwrap_or_default();
    let scope = crate::blocks::Scope { contract, at: format!("{ent}.documents.{name}"), ent, edef, line_ent,
        hide: &hide, lhide: &lhide, aud, assets: &crate::assets::declared(contract) };
    crate::blocks::check(&scope, ddef)
}

/// `{name}` placeholders in a file name pattern.
fn placeholders(p: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = p;
    while let Some(i) = rest.find('{') {
        rest = &rest[i + 1..];
        if let Some(j) = rest.find('}') {
            out.push(rest[..j].trim().to_string());
            rest = &rest[j + 1..];
        }
    }
    out
}

// ---- the template engine

/// `1234.5` → `1,234.50`.
pub fn money(x: f64) -> String {
    if !x.is_finite() {
        return String::new();
    }
    let s = format!("{:.2}", x.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{}{}.{}", if x < 0.0 && s != "0.00" { "-" } else { "" }, grouped, frac)
}

fn number_of(v: &minijinja::Value) -> Option<f64> {
    if let Some(s) = v.as_str() {
        return s.trim().replace(',', "").parse::<f64>().ok();
    }
    f64::try_from(v.clone()).ok()
}

/// `date(value, 'DD/MM/YYYY')`, the same formatting as the `date` function of
/// expressions, in the workspace's time zone.
fn format_date(v: &minijinja::Value, fmt: &str) -> String {
    match v.as_str().filter(|s| !s.is_empty()) {
        Some(s) => format_date_str(s, fmt),
        None => String::new(),
    }
}

pub(crate) fn format_date_str(s: &str, fmt: &str) -> String {
    let mut b = json!({"v": s, "f": fmt});
    if let Some(c) = keelson_engine::clock() {
        c.bind(&mut b);
    }
    match keelson_expr::parse("date(v, f)").and_then(|e| keelson_expr::eval(&e, &b)) {
        Ok(Value::String(out)) => out,
        _ => s.to_string(),
    }
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

fn nl2br(v: &minijinja::Value) -> minijinja::Value {
    if v.is_undefined() || v.is_none() {
        return minijinja::Value::from_safe_string(String::new());
    }
    // a value already marked safe keeps its markup; anything else is escaped first
    let s = if v.is_safe() { v.to_string() } else { escape_html(&v.to_string()) };
    minijinja::Value::from_safe_string(s.replace("\r\n", "\n").replace('\n', "<br>\n"))
}

/// What a render may show besides the data: assets by name and images from
/// file fields by file id, as (type, bytes), read before the render starts.
#[derive(Default)]
pub struct Embeds {
    pub assets: HashMap<String, (String, Arc<Vec<u8>>)>,
    pub images: HashMap<String, (String, Arc<Vec<u8>>)>,
    /// Why an asset could not be read, said if the document asks for it.
    pub missing: HashMap<String, String>,
    pub placeholders: BTreeMap<String, String>,
}

/// The fuel a render of a document with this many lines may use.
fn fuel_for(lines: usize) -> u64 {
    FUEL.saturating_add(FUEL_PER_LINE.saturating_mul(lines as u64))
}

fn environment(embeds: Arc<Embeds>) -> minijinja::Environment<'static> {
    environment_with(embeds, FUEL)
}

fn environment_with(embeds: Arc<Embeds>, fuel: u64) -> minijinja::Environment<'static> {
    let mut env = minijinja::Environment::new();
    env.set_auto_escape_callback(|_| minijinja::AutoEscape::Html);
    env.set_fuel(Some(fuel));
    env.set_recursion_limit(100);
    // escaped here and marked safe, so `30/11/2026` is not written as `30&#x2f;11&#x2f;2026`
    let money_of = |v: minijinja::Value| minijinja::Value::from_safe_string(number_of(&v).map(money).unwrap_or_default());
    let date_of = |v: minijinja::Value, f: Option<String>| minijinja::Value::from_safe_string(escape_html(&format_date(&v, f.as_deref().unwrap_or("DD/MM/YYYY"))));
    env.add_function("money", money_of);
    env.add_filter("money", money_of);
    env.add_function("date", date_of);
    env.add_filter("date", date_of);
    env.add_function("nl2br", |v: minijinja::Value| nl2br(&v));
    env.add_filter("nl2br", |v: minijinja::Value| nl2br(&v));
    let e = embeds.clone();
    env.add_function("asset", move |name: String| -> Result<minijinja::Value, minijinja::Error> {
        e.assets
            .get(&name)
            .map(|(m, b)| minijinja::Value::from_safe_string(crate::assets::data_url(m, b)))
            .ok_or_else(|| minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, e.missing.get(&name).cloned().unwrap_or_else(|| format!("asset `{}` is not available", name))))
    });
    let e = embeds;
    env.add_function("image", move |v: minijinja::Value| -> minijinja::Value {
        let first = if v.as_str().is_none() && v.len().is_some() && v.get_attr("id").map(|i| i.is_undefined()).unwrap_or(true) { v.get_item_by_index(0).unwrap_or_default() } else { v };
        let id = match first.as_str() {
            Some(s) => s.to_string(),
            None => first.get_attr("id").ok().and_then(|i| i.as_str().map(String::from)).unwrap_or_default(),
        };
        e.images.get(&id).map(|(m, b)| minijinja::Value::from_safe_string(crate::assets::data_url(m, b))).unwrap_or_else(|| minijinja::Value::from(""))
    });
    env
}

fn to_mj(v: &Value) -> minijinja::Value {
    match v {
        Value::Null => minijinja::Value::from(()),
        Value::Bool(b) => minijinja::Value::from(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => minijinja::Value::from(i),
            None => minijinja::Value::from(n.as_f64().unwrap_or(0.0)),
        },
        Value::String(s) => minijinja::Value::from(s.as_str()),
        Value::Array(a) => minijinja::Value::from(a.iter().map(to_mj).collect::<Vec<_>>()),
        Value::Object(o) => minijinja::Value::from(o.iter().map(|(k, v)| (k.clone(), to_mj(v))).collect::<BTreeMap<String, minijinja::Value>>()),
    }
}

/// File descriptions (`{id, name, mime, size}`) of images anywhere in a value.
pub(crate) fn image_files(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            let mime = o.get("mime").and_then(|m| m.as_str()).unwrap_or("");
            match o.get("id").and_then(|i| i.as_str()) {
                Some(id) if mime.starts_with("image/") && o.contains_key("size") => out.push(id.to_string()),
                _ => o.values().for_each(|x| image_files(x, out)),
            }
        }
        Value::Array(a) => a.iter().for_each(|x| image_files(x, out)),
        _ => {}
    }
}

fn render_err(doc: &str, e: impl std::fmt::Display) -> ApiErr {
    (422, "render_failed", format!("document `{}` could not be made: {}", doc, e), None)
}

/// Is this document a layout of blocks (rather than a free HTML template)?
pub fn is_layout(ddef: &Value) -> bool {
    ddef.get("layout").is_some()
}

fn template_of(ddef: &Value) -> &str {
    ddef.get("template").and_then(|t| t.as_str()).unwrap_or("")
}

/// The assets a document names, layout or template.
pub fn doc_asset_names(ddef: &Value) -> Vec<String> {
    if is_layout(ddef) {
        crate::blocks::asset_names(ddef)
    } else {
        asset_names(template_of(ddef))
    }
}

/// The file ids of the assets a write to `path` may embed, for a host that
/// fetches bytes ahead of a request (the Cloudflare Worker): only those of
/// documents kept when a record moves (`freeze_on`), of the entity written
/// (`/api/v1/records/{entity}/...`) or of every entity for any other write
/// (a batch, MCP). A font is among them only when a layout names it. Anything
/// missed is still fetched on demand (`fetch_needed`), so this only saves a
/// second run; reading less keeps a Worker's memory for the request.
pub fn prefetch_file_ids(db: &Connection, contract: &Value, path: &str) -> Vec<String> {
    let only = path.strip_prefix("/api/v1/records/").map(|r| r.split('/').next().unwrap_or(""));
    let mut names: Vec<String> = vec![];
    if has_record_templates(contract) {
        crate::set_clock(contract);
    }
    let loader = lookups::Loader::new(db, contract);
    for (ent, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        if only.is_some_and(|o| o != ent) {
            continue;
        }
        for (name, ddef) in defs(edef).iter().filter(|(_, d)| d.get("freeze_on").is_some()) {
            let Ok(resolved) = resolve_definition(&loader, ent, name, ddef, None, &Disclosure::Full) else { continue };
            for n in doc_asset_names(&resolved.definition) {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
        }
    }
    names.iter().filter_map(|n| crate::assets::version(db, n, None)).map(|v| v.file_id).collect()
}

pub(crate) fn asset_uses(db: &Connection, contract: &Value, actor: &Actor) -> (BTreeMap<String, Vec<String>>, Vec<String>) {
    let loader = lookups::Loader::new(db, contract);
    let mut uses = BTreeMap::<String, Vec<String>>::new();
    let mut unresolved = Vec::new();
    for (ent, edef) in contract["entities"].as_object().into_iter().flatten() {
        for (name, def) in defs(edef) {
            let resolved = match resolve_definition(&loader, ent, &name, &def, None, &Disclosure::Full) {
                Ok(resolved) => resolved,
                Err(e) => {
                    log_template_diagnostic(&e.2);
                    unresolved.push(format!("{ent}.{name}"));
                    continue;
                }
            };
            if resolved.template.is_some() && (!access::may_ever(contract, edef, actor, "read") || !resolved.source_readable(&loader, actor)) {
                continue;
            }
            for asset in doc_asset_names(&resolved.definition) {
                uses.entry(asset).or_default().push(format!("{ent}.{name}"));
            }
        }
    }
    (uses, unresolved)
}

fn wants_images(ddef: &Value) -> bool {
    if is_layout(ddef) {
        crate::blocks::wants_images(ddef)
    } else {
        template_of(ddef).contains("image(")
    }
}

/// A document made now: its HTML, and for a layout asked for one its PDF
/// with what drawing it had to note (text the font cannot show).
pub(crate) struct Rendered {
    pub html: String,
    pub pdf: Option<Vec<u8>>,
    pub warnings: Vec<String>,
}

/// Renders a document from its data object (`pdf`: also draw the PDF of a
/// layout). Returns it and the asset versions it used. Bytes the host is
/// still fetching (Cloudflare R2) refuse it with `fetch_needed`; the host
/// fetches them and runs the request again.
fn render(loader: &lookups::Loader, store: Option<&dyn FileStore>, doc: &str, resolved: &Resolved, data: &Value, draft: bool, pdf: bool, disclosure: &Disclosure) -> Result<(Rendered, Map<String, Value>), ApiErr> {
    let mut fetching: Vec<String> = vec![];
    let (embeds, used) = gather(loader, store, doc, resolved, data, &mut fetching).map_err(|e| resolved.render_error(loader, disclosure, e))?;
    if !fetching.is_empty() {
        return Err(crate::files::fetch_needed(&fetching.join(", ")));
    }
    let r = render_with(embeds, doc, &resolved.definition, data, draft, pdf).map_err(|e| resolved.render_error(loader, disclosure, e))?;
    Ok((r, used))
}

/// Reads what a render may embed: every asset the document names and every
/// image of the data. What the host is still fetching is added to `fetching`
/// (for every asset and image first, so one fetch brings them all) instead.
fn gather(loader: &lookups::Loader, store: Option<&dyn FileStore>, doc: &str, resolved: &Resolved, data: &Value, fetching: &mut Vec<String>) -> Result<(Embeds, Map<String, Value>), ApiErr> {
    let db = loader.db;
    let ddef = &resolved.definition;
    let mut embeds = Embeds::default();
    let mut used = Map::new();
    // read every asset the document names; one that is missing only fails the
    // render if the document really uses it (a stamp shown only once issued)
    for name in doc_asset_names(ddef) {
        if let Some(title) = suppressed_asset(loader.contract, resolved, &name).map(str::to_owned) {
            embeds.placeholders.insert(name, title);
            continue;
        }
        let found = match (crate::assets::version(db, &name, None), store) {
            (None, _) => Err(format!("asset `{}` has not been uploaded yet; an admin uploads it on Build → Assets", name)),
            (Some(_), None) => Err("this server has no file storage, so it cannot read assets".to_string()),
            (Some(v), Some(s)) => match s.read(&v.file_id) {
                Ok(b) => Ok((v, b)),
                Err(_) if s.fetching(&v.file_id) => {
                    fetching.push(format!("asset `{}`", name));
                    continue;
                }
                Err(e) => Err(format!("could not read asset `{}`: {}", name, e)),
            },
        };
        match found {
            Ok((v, bytes)) => {
                embeds.assets.insert(name.clone(), (v.mime.clone(), Arc::new(bytes)));
                used.insert(name, json!(v.version));
            }
            Err(e) => {
                embeds.missing.insert(name, e);
            }
        }
    }
    if wants_images(ddef) {
        let mut ids = vec![];
        image_files(data, &mut ids);
        for id in ids {
            let (Some(s), Some(f)) = (store, crate::files::row(db, &id)) else { continue };
            if f.detached || f.size as usize > crate::assets::MAX_BYTES * 5 {
                continue;
            }
            let bytes = match s.read(&id) {
                Ok(b) => b,
                Err(_) if s.fetching(&id) => {
                    fetching.push(format!("image {}", f.name));
                    continue;
                }
                Err(e) => return Err(render_err(doc, format!("could not read image {}: {}", f.name, e))),
            };
            // only images the bytes say are images; anything else is left out
            if let Some(m) = crate::assets::sniff(&bytes) {
                embeds.images.insert(id, (m.to_string(), Arc::new(bytes)));
            }
        }
    }
    Ok((embeds, used))
}

fn suppressed_asset<'a>(contract: &'a Value, resolved: &Resolved, name: &'a str) -> Option<&'a str> {
    let def = &contract["assets"][name];
    (resolved.suppress_assets && def["use"] == "documents")
        .then(|| def["title"].as_str().unwrap_or(name))
}

fn preview_warnings(contract: &Value, resolved: &Resolved) -> Vec<String> {
    if !resolved.suppress_assets {
        return Vec::new();
    }
    doc_asset_names(&resolved.definition).iter().filter_map(|name| {
        suppressed_asset(contract, resolved, name).map(|title| format!("Asset `{title}` is replaced by a placeholder in this template preview."))
    }).collect()
}

/// Makes the document from the data object with what `gather` read.
fn render_with(embeds: Embeds, doc: &str, ddef: &Value, data: &Value, draft: bool, pdf: bool) -> Result<Rendered, ApiErr> {
    if is_layout(ddef) {
        let d = crate::blocks::resolve(ddef, data, &embeds, draft).map_err(|e| render_err(doc, e))?;
        let mut html = crate::blocks::html(&d).map_err(|e| render_err(doc, e))?;
        if draft {
            html = with_banner(&html);
        }
        let (pdf, warnings) = if pdf {
            let p = crate::pdf::render(&d).map_err(|e| render_err(doc, e))?;
            (Some(p.bytes), p.warnings)
        } else {
            (None, vec![])
        };
        return Ok(Rendered { html, pdf, warnings });
    }
    let template = template_of(ddef);
    let lines = data.get("lines").and_then(|l| l.as_array()).map(|l| l.len()).unwrap_or(0);
    let env = environment_with(Arc::new(embeds), fuel_for(lines));
    let tmpl = env.template_from_str(template).map_err(|e| render_err(doc, e))?;
    let ctx: BTreeMap<String, minijinja::Value> = data.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), to_mj(v))).collect();
    let mut html = tmpl.render(ctx).map_err(|e| render_err(doc, e))?;
    if draft {
        html = with_banner(&html);
    }
    Ok(Rendered { html, pdf: None, warnings: vec![] })
}

const BANNER: &str = "<div class=\"keelson-draft\" style=\"background:#fff4ce;color:#5c4400;border:2px dashed #b38600;padding:8px 12px;margin:0 0 12px;font:bold 14px/1.4 sans-serif;text-align:center\">DRAFT: this document has not been issued and changes when the record changes.</div>";

/// The draft banner, just inside `<body>` (or at the very top).
fn with_banner(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if let Some(i) = lower.find("<body") {
        if let Some(j) = html[i..].find('>') {
            let at = i + j + 1;
            return format!("{}{}{}", &html[..at], BANNER, &html[at..]);
        }
    }
    format!("{}{}", BANNER, html)
}

// ---- the data a document shows

/// The fields left out of a document, for the record and for its lines:
/// what the viewer may not read (entity `access` included, so a rollup over
/// records they cannot all read, or a lookup into one, is left out), and for
/// a customer or supplier document also what `outside_hidden` leaves out.
fn hidden_for(contract: &Value, ent: &str, edef: &Value, ddef: &Value, viewer: &Actor) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut rec = access::hidden(contract, edef, viewer);
    rec.extend(hidden_paths_for(contract, ent, edef, ddef, viewer));
    let mut lines = line_entity(contract, ddef).map(|(_, ld, _)| access::hidden(contract, ld, viewer)).unwrap_or_default();
    if audience(ddef) != "internal" {
        rec.extend(outside_hidden(contract, ent));
        if let Some((le, _, _)) = line_entity(contract, ddef) {
            lines.extend(outside_hidden(contract, le));
        }
    }
    (rec, lines)
}

fn line_entity<'a>(contract: &'a Value, ddef: &'a Value) -> Option<(&'a str, &'a Value, &'a str)> {
    let l = ddef.get("lines")?;
    let ent = l.get("entity")?.as_str()?;
    let def = contract.get("entities")?.get(ent)?;
    Some((ent, def, l.get("via")?.as_str()?))
}

fn order(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (a, b) {
        (Value::Null, Value::Null) => Equal,
        (Value::Null, _) => Greater,
        (_, Value::Null) => Less,
        (Value::Number(x), Value::Number(y)) => x.as_f64().unwrap_or(0.0).partial_cmp(&y.as_f64().unwrap_or(0.0)).unwrap_or(Equal),
        _ => a.as_str().unwrap_or("").cmp(b.as_str().unwrap_or("")),
    }
}

/// A data object, what it leaves out (`{record, lines}`, kept with a frozen
/// copy), and how many lines it left out because the viewer may not read them.
struct DataObject {
    data: Value,
    hidden: Value,
    lines_left_out: usize,
}

/// The data object a template sees: `record` (its fields, computed values and
/// lookups), `lines` (each with its computed values) and `doc`, with what the
/// audience may not see left out. `rec` is the record with its `id`; with
/// `pending`, it is a write not stored yet, and everything worked out from
/// it (its lines' values that read it through their link included) sees it
/// exactly as it is being written.
#[allow(clippy::too_many_arguments)]
fn data_object(db: &Connection, contract: &Value, ent: &str, edef: &Value, ddef: &Value, rec: Value, viewer: &Actor, doc: Value, pending: bool) -> DataObject {
    let (hide, lhide) = hidden_for(contract, ent, edef, ddef, viewer);
    let id = rec.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
    let loader = if pending { lookups::Loader::with_pending(db, contract, ent, &id, Some(rec.clone())) } else { lookups::Loader::new(db, contract) };
    let mut lines_left_out = 0;
    // images read through links (`issuing_company.logo`): the file's
    // description, under the path, for what the viewer may see
    let linked: Vec<(String, Value)> = crate::blocks::image_paths(ddef)
        .into_iter()
        .filter(|p| !hide.contains(&p.join(".")))
        .map(|p| (p.join("."), loader.value(edef, &rec, &p)))
        .filter(|(_, v)| !v.is_null())
        .collect();
    let mut record = crate::fresh_with(&loader, ent, edef, rec);
    access::strip(&mut record, &hide);
    if let Some(o) = record.as_object_mut() {
        o.extend(linked);
    }
    let mut lines: Vec<Value> = vec![];
    if let Some((lent, ldef, via)) = line_entity(contract, ddef) {
        let sql = format!(
            "SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE {} = ?1 ORDER BY created_at, {}",
            lent,
            db.data_field(via),
            if db.is_postgres() { "id" } else { "rowid" }
        );
        if let Ok(mut st) = db.prepare(&sql) {
            if let Ok(rows) = st.query_map(params![id], |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))) {
                let rows: Vec<Value> = rows.flatten().collect();
                // what the lines' access rules read through links, for all of them at once
                let links = access::Links::new(db, contract);
                links.prefetch(ldef, viewer, "read", &rows);
                for l in rows {
                    // every document shows the viewer only the lines they may read
                    if !access::can_with(&links, ldef, viewer, "read", &l) {
                        lines_left_out += 1;
                        continue;
                    }
                    let mut l = crate::fresh_with(&loader, lent, ldef, l);
                    access::strip(&mut l, &lhide);
                    lines.push(l);
                }
            }
        }
        if let Some(s) = ddef.pointer("/lines/sort").and_then(|s| s.as_str()) {
            let (key, desc) = match s.strip_prefix('-') {
                Some(k) => (k, true),
                None => (s, false),
            };
            lines.sort_by(|a, b| {
                let o = order(a.get(key).unwrap_or(&Value::Null), b.get(key).unwrap_or(&Value::Null));
                if desc {
                    o.reverse()
                } else {
                    o
                }
            });
        }
    }
    let hidden = json!({"record": hide, "lines": lhide});
    DataObject { data: json!({"record": record, "lines": lines, "doc": doc}), hidden, lines_left_out }
}

fn doc_meta(name: &str, ddef: &Value, final_: bool, version: Option<i64>, issued_at: Option<&str>) -> Value {
    json!({"name": name, "title": ddef.get("title").and_then(|t| t.as_str()).unwrap_or(name), "audience": audience(ddef),
        "final": final_, "version": version, "issued_at": issued_at})
}

/// The file name, from `record` as the data object holds it: only what the
/// viewer (and a customer or supplier) may see.
fn filename(ddef: &Value, name: &str, record: &Value) -> String {
    let pattern = ddef.get("filename").and_then(|f| f.as_str()).unwrap_or("");
    if pattern.is_empty() {
        return format!("{}.html", name);
    }
    let mut out = pattern.to_string();
    for p in placeholders(pattern) {
        let v = match record.get(&p) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        out = out.replace(&format!("{{{}}}", p), &v);
    }
    let out = crate::files::clean_name(&out);
    // a layout is served as HTML and as PDF: its name says which
    if is_layout(ddef) {
        with_ext(&out, "html")
    } else {
        out
    }
}

/// `Q-1.html` → `Q-1.pdf` (any of .html, .htm, .pdf is replaced).
pub fn with_ext(name: &str, ext: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let stem = [".html", ".htm", ".pdf"].iter().find(|e| lower.ends_with(*e)).map(|e| &name[..name.len() - e.len()]).unwrap_or(name);
    format!("{}.{}", if stem.is_empty() { "document" } else { stem }, ext)
}

// ---- freezing on a move

/// The documents kept on the move `mv` makes.
fn due<'a>(docs: &'a Map<String, Value>, mv: Option<&Value>) -> Vec<(&'a String, &'a Value)> {
    let Some(move_name) = mv.and_then(|t| t.get("name")).and_then(|n| n.as_str()) else { return vec![] };
    docs.iter().filter(|(_, d)| d.get("freeze_on").and_then(|f| f.as_str()) == Some(move_name)).collect()
}

/// Does the move `mv` keep any document of this entity?
pub fn freezes(edef: &Value, mv: Option<&Value>) -> bool {
    !due(&defs(edef), mv).is_empty()
}

/// A conditional freeze needs the destination metadata as well as its fields.
pub(crate) fn conditional_freeze(edef: &Value, mv: Option<&Value>) -> bool {
    due(&defs(edef), mv).iter().any(|(_, d)| d.get("when").is_some())
}

/// Is the record in a non-terminal state it could reach without issuing?
fn before_freeze(edef: &Value, ddef: &Value, rec: &Value) -> bool {
    let Some(freeze_on) = ddef["freeze_on"].as_str() else { return false };
    let lc = &edef["lifecycle"];
    let Some(initial) = lc["initial"].as_str() else { return false };
    let Some(state) = lc["field"].as_str().and_then(|f| rec.get(f)).and_then(Value::as_str) else { return false };
    if lc["terminal"].as_array().into_iter().flatten().any(|s| s.as_str() == Some(state)) {
        return false;
    }
    let mut reached = BTreeSet::from([initial]);
    let mut todo = vec![initial];
    while let Some(from) = todo.pop() {
        if from == state {
            return true;
        }
        for t in lc["transitions"].as_array().into_iter().flatten().filter(|t| t["name"].as_str() != Some(freeze_on)) {
            if t["from"].as_array().into_iter().flatten().any(|s| s.as_str() == Some(from)) {
                if let Some(to) = t["to"].as_str().filter(|to| reached.insert(*to)) {
                    todo.push(to);
                }
            }
        }
    }
    false
}

/// Can the record reach this state after issuing, without returning to the
/// initial state or any state the issue move starts from?
fn after_freeze(edef: &Value, ddef: &Value, rec: &Value) -> bool {
    let Some(freeze_on) = ddef["freeze_on"].as_str() else { return false };
    let lc = &edef["lifecycle"];
    let Some(state) = lc["field"].as_str().and_then(|f| rec.get(f)).and_then(Value::as_str) else { return false };
    let transitions = lc["transitions"].as_array().into_iter().flatten();
    let freezes = transitions.clone().filter(|t| t["name"].as_str() == Some(freeze_on));
    // Mark the initial and source states visited so the search skips them.
    let mut reached: BTreeSet<_> = freezes.clone()
        .flat_map(|t| t["from"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .chain(lc["initial"].as_str())
        .collect();
    let mut todo: Vec<_> = freezes.filter_map(|t| t["to"].as_str()).filter(|to| reached.insert(*to)).collect();
    while let Some(from) = todo.pop() {
        if from == state {
            return true;
        }
        for t in transitions.clone().filter(|t| t["from"].as_array().into_iter().flatten().any(|s| s.as_str() == Some(from))) {
            if let Some(to) = t["to"].as_str().filter(|to| reached.insert(*to)) {
                todo.push(to);
            }
        }
    }
    false
}

fn current_is_draft(edef: &Value, ddef: &Value, rec: &Value) -> bool {
    before_freeze(edef, ddef, rec) && !after_freeze(edef, ddef, rec)
}

/// A customer or supplier document is kept with the rights of whoever makes
/// the move. If they may not read something the audience would be shown (a
/// field, a total or lookup worked out from records they cannot read, a
/// line), the kept copy would silently leave it out: the move is refused, so
/// someone who can see all of it issues it instead. Internal documents are
/// kept as their issuer sees them (and refused to anyone who sees less).
#[allow(clippy::too_many_arguments)]
fn may_issue(contract: &Value, ent: &str, edef: &Value, name: &str, ddef: &Value, actor: &Actor, move_name: &str, lines_left_out: usize) -> Result<(), ApiErr> {
    let aud = audience(ddef);
    if aud == "internal" || actor.all_data {
        return Ok(());
    }
    let mut short = lines_left_out > 0 || !access::hidden(contract, edef, actor).is_subset(&outside_hidden(contract, ent));
    short = short || crate::blocks::image_paths(ddef).iter().any(|p| access::lookup_hidden(contract, edef, actor, p) && !outside_path_hidden(contract, ent, p));
    if let Some((le, ld, _)) = line_entity(contract, ddef) {
        short = short || !access::hidden(contract, ld, actor).is_subset(&outside_hidden(contract, le));
    }
    if short {
        return Err((
            403,
            "not_allowed",
            format!("you cannot {} this {}: the {} document `{}` would leave out things you may not see; ask someone who can", move_name, ent, aud, ddef.get("title").and_then(|t| t.as_str()).unwrap_or(name)),
            None,
        ));
    }
    Ok(())
}

/// None means a dependency is unreadable. Do not evaluate even a branch
/// that would short-circuit: availability is itself information.
fn applies(loader: &lookups::Loader, ent: &str, edef: &Value, ddef: &Value, rec: &Value, actor: &Actor) -> Option<bool> {
    let Some(src) = ddef.get("when") else { return Some(true) };
    let src = src.as_str()?;
    let expr = keelson_expr::parse(src).ok()?;
    let paths = keelson_expr::paths(&expr);
    if paths.iter().any(|p| access::lookup_hidden(loader.contract, edef, actor, p)) {
        return None;
    }
    let mut rec = rec.clone();
    let id = rec["id"].as_str().map(str::to_owned);
    crate::work_out(loader, ent, edef, id.as_deref(), &mut rec);
    if paths.iter().any(|p| p.len() > 1) {
        loader.attach_for(ent, edef, &mut rec, 0, Some(src));
    }
    Some(crate::blocks::truthy(keelson_expr::eval(&expr, &keelson_engine::bindings(edef, &rec))))
}

fn applies_at_issue(loader: &lookups::Loader, ent: &str, edef: &Value, ddef: &Value, rec: Option<&Value>, actor: &Actor) -> Result<bool, ApiErr> {
    if ddef.get("when").is_none() {
        return Ok(true);
    }
    let refused = || (403, "not_allowed", "You cannot issue this record because you cannot read what decides which papers it uses".into(), None);
    let rec = rec.ok_or_else(refused)?;
    if !access::can(loader.db, loader.contract, edef, actor, "read", rec) {
        return Err(refused());
    }
    applies(loader, ent, edef, ddef, rec, actor).ok_or_else(refused)
}

/// During an issue, use the full destination record supplied by the host
/// before storage, or read it in the transaction after storage.
fn issue_record<'a>(db: &Connection, ent: &str, id: &str, due: &[(&String, &Value)], pending: Option<&'a Value>) -> Result<Option<std::borrow::Cow<'a, Value>>, ApiErr> {
    if !due.iter().any(|(_, d)| d.get("when").is_some()) {
        return Ok(None);
    }
    Ok(Some(match pending {
        Some(record) => std::borrow::Cow::Borrowed(record),
        None => std::borrow::Cow::Owned(get_one(db, ent, id)?),
    }))
}

/// Before a write that keeps documents changes anything (before a number is
/// taken): who may issue them, and the bytes they embed (assets, and images
/// in file fields of the record and its lines), so bytes the host is still
/// fetching refuse the write with `fetch_needed` while it has written
/// nothing. `data` is the record as it will be stored, with its `id`. With
/// `dry_run` each document is also rendered from it, for a host whose failed
/// write cannot be undone (the Cloudflare Worker): a document that cannot be
/// made then refuses the move before its number is taken. `data` then holds
/// the number the record will most likely get (`numbering::preview`).
#[allow(clippy::too_many_arguments)]
pub fn prepare(db: &Connection, contract: &Value, ent: &str, edef: &Value, id: &str, mv: Option<&Value>, data: &Map<String, Value>, actor: &Actor, dry_run: bool, pending: Option<&Value>) -> Result<(), ApiErr> {
    let docs = defs(edef);
    let due = due(&docs, mv);
    let move_name = mv.and_then(|t| t.get("name")).and_then(|n| n.as_str()).unwrap_or("");
    let store = store();
    let mut fetching: Vec<String> = vec![];
    let mut made = vec![];
    let mut rec = Value::Object(data.clone());
    rec["id"] = json!(id);
    let loader = pending.map_or_else(|| lookups::Loader::new(db, contract), |p| lookups::Loader::with_pending(db, contract, ent, id, Some(p.clone())));
    let disclosure = Disclosure::Write(actor);
    let mut errors = Vec::new();
    let condition_record = issue_record(db, ent, id, &due, pending)?;
    for (name, ddef) in due {
        if !applies_at_issue(&loader, ent, edef, ddef, condition_record.as_deref(), actor)? {
            continue;
        }
        let resolved = match resolve_definition(&loader, ent, name, ddef, None, &disclosure) {
            Ok(resolved) => resolved,
            Err(e) if e.1 == TEMPLATE_ERROR_CODE => {
                errors.push(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let def = &resolved.definition;
        let d = data_object(db, contract, ent, edef, def, rec.clone(), actor, doc_meta(name, def, true, Some(0), Some(&now())), true);
        may_issue(contract, ent, edef, name, def, actor, move_name, d.lines_left_out)?;
        let (embeds, _) = gather(&loader, store.as_deref(), name, &resolved, &d.data, &mut fetching)
            .map_err(|e| resolved.render_error(&loader, &disclosure, e))?;
        made.push((name, resolved, embeds, d.data));
    }
    if !fetching.is_empty() {
        combine_write_errors(errors)?;
        return Err(crate::files::fetch_needed(&fetching.join(", ")));
    }
    if dry_run {
        for (name, resolved, embeds, data) in made {
            let def = &resolved.definition;
            if let Err(e) = render_with(embeds, name, def, &data, false, is_layout(def)) {
                if resolved.template.is_none() {
                    return Err(e);
                }
                errors.push(resolved.render_error(&loader, &disclosure, e));
            }
        }
    }
    combine_write_errors(errors)
}

/// Renders and keeps every document whose `freeze_on` is the move this write
/// makes. Runs inside the write's transaction after numbers are given, or
/// before storing the record on a backend without rollback. Every document
/// is rendered before any is written to the file store. `data` is the record
/// as stored by the move, and the document shows exactly that (its lines'
/// values that read it, such as a tax worked out from its rate, included).
/// In a batch it runs at the end, on the record as the batch leaves it.
/// Returns the file ids it stored, for the caller to delete if the write is
/// rolled back after all.
#[allow(clippy::too_many_arguments)]
pub fn freeze(db: &Connection, contract: &Value, ent: &str, edef: &Value, id: &str, mv: Option<&Value>, data: &Map<String, Value>, actor: &Actor, pending: Option<&Value>) -> Result<Vec<String>, ApiErr> {
    let docs = defs(edef);
    let due = due(&docs, mv);
    if due.is_empty() {
        return Ok(vec![]);
    }
    let move_name = mv.and_then(|t| t.get("name")).and_then(|n| n.as_str()).unwrap_or("");
    let store = store();
    struct Made {
        name: String,
        version: i64,
        at: String,
        html: String,
        pdf: Option<Vec<u8>>,
        used: Map<String, Value>,
        data: Value,
        hidden: Value,
        filename: String,
        template: Option<TemplateRef>,
    }
    let mut rec = Value::Object(data.clone());
    rec["id"] = json!(id);
    let loader = pending.map_or_else(|| lookups::Loader::new(db, contract), |p| lookups::Loader::with_pending(db, contract, ent, id, Some(p.clone())));
    let disclosure = Disclosure::Write(actor);
    // render them all first: one that fails refuses the move with nothing stored
    let mut made = vec![];
    let mut errors = Vec::new();
    let condition_record = issue_record(db, ent, id, &due, pending)?;
    for (name, ddef) in due {
        if !applies_at_issue(&loader, ent, edef, ddef, condition_record.as_deref(), actor)? {
            continue;
        }
        let version: i64 = db
            .query_row("SELECT COALESCE(MAX(version), 0) FROM _documents WHERE entity = ?1 AND record_id = ?2 AND doc = ?3", params![ent, id, name], |r| r.get::<_, i64>(0))
            .map_err(crate::dberr)?
            + 1;
        let at = now();
        let resolved = match resolve_definition(&loader, ent, name, ddef, None, &disclosure) {
            Ok(resolved) => resolved,
            Err(e) if e.1 == TEMPLATE_ERROR_CODE => {
                errors.push(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let def = &resolved.definition;
        let doc = doc_meta(name, def, true, Some(version), Some(&at));
        let d = data_object(db, contract, ent, edef, def, rec.clone(), actor, doc, true);
        may_issue(contract, ent, edef, name, def, actor, move_name, d.lines_left_out)?;
        let (r, used) = match render(&loader, store.as_deref(), name, &resolved, &d.data, false, is_layout(def), &disclosure) {
            Ok(rendered) => rendered,
            Err(e) if e.1 == TEMPLATE_ERROR_CODE => {
                errors.push(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let filename = filename(def, name, &d.data["record"]);
        made.push(Made { name: name.clone(), version, at, html: r.html, pdf: r.pdf, used, data: d.data, hidden: d.hidden, filename, template: resolved.template });
    }
    combine_write_errors(errors)?;
    let mut stored: Vec<String> = vec![];
    let undo = |stored: &[String]| {
        if let Some(s) = &store {
            for f in stored {
                let _ = s.delete(f);
            }
        }
    };
    for m in made {
        let sha: String = Sha256::digest(m.html.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect();
        // the HTML, and a layout's PDF beside it: in the file store, or in the row
        let mut keep = |bytes: &[u8]| -> Result<Option<String>, ApiErr> {
            match &store {
                Some(s) => {
                    let fid = new_id();
                    if let Err(e) = s.put(&fid, bytes) {
                        undo(&stored);
                        return Err((500, "file_store_error", format!("could not keep document `{}`: {}", m.name, e), None));
                    }
                    stored.push(fid.clone());
                    Ok(Some(fid))
                }
                None => Ok(None),
            }
        };
        let file_id = keep(m.html.as_bytes())?;
        let inline = if file_id.is_none() { Some(m.html.clone()) } else { None };
        let pdf_file_id = match &m.pdf {
            Some(p) => keep(p)?,
            None => None,
        };
        let pdf_inline = match (&m.pdf, &pdf_file_id) {
            (Some(p), None) => Some(crate::assets::base64(p)),
            _ => None,
        };
        let r = db.execute(
            "INSERT INTO _documents (id, entity, record_id, doc, version, file_id, html, sha256, size, contract_version, assets, data, hidden, filename, rendered_at, rendered_by, pdf_file_id, pdf, pdf_size, template_ref) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                new_id(),
                ent,
                id,
                m.name,
                m.version,
                file_id,
                inline,
                sha,
                m.html.len(),
                crate::changes::current_version(db),
                Value::Object(m.used).to_string(),
                m.data.to_string(),
                m.hidden.to_string(),
                m.filename,
                m.at,
                actor.name,
                pdf_file_id,
                pdf_inline,
                m.pdf.as_ref().map(|p| p.len() as i64),
                template_json(m.template.as_ref())
            ],
        );
        if let Err(e) = r {
            undo(&stored);
            return Err(crate::dberr(e));
        }
        audit(db, ent, id, &format!("issue document {} version {}", m.name, m.version));
    }
    Ok(stored)
}

/// Deletes files `freeze` stored for a write that was then rolled back.
pub fn forget(stored: &[String]) {
    if let Some(s) = store() {
        for f in stored {
            let _ = s.delete(f);
        }
    }
}

// ---- kept versions brought in by an import, and taken out by an export

/// A kept version for `keelson import` to add: the document as it was issued
/// in the old system (`html` and/or `pdf`), or neither, to draw it now from
/// the imported record. What is not given is worked out as a freeze would.
#[derive(Debug, Clone, Default)]
pub struct Import {
    pub doc: String,
    pub version: Option<i64>,
    pub html: Option<Vec<u8>>,
    pub pdf: Option<Vec<u8>>,
    /// When it was issued (`rendered_at`); default: the record's `updated_at`.
    pub kept_at: String,
    /// Who issued it (`rendered_by`).
    pub kept_by: String,
    pub filename: Option<String>,
    /// The data object it shows (`?format=json`), and what it left out
    /// (`{record, lines}`, which decides who may open it). Default: worked
    /// out from the record as imported, as for someone who may read it all.
    pub data: Option<Value>,
    pub hidden: Option<Value>,
    pub assets: Option<Value>,
    pub template: Option<TemplateRef>,
}

/// What `keep_import` did.
#[derive(Debug, PartialEq)]
pub enum Imported {
    /// Kept as this version.
    Added(i64),
    /// This version already holds it (the same bytes; or, for one drawn at
    /// import, any kept version): a re-run of the same import adds nothing.
    Already(i64),
}

pub(crate) fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{:02x}", x)).collect()
}

fn template_json(template: Option<&TemplateRef>) -> Option<String> {
    template.map(|t| t.to_json().to_string())
}

/// Keeps a version of document `k.doc` of a record an import has just
/// written (inside the import's transaction, after every record of it is in,
/// so the document sees its lines). It is kept exactly as a freeze keeps one,
/// marked `origin = import`, with an audit row: once kept, the document is
/// final (`doc.final`, no DRAFT banner) and the next `freeze_on` move keeps
/// the version after it. With `dry_run` it is checked (and drawn) but nothing
/// is stored. File ids put in the store are added to `stored`, for the caller
/// to delete if the import is undone.
#[allow(clippy::too_many_arguments)]
pub fn keep_import(db: &Connection, contract: &Value, store: Option<&dyn FileStore>, ent: &str, id: &str, k: Import, dry_run: bool, stored: &mut Vec<String>) -> Result<Imported, String> {
    let edef = contract.pointer(&format!("/entities/{}", ent)).ok_or_else(|| format!("unknown entity `{}`", ent))?;
    let docs = defs(edef);
    let ddef = docs.get(&k.doc).ok_or_else(|| format!("{} has no document `{}`", ent, k.doc))?;
    let rec = get_one(db, ent, id).map_err(|e| e.2)?;
    let existing = frozen(db, ent, id, &k.doc, None);
    let next = existing.iter().map(|f| f.version).max().unwrap_or(0) + 1;
    let issuer = Actor { via: crate::auth::Via::Screen, client: None, owner: None, key: false, name: k.kept_by.clone(), scope: Scope::Owner, roles: vec![], all_data: true };
    let given = k.html.is_some() || k.pdf.is_some();
    if !given {
        if let Some(f) = existing.last() {
            return Ok(Imported::Already(f.version));
        }
    }
    if let Some(p) = &k.pdf {
        if !p.starts_with(b"%PDF-") {
            return Err(format!("document `{}`: the file given as its PDF is not a PDF", k.doc));
        }
    }
    let version = k.version.unwrap_or(next);
    if version < 1 {
        return Err(format!("document `{}`: version must be 1 or more", k.doc));
    }
    let loader = lookups::Loader::new(db, contract);
    // Archived bytes carry their original provenance, if the export knew it.
    // If data must be worked out now, use the current layout for that data.
    let resolved = if given && k.data.is_some() && k.hidden.is_some() {
        None
    } else {
        Some(resolve_definition(&loader, ent, &k.doc, ddef, None, &Disclosure::Full).map_err(|e| e.2)?)
    };
    let ddef = resolved.as_ref().map(|r| r.definition.as_ref()).unwrap_or(ddef);
    let template = if given { k.template.as_ref() } else { resolved.as_ref().and_then(|r| r.template.as_ref()) };
    let (data, hidden) = match (&k.data, &k.hidden) {
        (Some(data), Some(hidden)) => (data.clone(), hidden.clone()),
        _ => {
            let d = data_object(db, contract, ent, edef, ddef, rec, &issuer, doc_meta(&k.doc, ddef, true, Some(version), Some(&k.kept_at)), false);
            (k.data.clone().unwrap_or(d.data), d.hidden)
        }
    };
    let (html, pdf, used) = if given {
        (k.html.clone(), k.pdf.clone(), k.assets.clone().and_then(|a| a.as_object().cloned()).unwrap_or_default())
    } else if let Some(resolved) = &resolved {
        let (r, used) = render(&loader, store, &k.doc, resolved, &data, false, is_layout(ddef), &Disclosure::Full).map_err(|e| e.2)?;
        (Some(r.html.into_bytes()), r.pdf, used)
    } else {
        unreachable!("an import without archived bytes resolves the layout")
    };
    let main: &[u8] = html.as_deref().or(pdf.as_deref()).unwrap_or_default();
    let sha = sha_hex(main);
    if given {
        if let Some(f) = existing.iter().find(|f| f.sha256 == sha) {
            return Ok(Imported::Already(f.version));
        }
    }
    if existing.iter().any(|f| f.version == version) {
        return Err(format!("document `{}`: version {} is kept already, with other content", k.doc, version));
    }
    let filename = k.filename.clone().unwrap_or_else(|| filename(ddef, &k.doc, &data["record"]));
    if dry_run {
        return Ok(Imported::Added(version));
    }
    let mut keep = |bytes: &[u8]| -> Result<Option<String>, String> {
        match store {
            Some(s) => {
                let fid = new_id();
                s.put(&fid, bytes).map_err(|e| format!("could not keep document `{}`: {}", k.doc, e))?;
                stored.push(fid.clone());
                Ok(Some(fid))
            }
            None => Ok(None),
        }
    };
    let (file_id, inline) = match &html {
        Some(h) => match keep(h)? {
            Some(f) => (Some(f), None),
            None => (None, Some(String::from_utf8(h.clone()).map_err(|_| format!("document `{}`: the HTML is not UTF-8 text", k.doc))?)),
        },
        None => (None, None),
    };
    let (pdf_file_id, pdf_inline) = match &pdf {
        Some(p) => match keep(p)? {
            Some(f) => (Some(f), None),
            None => (None, Some(crate::assets::base64(p))),
        },
        None => (None, None),
    };
    db.execute(
        "INSERT INTO _documents (id, entity, record_id, doc, version, file_id, html, sha256, size, contract_version, assets, data, hidden, filename, rendered_at, rendered_by, pdf_file_id, pdf, pdf_size, origin, template_ref) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, 'import', ?20)",
        params![
            new_id(),
            ent,
            id,
            k.doc,
            version,
            file_id,
            inline,
            sha,
            main.len(),
            crate::changes::current_version(db),
            Value::Object(used).to_string(),
            data.to_string(),
            hidden.to_string(),
            filename,
            k.kept_at,
            k.kept_by,
            pdf_file_id,
            pdf_inline,
            pdf.as_ref().map(|p| p.len() as i64),
            template_json(template)
        ],
    )
    .map_err(|e| format!("database: {}", e))?;
    audit(db, ent, id, &format!("import document {} version {}", k.doc, version));
    Ok(Imported::Added(version))
}

/// One kept version with its bytes, for `keelson export`.
pub struct Export {
    pub doc: String,
    pub version: i64,
    pub html: Option<Vec<u8>>,
    pub pdf: Option<Vec<u8>>,
    pub kept_at: String,
    pub kept_by: String,
    pub filename: String,
    pub data: Value,
    pub hidden: Value,
    pub assets: Value,
    pub template: Option<TemplateRef>,
}

/// Every kept version of every document of a record, oldest first, with
/// their bytes (from the file store, or the row), for an export.
pub fn export(db: &Connection, store: Option<&dyn FileStore>, contract: &Value, ent: &str, id: &str) -> Result<Vec<Export>, String> {
    let Some(edef) = contract.pointer(&format!("/entities/{}", ent)) else { return Ok(vec![]) };
    let mut out = vec![];
    for name in defs(edef).keys() {
        for f in frozen(db, ent, id, name, None) {
            let read = |fid: &str| -> Result<Vec<u8>, String> {
                let s = store.ok_or("this server has no file storage, so its kept documents cannot be read")?;
                s.read(fid).map_err(|e| format!("{} `{}` document {} version {}: {}", ent, id, name, f.version, e))
            };
            let html = match (&f.html, &f.file_id) {
                (Some(h), _) => Some(h.clone().into_bytes()),
                (None, Some(fid)) => Some(read(fid)?),
                _ => None,
            };
            let pdf = match (&f.pdf, &f.pdf_file_id) {
                (Some(b), _) => Some(crate::assets::unbase64(b).ok_or_else(|| format!("{} `{}` document {} version {}: the kept PDF is damaged", ent, id, name, f.version))?),
                (None, Some(fid)) => Some(read(fid)?),
                _ => None,
            };
            out.push(Export { doc: name.clone(), version: f.version, html, pdf, kept_at: f.rendered_at, kept_by: f.rendered_by, filename: f.filename, data: f.data, hidden: f.hidden, assets: f.assets, template: f.template });
        }
    }
    Ok(out)
}

// ---- reading documents

/// One kept version of a document.
struct Frozen {
    version: i64,
    file_id: Option<String>,
    html: Option<String>,
    sha256: String,
    size: i64,
    contract_version: Option<i64>,
    assets: Value,
    data: Value,
    hidden: Value,
    filename: String,
    rendered_at: String,
    rendered_by: String,
    pdf_file_id: Option<String>,
    pdf: Option<String>,
    pdf_size: Option<i64>,
    /// `import`: brought in by `keelson import` (an archived file, or drawn then).
    origin: Option<String>,
    template: Option<TemplateRef>,
}

impl Frozen {
    fn has_html(&self) -> bool {
        self.html.is_some() || self.file_id.is_some()
    }

    fn has_pdf(&self) -> bool {
        self.pdf.is_some() || self.pdf_file_id.is_some()
    }

    /// What the list says of a kept version. To someone who may not open it,
    /// only that it exists, when and by whom: its file name can be made of
    /// values they may not read (`{customer_name}.html`), and its hash and
    /// size would tell two contents apart.
    fn json(&self, opens: bool, template: Option<&TemplateRef>) -> Value {
        if !opens {
            return json!({"version": self.version, "rendered_at": self.rendered_at, "rendered_by": self.rendered_by, "may_open": false});
        }
        let formats: Vec<&str> = [("html", self.has_html()), ("pdf", self.has_pdf())].into_iter().filter(|(_, on)| *on).map(|(f, _)| f).collect();
        let mut info = json!({"version": self.version, "rendered_at": self.rendered_at, "rendered_by": self.rendered_by, "sha256": self.sha256, "size": self.size,
            "contract_version": self.contract_version, "assets": self.assets, "filename": self.filename, "may_open": true, "pdf_size": self.pdf_size,
            "formats": formats, "imported": self.origin.as_deref() == Some("import")});
        if let Some(template) = template {
            info["template"] = template.to_json();
        }
        info
    }
}

fn frozen(db: &Connection, ent: &str, id: &str, doc: &str, version: Option<i64>) -> Vec<Frozen> {
    let mut sql = "SELECT version, file_id, html, sha256, size, contract_version, assets, data, hidden, filename, rendered_at, rendered_by, pdf_file_id, pdf, pdf_size, origin, template_ref FROM _documents WHERE entity = ?1 AND record_id = ?2 AND doc = ?3".to_string();
    if version.is_some() {
        sql.push_str(" AND version = ?4");
    }
    sql.push_str(" ORDER BY version");
    let mut p = params![ent, id, doc];
    if let Some(v) = version {
        p.push(crate::db::ToParam::to_param(&v));
    }
    let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
    let mut out = vec![];
    if let Ok(mut st) = db.prepare(&sql) {
        if let Ok(rows) = st.query_map(p, |r| {
            Ok(Frozen {
                version: r.get(0)?,
                file_id: r.get(1)?,
                html: r.get(2)?,
                sha256: r.get(3)?,
                size: r.get(4)?,
                contract_version: r.get(5)?,
                assets: parse(r.get(6)?),
                data: parse(r.get(7)?),
                hidden: parse(r.get(8)?),
                filename: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
                rendered_at: r.get(10)?,
                rendered_by: r.get::<_, Option<String>>(11)?.unwrap_or_default(),
                pdf_file_id: r.get(12)?,
                pdf: r.get(13)?,
                pdf_size: r.get(14)?,
                origin: r.get(15)?,
                template: r.get::<_, Option<String>>(16)?.and_then(|src| serde_json::from_str(&src).ok().and_then(|v| TemplateRef::from_json(&v))),
            })
        }) {
            out.extend(rows.flatten());
        }
    }
    out
}

/// The newest kept version of a declared document, preferring its PDF.
/// The newest kept version of a record's document: its file name, type, bytes and the
/// address that opens that version (the one the Files page lists).
pub(crate) fn newest_kept(app: &crate::App, ent: &str, id: &str, reader: Option<&Actor>, preview: bool) -> Result<(String, &'static str, Vec<u8>, String), String> {
    let edef = &app.contract["entities"][ent];
    let refused = || format!("You cannot read the {} attached by this email", ent);
    if let Some(reader) = reader.filter(|_| preview) {
        readable(&app.contract, &app.db, reader, ent, id).map_err(|_| refused())?;
    }
    let defs = defs(edef);
    let mut st = app.db.prepare("SELECT doc, version FROM _documents WHERE entity = ?1 AND record_id = ?2 ORDER BY rendered_at DESC, version DESC, doc").map_err(|e| e.to_string())?;
    let rows = st.query_map(params![ent, id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).map_err(|e| e.to_string())?;
    let kept = rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?.into_iter().find(|(doc, _)| defs.contains_key(doc));
    let Some((doc, version)) = kept else { return Err("Not issued yet: there is no kept document to send".into()) };
    let def = &defs[&doc];
    let conditional = def.get("when").is_some();
    if conditional && !preview {
        readable(&app.contract, &app.db, reader.ok_or_else(refused)?, ent, id).map_err(|_| refused())?;
    }
    let check_reader = reader.filter(|_| preview || conditional);
    let missing = || "The kept document is missing or cannot be read".to_string();
    let f = frozen(&app.db, ent, id, &doc, Some(version)).pop().ok_or_else(missing)?;
    if check_reader.is_some_and(|reader| !may_open(&app.db, &app.contract, ent, &doc, edef, def, reader, &f)) {
        return Err(refused());
    }
    let read = |fid: &str| app.files.as_ref().ok_or_else(missing)?.read(fid).map_err(|_| missing());
    let (ext, mime, bytes) = if let Some(pdf) = &f.pdf {
        ("pdf", "application/pdf", crate::assets::unbase64(pdf).ok_or_else(missing)?)
    } else if let Some(fid) = &f.pdf_file_id {
        ("pdf", "application/pdf", read(fid)?)
    } else if let Some(html) = f.html {
        ("html", "text/html", html.into_bytes())
    } else {
        ("html", "text/html", read(f.file_id.as_deref().ok_or_else(missing)?)?)
    };
    let url = format!("/api/v1/documents/{}/{}/{}?version={}&format={}", ent, id, doc, version, ext);
    Ok((with_ext(&f.filename, ext), mime, bytes, url))
}


fn not_found(what: String) -> ApiErr {
    (404, "not_found", what, None)
}

/// The entity and record a document belongs to, if this person may read it.
fn readable<'a>(contract: &'a Value, db: &Connection, actor: &Actor, ent: &str, id: &str) -> Result<(&'a Value, Value), ApiErr> {
    let edef = contract.get("entities").and_then(|e| e.get(ent)).ok_or_else(|| (404, "unknown_entity", format!("unknown entity `{}`", ent), None))?;
    let rec = get_one(db, ent, id)?;
    if !access::can(db, contract, edef, actor, "read", &rec) {
        return Err(not_found(format!("{} `{}` not found", ent, id)));
    }
    Ok((edef, rec))
}

fn visible_template<'a>(db: &Connection, contract: &Value, actor: &Actor, template: Option<&'a TemplateRef>) -> Option<&'a TemplateRef> {
    template.filter(|t| readable(contract, db, actor, &t.entity, &t.id).is_ok())
}

/// May this person open a kept document? It was made with the rights of
/// whoever made the move, so they must not miss a field it shows, nor a line
/// it lists. A line is judged as it is now; a line deleted since is judged by
/// the copy the document kept (its values as shown then), so deleting a line
/// never locks out someone who could read it, and a line whose read rule
/// needs a value the copy does not hold is refused (it cannot be shown to be
/// readable).
fn may_open(db: &Connection, contract: &Value, ent: &str, name: &str, edef: &Value, ddef: &Value, actor: &Actor, f: &Frozen) -> bool {
    if actor.all_data {
        return true;
    }
    let shown_hidden = |k: &str| -> BTreeSet<String> { f.hidden.get(k).and_then(|h| h.as_array()).into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect() };
    let loader = lookups::Loader::new(db, contract);
    // The kept copy stays readable even if today's template is broken.
    let resolved = resolve_definition(&loader, ent, name, ddef, None, &Disclosure::Full).ok();
    let def = resolved.as_ref().map(|r| r.definition.as_ref()).unwrap_or(ddef);
    let (mut mine, my_lines) = hidden_for(contract, ent, edef, def, actor);
    if f.template.is_some() || ddef.get("layout_from").is_some() {
        for (key, _) in f.data["record"].as_object().into_iter().flatten().filter(|(k, _)| k.contains('.')) {
            let path = key.split('.').map(String::from).collect::<Vec<_>>();
            if access::lookup_hidden(contract, edef, actor, &path) || (audience(def) != "internal" && outside_path_hidden(contract, ent, &path)) {
                return false;
            }
        }
    }
    // an image read through a link counts if this copy shows it (a layout changed since may name one it never had)
    mine.retain(|k| !k.contains('.') || f.data.pointer("/record").and_then(|r| r.get(k)).is_some());
    if !mine.is_subset(&shown_hidden("record")) || !my_lines.is_subset(&shown_hidden("lines")) {
        return false;
    }
    if let Some((lent, ldef, _)) = line_entity(contract, ddef) {
        // what the lines' access rules read through links, read once for all of them
        let links = access::Links::new(db, contract);
        for l in f.data.get("lines").and_then(|l| l.as_array()).into_iter().flatten() {
            let lid = l.get("id").and_then(|i| i.as_str()).unwrap_or("");
            let readable = match get_one(db, lent, lid) {
                Ok(cur) => access::can_with(&links, ldef, actor, "read", &cur),
                Err((404, ..)) => access::can_with(&links, ldef, actor, "read", l),
                Err(_) => false,
            };
            if !readable {
                return false;
            }
        }
    }
    true
}

/// Every kept version this person may open, for the Files page: the record's
/// readable and `may_open` passes, the same as opening it from the record.
/// Each is `{entity, record_id, doc, title, version, name, mime, size, at, url}`.
pub(crate) fn kept_files(db: &Connection, contract: &Value, actor: &Actor) -> Vec<Value> {
    let mut keys: Vec<(String, String, String)> = vec![];
    if let Ok(mut st) = db.prepare("SELECT DISTINCT entity, record_id, doc FROM _documents") {
        if let Ok(rows) = st.query_map(params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
            keys.extend(rows.flatten());
        }
    }
    let mut out = vec![];
    for (ent, id, doc) in keys {
        let Some(edef) = contract.get("entities").and_then(|e| e.get(&ent)) else { continue };
        let defs = defs(edef);
        let Some(ddef) = defs.get(&doc) else { continue };
        if readable(contract, db, actor, &ent, &id).is_err() {
            continue;
        }
        let title = ddef.get("title").and_then(|t| t.as_str()).unwrap_or(&doc).to_string();
        for f in frozen(db, &ent, &id, &doc, None) {
            if !may_open(db, contract, &ent, &doc, edef, ddef, actor, &f) {
                continue;
            }
            let (ext, mime, size) = if f.has_pdf() { ("pdf", "application/pdf", f.pdf_size.unwrap_or(f.size)) } else { ("html", "text/html", f.size) };
            let mut item = json!({"entity": ent, "record_id": id, "doc": doc, "title": title, "version": f.version,
                "name": with_ext(&f.filename, ext), "mime": mime, "size": size, "at": f.rendered_at,
                "url": format!("/api/v1/documents/{}/{}/{}?version={}&format={}", ent, id, doc, f.version, ext)});
            if let Some(template) = visible_template(db, contract, actor, f.template.as_ref()) {
                item["template"] = template.to_json();
            }
            out.push(item);
        }
    }
    out
}

/// `GET /api/v1/documents/{Entity}/{id}`: the documents of a record and their kept versions.
pub fn list(db: &Connection, contract: &Value, actor: &Actor, ent: &str, id: &str) -> Result<Value, ApiErr> {
    let (edef, rec) = readable(contract, db, actor, ent, id)?;
    let loader = lookups::Loader::new(db, contract);
    let items: Vec<Value> = defs(edef)
        .iter()
        .filter_map(|(name, ddef)| {
            let versions: Vec<_> = frozen(db, ent, id, name, None).iter().map(|f| {
                let opens = may_open(db, contract, ent, name, edef, ddef, actor, f);
                let template = visible_template(db, contract, actor, f.template.as_ref());
                f.json(opens, template)
            }).collect();
            let available = applies(&loader, ent, edef, ddef, &rec, actor) == Some(true);
            if !available && versions.is_empty() {
                return None;
            }
            let draft_current = available && !versions.is_empty() && current_is_draft(edef, ddef, &rec);
            let mut item = json!({"name": name, "title": ddef.get("title").and_then(|t| t.as_str()).unwrap_or(name), "audience": audience(ddef),
                "freeze_on": ddef.get("freeze_on"), "url": format!("/api/v1/documents/{}/{}/{}", ent, id, name), "pdf": is_layout(ddef),
                "versions": versions});
            if draft_current {
                item["draft_current"] = json!(true);
            }
            if !available {
                item["preview_available"] = json!(false);
            }
            Some(item)
        })
        .collect();
    Ok(json!({"items": items}))
}

/// What a document request answers with.
pub enum Served {
    /// The data object (`?format=json`).
    Json(Value),
    /// HTML: its bytes, or a kept file the host must read (`file_id`).
    Html { body: Option<Vec<u8>>, file_id: Option<String>, filename: String, version: Option<i64>, warnings: Vec<String> },
    /// A layout's PDF (`?format=pdf`), as `Html`, with what drawing it noted
    /// (text the font has no letters for) when it was made now.
    Pdf { body: Option<Vec<u8>>, file_id: Option<String>, filename: String, version: Option<i64>, warnings: Vec<String> },
}

fn query_params(q: &str) -> HashMap<String, String> {
    q.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (crate::pct(k), crate::pct(v))).collect()
}

/// Is this request for a document's HTML or PDF (as opposed to its data)?
pub fn is_html(path: &str, query: &str) -> bool {
    let segs: Vec<String> = path.trim_matches('/').split('/').map(crate::path_decode).collect();
    let p: Vec<&str> = segs.iter().map(|s| s.as_str()).collect();
    p.len() == 6 && p[0] == "api" && p[1] == "v1" && p[2] == "documents" && query_params(query).get("format").map(|f| f != "json").unwrap_or(true)
}

/// `GET /api/v1/documents/{Entity}/{id}/{doc}`: the latest kept version, a
/// given `?version=N`, or a draft rendered now (none kept yet, a state before
/// issue that is not also after issue, or `?preview=1`). `?format=json` gives
/// the data object instead of HTML, and `?format=pdf` a layout's PDF.
#[allow(clippy::too_many_arguments)]
pub fn serve(db: &Connection, contract: &Value, files: Option<&dyn FileStore>, actor: &Actor, ent: &str, id: &str, doc: &str, query: &str, json_only: bool) -> Result<Served, ApiErr> {
    let (edef, rec) = readable(contract, db, actor, ent, id)?;
    let docs = defs(edef);
    let ddef = docs.get(doc).ok_or_else(|| not_found(format!("{} has no document `{}`", ent, doc)))?;
    let q = query_params(query);
    let as_json = json_only || q.get("format").map(|f| f == "json").unwrap_or(false);
    let as_pdf = !as_json && q.get("format").map(|f| f == "pdf").unwrap_or(false);
    if let Some(f) = q.get("format").filter(|f| !["json", "pdf", "html"].contains(&f.as_str())) {
        return Err((400, "bad_request", format!("format `{}`: use html (the default), pdf or json", f), Some("format".to_string())));
    }
    let version = match q.get("version") {
        Some(v) => Some(v.parse::<i64>().map_err(|_| (400, "bad_request", "version must be a number".to_string(), Some("version".to_string())))?),
        None => None,
    };
    let template = q.get("template");
    if template.is_some() && version.is_some() {
        return Err((422, "invalid_document_template", "template preview cannot be used with version".into(), Some("template".into())));
    }
    let preview = template.is_some() || q.get("preview").map(|p| p == "1" || p == "true").unwrap_or(false);
    let loader = lookups::Loader::new(db, contract);
    // A request for a kept version does not evaluate today's condition.
    let available = version.is_none() && applies(&loader, ent, edef, ddef, &rec, actor) == Some(true);
    let kept = if version.is_none() && (preview || (available && current_is_draft(edef, ddef, &rec))) { None } else { frozen(db, ent, id, doc, version).pop() };
    if version.is_some() && kept.is_none() {
        return Err(not_found(format!("{} `{}` has no version {} of `{}`", ent, id, version.unwrap_or(0), doc)));
    }
    if kept.is_none() && !available {
        return Err(not_found(format!("{} `{}` does not use document `{}`", ent, id, doc)));
    }
    // a template has no PDF of Keelson's own; a kept version may still hold one (an archived file an import brought in)
    if template.is_none() && as_pdf && !is_layout(ddef) && !kept.as_ref().map(|f| f.has_pdf()).unwrap_or(false) {
        return Err((
            415,
            "pdf_not_available",
            format!("`{}` is an HTML template, so Keelson does not make its PDF; open it and print it from the browser (Save as PDF), or describe it as a `layout`", doc),
            None,
        ));
    }
    if let Some(f) = kept {
        if !may_open(db, contract, ent, doc, edef, ddef, actor, &f) {
            return Err((403, "not_allowed", format!("version {} of `{}` was made by someone who can see fields or lines you cannot", f.version, doc), None));
        }
        if as_json {
            let mut data = f.data;
            if let Some(doc) = data["doc"].as_object_mut() {
                doc.remove("template");
            }
            if let Some(template) = visible_template(db, contract, actor, f.template.as_ref()) {
                data["doc"]["template"] = template.to_json();
            }
            return Ok(Served::Json(data));
        }
        // a version kept only as a PDF (an archived file) is that PDF, whichever format is asked for
        if as_pdf || !f.has_html() {
            let (body, file_id) = match (&f.pdf, &f.pdf_file_id) {
                (Some(b64), _) => (Some(crate::assets::unbase64(b64).ok_or_else(|| (500, "server_error", "the kept PDF is damaged".to_string(), None))?), None),
                (None, Some(fid)) => {
                    let s = files.ok_or_else(|| (501, "files_not_configured", "this server has no file storage, so it cannot read the kept document".to_string(), None))?;
                    match s.get(fid).map_err(|e| (500, "file_store_error", format!("could not read the document: {}", e), None))? {
                        Some(b) => (Some(b), None),
                        None => (None, Some(fid.clone())),
                    }
                }
                (None, None) => return Err(not_found(format!("version {} of `{}` was kept without a PDF", f.version, doc))),
            };
            return Ok(Served::Pdf { body, file_id, filename: with_ext(&f.filename, "pdf"), version: Some(f.version), warnings: vec![] });
        }
        let (body, file_id) = match (&f.html, &f.file_id) {
            (Some(h), _) => (Some(h.clone().into_bytes()), None),
            (None, Some(fid)) => {
                let s = files.ok_or_else(|| (501, "files_not_configured", "this server has no file storage, so it cannot read the kept document".to_string(), None))?;
                match s.get(fid).map_err(|e| (500, "file_store_error", format!("could not read the document: {}", e), None))? {
                    Some(b) => (Some(b), None),
                    None => (None, Some(fid.clone())),
                }
            }
            (None, None) => return Err(not_found("the kept document is missing".to_string())),
        };
        return Ok(Served::Html { body, file_id, filename: f.filename, version: Some(f.version), warnings: vec![] });
    }
    let disclosure = Disclosure::Draw(actor);
    let resolved = resolve_definition(&loader, ent, doc, ddef, template.map(|id| (actor, id.as_str())), &disclosure)?;
    let ddef = &resolved.definition;
    let mut warnings = preview_warnings(contract, &resolved);
    let mut meta = doc_meta(doc, ddef, false, None, None);
    if let Some(template) = visible_template(db, contract, actor, resolved.template.as_ref()) {
        meta["template"] = template.to_json();
    }
    if !warnings.is_empty() {
        meta["warnings"] = json!(warnings);
    }
    let data = data_object(db, contract, ent, edef, ddef, rec, actor, meta, false).data;
    if as_json {
        return Ok(Served::Json(data));
    }
    let (mut r, _) = render(&loader, files, doc, &resolved, &data, true, as_pdf, &disclosure)?;
    let filename = filename(ddef, doc, &data["record"]);
    warnings.append(&mut r.warnings);
    if as_pdf {
        return Ok(Served::Pdf { body: r.pdf, file_id: None, filename: with_ext(&filename, "pdf"), version: None, warnings });
    }
    if template.is_some() {
        // Keep the print banner on every page, even across automatic breaks.
        r.html = r.html.replacen("</style>", "@media print { .keelson-draft { position: fixed; top: 0; left: 0; right: 0; } }</style>", 1);
        if !warnings.is_empty() {
            let notices = warnings.iter().map(|w| format!("<p>{}</p>", escape_html(w))).collect::<String>();
            r.html = r.html.replacen("<div class=\"sheet\">", &format!("<div class=\"sheet\">{notices}"), 1);
        }
    }
    Ok(Served::Html { body: Some(r.html.into_bytes()), file_id: None, filename, version: None, warnings })
}

/// Response headers for a document's HTML: shown inline, never cached, and
/// with no script, frame, form or outside resource allowed.
pub fn headers(filename: &str) -> Vec<(String, String)> {
    let d = crate::files::disposition(filename).replacen("attachment", "inline", 1);
    vec![
        ("Content-Disposition".into(), d),
        ("X-Content-Type-Options".into(), "nosniff".into()),
        ("Cache-Control".into(), "private, no-store".into()),
        ("Content-Security-Policy".into(), "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'self'".into()),
        // the UI shows documents in a frame of its own (not DENY, the default)
        ("X-Frame-Options".into(), "SAMEORIGIN".into()),
        ("Referrer-Policy".into(), "no-referrer".into()),
    ]
}

/// Response headers for a layout's PDF: shown inline, never cached. The PDF
/// is Keelson's own (no script, no actions, no links out). Browsers' PDF
/// viewers refuse to run under `sandbox` or `object-src 'none'`, so the
/// policy only keeps it out of other sites' frames. What drawing noted is
/// said in `Keelson-Warnings` (ASCII).
pub fn pdf_headers(filename: &str, warnings: &[String]) -> Vec<(String, String)> {
    let d = crate::files::disposition(filename).replacen("attachment", "inline", 1);
    let mut h = vec![
        ("Content-Disposition".into(), d),
        ("X-Content-Type-Options".into(), "nosniff".into()),
        ("Cache-Control".into(), "private, no-store".into()),
        ("Content-Security-Policy".into(), "frame-ancestors 'self'".into()),
        ("X-Frame-Options".into(), "SAMEORIGIN".into()),
        ("Referrer-Policy".into(), "no-referrer".into()),
    ];
    h.extend(warnings_header(warnings));
    h
}

pub(crate) fn warnings_header(warnings: &[String]) -> Option<(String, String)> {
    (!warnings.is_empty()).then(|| {
        let text = warnings.join("; ").chars().map(|c| if c.is_ascii_graphic() || c == ' ' { c } else { '?' }).take(1000).collect();
        ("Keelson-Warnings".into(), text)
    })
}

/// The JSON routes (`route()` and MCP): the list, and a document's data.
pub fn route(app: &App, actor: &Actor, parts: &[&str], query: &str) -> Result<Value, ApiErr> {
    match parts {
        [] => {
            let args = query_params(query);
            let required = |key: &str| args.get(key).filter(|v| !v.is_empty())
                .ok_or_else(|| (400, "bad_request", format!("{key} is required"), Some(key.into())));
            templates::uses_of(&lookups::Loader::new(&app.db, &app.contract), actor, required("entity")?, required("template")?)
        }
        [ent, id] => list(&app.db, &app.contract, actor, ent, id),
        [ent, id, doc] => match serve(&app.db, &app.contract, app.files.as_deref(), actor, ent, id, doc, query, true)? {
            Served::Json(v) => Ok(v),
            Served::Html { .. } | Served::Pdf { .. } => Err((500, "server_error", "expected the data object".to_string(), None)),
        },
        _ => Err(not_found("no such route".to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_layout_keeps_pdf_and_html_bytes() {
        use sha2::{Digest, Sha256};

        let def: Value = serde_yaml::from_str(include_str!("../tests-fixtures/shipped-papers.yaml")).unwrap();
        let logo = include_bytes!("../../keelson/tests-fixtures/pal.png");
        let mut actual = Vec::new();
        for draft in [false, true] {
            let data = json!({
                "record": {
                    "reference": "EX-0101", "recipient": "Example Workshop",
                    "address": "12 Sample Lane, Example Town", "email": "workshop@example.test",
                    "issued_on": "2026-12-01", "notes": "Delivery: By appointment",
                },
                "lines": (1..=44).map(|i| json!({
                    "description": format!("Sample task {i}"), "quantity": 2, "amount": 125,
                })).collect::<Vec<_>>(),
                "doc": { "title": "Work estimate", "final": !draft, "version": 2 },
            });
            let mut embeds = Embeds::default();
            embeds.assets.insert("logo".into(), ("image/png".into(), Arc::new(logo.to_vec())));
            let rendered = render_with(embeds, "estimate", &def, &data, draft, true).unwrap();
            assert!(rendered.warnings.is_empty(), "{:?}", rendered.warnings);
            actual.push([format!("{:x}", Sha256::digest(rendered.pdf.unwrap())), format!("{:x}", Sha256::digest(rendered.html))]);
        }
        // SHA-256 of the complete PDF and HTML from before these options, issued then draft.
        assert_eq!(actual, [
            ["5e49595ba9946d812df999711480dd8def1b450a2220782208a996caad920325", "5a23c900f98f8778a19a8a2652ba7e03a890ddfddbd00f1c3fc06b45456a4e8f"],
            ["cbf94a1854c503a316fbcf64e97f02e2497dc93154c81143406e14984e0da950", "63b8189c2c9c82928399c19bc60878b485f2950222e4e1e372be362d4fec4b6d"],
        ]);
    }

    #[test]
    fn money_has_two_decimals_and_separators() {
        assert_eq!(money(0.0), "0.00");
        assert_eq!(money(1234.5), "1,234.50");
        assert_eq!(money(-1234567.126), "-1,234,567.13");
        assert_eq!(money(999.999), "1,000.00");
        assert_eq!(money(-0.001), "0.00");
    }

    #[test]
    fn templates_are_read_without_running_them() {
        let t = "<img src=\"{{ asset('logo') }}\">{{ asset(\"stamp\") }}{{ myasset('x') }}{{ record.number }}{{ record.customer_name|upper }}{% for l in lines %}{{ l.qty }}{{ l.desc.title }}{% endfor %}";
        assert_eq!(asset_names(t), vec!["logo", "stamp"]);
        assert_eq!(attrs_of(t, "record").into_iter().collect::<Vec<_>>(), vec!["customer_name", "number"]);
        assert_eq!(line_vars(t), vec!["l"]);
        assert_eq!(attrs_of(t, "l").into_iter().collect::<Vec<_>>(), vec!["desc", "qty"]);
    }

    #[test]
    fn escaping_and_helpers() {
        let data = json!({"record": {"name": "<b>Acme</b>", "note": "a\nb<c", "total": 1234.5, "due": "2026-11-30"}});
        let env = environment(Arc::default());
        let t = env.template_from_str("{{ record.name }}|{{ record.note|nl2br }}|{{ money(record.total) }}|{{ record.due|date('DD/MM/YYYY') }}|{{ money(record.missing) }}").unwrap();
        let ctx: BTreeMap<String, minijinja::Value> = data.as_object().unwrap().iter().map(|(k, v)| (k.clone(), to_mj(v))).collect();
        assert_eq!(t.render(ctx).unwrap(), "&lt;b&gt;Acme&lt;&#x2f;b&gt;|a<br>\nb&lt;c|1,234.50|30/11/2026|");
    }

    /// The fuel the sample quotation uses for `n` lines.
    fn sample_fuel(n: usize) -> u64 {
        let yaml = include_str!("../../keelson/src/quotation_template_sample.yaml");
        let contract = crate::changes::parse_and_check(yaml).unwrap();
        let t = contract.pointer("/entities/Quotation/documents/quotation/template").and_then(|t| t.as_str()).unwrap().to_string() + "{{ fuel_used() }}";
        let png = || ("image/png".to_string(), Arc::new(vec![0u8]));
        let embeds = Embeds { assets: [("logo".to_string(), png()), ("stamp".to_string(), png())].into_iter().collect(), ..Default::default() };
        let mut env = environment_with(Arc::new(embeds), fuel_for(n));
        env.add_function("fuel_used", |st: &minijinja::State| st.fuel_levels().map(|f| f.0).unwrap_or(0));
        let line = json!({"title": "Keelson setup", "detail": "Contract\nroles", "bullets": "Workshop\nTraining\nSupport", "quantity": 2, "unit_price": 4500.5, "amount": 9001.0, "tax": 720.08, "net": 9721.08});
        let data = json!({"record": {"number": "Q-2026-0001", "company_name": "A", "company_registration": "1", "company_address": "x\ny", "company_contact": "c", "company_about": "about",
            "customer_name": "B", "customer_address": "p\nq", "attention": "Jazz", "date": "2026-11-30", "tax_rate": 8, "validity": "30 days", "payment_terms": "30 days", "delivery": "d",
            "subtotal": 1.0, "tax": 1.0, "total": 2.0}, "lines": vec![line; n], "doc": {"final": true}});
        let ctx: BTreeMap<String, minijinja::Value> = data.as_object().unwrap().iter().map(|(k, v)| (k.clone(), to_mj(v))).collect();
        let out = env.template_from_str(&t).unwrap().render(ctx).unwrap();
        out.rsplit('>').next().unwrap().trim().parse().unwrap()
    }

    #[test]
    fn fuel_scales_with_lines() {
        let (base, per) = (sample_fuel(0), (sample_fuel(100) - sample_fuel(0)) / 100);
        // what the FUEL docs say, with room to spare
        assert!(base < FUEL / 10 && per * 10 < FUEL_PER_LINE, "base {} per line {}", base, per);
        // a thousand lines renders, and so would ten thousand
        assert!(sample_fuel(1000) < fuel_for(1000) / 10);
        assert!(sample_fuel(10_000) < fuel_for(10_000));
    }

    #[test]
    fn banner_goes_inside_body() {
        assert!(with_banner("<html><body class=x><p>hi</p></body></html>").starts_with("<html><body class=x><div class=\"keelson-draft\""));
        assert!(with_banner("<p>hi</p>").starts_with("<div class=\"keelson-draft\""));
    }
}

#[cfg(test)]
mod layout_options_tests;
