//! Related records on a record's page: sections declared under an entity's
//! `related:` and run when the page opens, with nothing stored (like views).
//! Every read goes through `listing::list` as the viewer, so row access,
//! hidden fields, computed values and the time zone are the same as lists.
use crate::*;
use keelson_expr::{Expr, Kind};
use std::collections::BTreeSet;

/// One page of a section asked for on its own: default and most.
pub const PAGE: usize = 20;
pub const PAGE_MAX: usize = 100;
/// Rows a section shows on the record's page when `limit` is not given.
pub const SHOWN: usize = 5;

const PLAIN_KEYS: [&str; 6] = ["title", "entity", "via", "where", "sort", "limit"];
/// Words of the list's query string: a field so named cannot be filtered on
/// by name (`?labels=vip` asks for names), so a section cannot link or
/// filter by one.
const LIST_WORDS: [&str; 6] = ["q", "sort", "limit", "offset", "fields", "labels"];
const TIMELINE_KEYS: [&str; 3] = ["title", "timeline", "limit"];
const SOURCE_KEYS: [&str; 7] = ["entity", "via", "at", "title", "text", "direction", "where"];
/// Sources one timeline may merge.
const SOURCES_MAX: usize = 10;
/// Sorts after every record id (ids are text compared byte by byte, in Rust
/// and in the databases alike): "every record at this moment" in a cursor.
const LAST_ID: &str = "\u{10FFFF}";

fn valid_name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_lowercase) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn field<'a>(e: &'a Value, f: &str) -> Option<&'a Value> {
    e["fields"].get(f).or_else(|| e["computed"].get(f))
}
fn own(e: &Value, f: &str) -> bool {
    field(e, f).is_some() || matches!(f, "created_at" | "updated_at")
}
fn typ<'a>(e: &'a Value, f: &str) -> &'a str {
    if matches!(f, "created_at" | "updated_at") { return "datetime"; }
    field(e, f).and_then(|d| d["type"].as_str()).unwrap_or("")
}
fn sort_field(sec: &Value) -> &str {
    let s = sec["sort"].as_str().unwrap_or("-created_at");
    s.strip_prefix('-').unwrap_or(s)
}

/// The sections of an entity, in contract order.
pub fn sections(edef: &Value) -> impl Iterator<Item = (&String, &Value)> {
    edef.get("related").and_then(Value::as_object).into_iter().flatten()
}

/// Everything wrong with the `related:` sections of every entity.
pub fn check(c: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in c["entities"].as_object().into_iter().flatten() {
        let Some(rel) = edef.get("related") else { continue };
        let Some(rel) = rel.as_object() else {
            errs.push(format!("{ename}.related: must be a map of sections"));
            continue;
        };
        for (name, sec) in rel {
            let at = format!("{ename}.related.{name}");
            if !valid_name(name) {
                errs.push(format!("{at}: a section name must match [a-z][a-z0-9_]*"));
            }
            let Some(o) = sec.as_object() else {
                errs.push(format!("{at}: must be a map"));
                continue;
            };
            let keys: &[&str] = if o.contains_key("timeline") { &TIMELINE_KEYS } else { &PLAIN_KEYS };
            for k in o.keys().filter(|k| !keys.contains(&k.as_str())) {
                errs.push(format!("{at}: unknown key `{k}` (use {})", keys.join(", ")));
            }
            if sec.get("title").is_some_and(|t| !t.is_string()) {
                errs.push(format!("{at}.title: must be text"));
            }
            if sec.get("limit").is_some_and(|n| !n.as_u64().is_some_and(|n| (1..=PAGE_MAX as u64).contains(&n))) {
                errs.push(format!("{at}.limit: must be a whole number from 1 to {PAGE_MAX}"));
            }
            if o.contains_key("timeline") {
                errs.extend(check_timeline(c, ename, &at, &sec["timeline"]));
                continue;
            }
            errs.extend(check_source(c, ename, &at, sec));
            if let Some(s) = sec.get("sort") {
                match s.as_str() {
                    None => errs.push(format!("{at}.sort: must be text, a field name with `-` in front for newest first")),
                    Some(_) => {
                        let f = sort_field(sec);
                        if let Some(child) = sec["entity"].as_str().and_then(|n| c["entities"].get(n)) {
                            if !own(child, f) || typ(child, f) == "file" {
                                errs.push(format!("{at}.sort: `{f}` is not a field of {} that can be sorted on", sec["entity"].as_str().unwrap_or("")));
                            }
                        }
                    }
                }
            }
        }
    }
    errs
}

/// A timeline: a list of sources, each one entity by its link here, with
/// `at` (a stored date or datetime) and the fields an item shows.
fn check_timeline(c: &Value, ename: &str, at: &str, t: &Value) -> Vec<String> {
    let mut errs = vec![];
    let Some(list) = t.as_array().filter(|l| (1..=SOURCES_MAX).contains(&l.len())) else {
        return vec![format!("{at}.timeline: must be a list of 1 to {SOURCES_MAX} sources, each {{entity, via, at}}")];
    };
    let mut seen = BTreeSet::new();
    for (i, src) in list.iter().enumerate() {
        let at = format!("{at}.timeline[{i}]");
        let Some(o) = src.as_object() else {
            errs.push(format!("{at}: must be a map {{entity, via, at}}"));
            continue;
        };
        for k in o.keys().filter(|k| !SOURCE_KEYS.contains(&k.as_str())) {
            errs.push(format!("{at}: unknown key `{k}` (use {})", SOURCE_KEYS.join(", ")));
        }
        errs.extend(check_source(c, ename, &at, src));
        let Some(child) = src["entity"].as_str().and_then(|n| c["entities"].get(n)) else { continue };
        let cname = src["entity"].as_str().unwrap_or("");
        if !seen.insert(cname) {
            errs.push(format!("{at}.entity: {cname} is already a source of this timeline; one source per entity"));
        }
        let when = src["at"].as_str().unwrap_or("");
        if !matches!(child["fields"][when]["type"].as_str(), Some("date" | "datetime")) {
            errs.push(format!("{at}.at: must be a date or datetime field of {cname}; `{when}` is not"));
        } else if LIST_WORDS.contains(&when) {
            errs.push(format!("{at}.at: a field named `{when}` cannot be listed by (it is a word of the list's query: {}); rename the field", LIST_WORDS.join(", ")));
        }
        for k in ["title", "text"] {
            if let Some(f) = src.get(k) {
                if !f.as_str().is_some_and(|f| field(child, f).is_some() && typ(child, f) != "file") {
                    errs.push(format!("{at}.{k}: must be a field of {cname} (not a file)"));
                }
            }
        }
        if let Some(f) = src.get("direction") {
            if !f.as_str().is_some_and(|f| child["fields"][f]["type"] == "enum") {
                errs.push(format!("{at}.direction: must be an enum field of {cname}"));
            }
        }
    }
    errs
}

/// Section names are unique: YAML keeps only the last of two equal keys, so
/// the contract text's own duplicate-key error (`duplicate entry with key
/// "deals"`) is reported when it names a section.
pub fn named_twice(c: &Value, yaml_error: &str) -> Vec<String> {
    let Some(key) = yaml_error.split_once("duplicate entry with key \"").and_then(|(_, rest)| rest.split_once('"')).map(|(k, _)| k) else { return vec![] };
    c["entities"].as_object().into_iter().flatten()
        .filter(|(_, d)| d["related"].get(key).is_some())
        .map(|(e, _)| format!("{e}.related: two sections are named `{key}`; give each its own name"))
        .collect()
}

/// The checks a plain section and a timeline source share: `entity`, `via`
/// and `where`.
fn check_source(c: &Value, ename: &str, at: &str, sec: &Value) -> Vec<String> {
    let mut errs = vec![];
    let Some((child_name, child)) = sec["entity"].as_str().and_then(|n| c["entities"].get(n).map(|d| (n, d))) else {
        errs.push(format!("{at}.entity: must name an entity"));
        return errs;
    };
    let via = sec["via"].as_str().unwrap_or("");
    let v = &child["fields"][via];
    if v["type"] != "ref" || v["entity"] != ename {
        errs.push(format!("{at}.via: must be a ref field of {child_name} that points to {ename}; `{via}` is not"));
    } else if LIST_WORDS.contains(&via) {
        errs.push(format!("{at}.via: a link named `{via}` cannot be listed by (it is a word of the list's query: {}); rename the field", LIST_WORDS.join(", ")));
    }
    if let Some(w) = sec.get("where") {
        match w.as_str() {
            None => errs.push(format!("{at}.where: must be an expression, e.g. \"status == 'ISSUED'\"")),
            Some(src) => match keelson_expr::parse(src) {
                Err(e) => errs.push(format!("{at}.where: expression `{src}` does not parse: {}", e.0)),
                Ok(x) => {
                    for p in keelson_expr::paths(&x) {
                        if p.len() != 1 || !own(child, &p[0]) {
                            errs.push(format!("{at}.where: `{}` is not a field of {child_name} (only its own fields, no links)", p.join(".")));
                        }
                    }
                    let (_, calls) = keelson_expr::references(&x);
                    for f in calls.iter().filter(|f| !keelson_expr::FUNCTIONS.contains(&f.as_str())) {
                        errs.push(format!("{at}.where: unknown function `{f}`"));
                    }
                }
            },
        }
    }
    errs
}

/// What `keelson validate` and change review warn about: a `where` on a
/// computed value makes the section read every linked record to filter and count.
pub fn warnings(c: &Value) -> Vec<String> {
    let mut out = vec![];
    for (ename, edef) in c["entities"].as_object().into_iter().flatten() {
        for (name, sec) in sections(edef) {
            for src in sources(sec) {
                let Some(child) = src["entity"].as_str().and_then(|n| c["entities"].get(n)) else { continue };
                let Some(x) = src["where"].as_str().and_then(|s| keelson_expr::parse(s).ok()) else { continue };
                let cname = src["entity"].as_str().unwrap_or("");
                let computed: BTreeSet<String> = keelson_expr::paths(&x).into_iter().filter_map(|p| p.into_iter().next()).filter(|f| child["computed"].get(f).is_some()).collect();
                if !computed.is_empty() {
                    out.push(format!("{ename}.related.{name}: `where` uses the computed value{} {}: this section reads every linked {cname} record to filter and count them", if computed.len() > 1 { "s" } else { "" }, computed.into_iter().collect::<Vec<_>>().join(", ")));
                } else if as_filters(child, &x).is_none() {
                    out.push(format!("{ename}.related.{name}: `where` is more than `field == 'text'` and `field in [...]` on text fields joined by &&, so it cannot run in the database: this section reads every linked {cname} record to filter and count them"));
                }
            }
            // a timeline pages by index only on an indexed `at`
            for src in sec["timeline"].as_array().into_iter().flatten() {
                let (Some(cname), Some(at)) = (src["entity"].as_str(), src["at"].as_str()) else { continue };
                let Some(child) = c["entities"].get(cname) else { continue };
                if child["fields"].get(at).is_some() && !crate::indexed_fields(child).iter().any(|f| f == at) {
                    out.push(format!("{ename}.related.{name}: {cname}.{at} has no index (add `index: true`): each page of this timeline reads every linked {cname} record"));
                }
            }
        }
    }
    out
}

/// A plain section is its own single source; a timeline has its list.
fn sources(sec: &Value) -> Vec<&Value> {
    match sec.get("timeline").and_then(Value::as_array) {
        Some(list) => list.iter().collect(),
        None => vec![sec],
    }
}

/// May this person see this source? Never when its entity is unreadable to
/// them, or when its link, filter, order or shown fields name a field they
/// may not read.
fn source_visible(c: &Value, actor: &Actor, src: &Value, sort: Option<&str>) -> bool {
    let Some(e) = src["entity"].as_str().and_then(|n| c["entities"].get(n)) else { return false };
    if !access::may_ever(c, e, actor, "read") {
        return false;
    }
    let hidden = access::hidden(c, e, actor);
    let paths = access::hidden_paths(c, e, actor);
    let named = [src["via"].as_str(), sort, src["at"].as_str(), src["title"].as_str(), src["text"].as_str(), src["direction"].as_str()];
    !(named.into_iter().flatten().any(|f| hidden.contains(f) || paths.contains(f))
        || src["where"].as_str().is_some_and(|s| access::expr_reveals(s, &paths)))
}

/// The timeline sources this person may see, by position.
fn visible_sources(c: &Value, actor: &Actor, sec: &Value) -> Vec<usize> {
    sources(sec).into_iter().enumerate().filter(|(_, s)| source_visible(c, actor, s, None)).map(|(i, _)| i).collect()
}

/// Shared visibility decision for the endpoints, MCP, the served contract and
/// change review. A timeline shows when one of its sources does; the others
/// are left out of it.
pub(crate) fn visible(c: &Value, actor: &Actor, sec: &Value) -> bool {
    match kind(sec) {
        "timeline" => !visible_sources(c, actor, sec).is_empty(),
        _ => source_visible(c, actor, sec, Some(sort_field(sec))),
    }
}

/// The served contract (`/api/v1/meta`): sections this person may not see are
/// left out of each entity they may read.
pub fn filter_entity(c: &Value, actor: &Actor, served: &mut Value) {
    let Some(rel) = served.get_mut("related").and_then(Value::as_object_mut) else { return };
    rel.retain(|_, sec| visible(c, actor, sec));
    for (_, sec) in rel.iter_mut() {
        let shown = visible_sources(c, actor, sec);
        if let Some(list) = sec.get_mut("timeline").and_then(Value::as_array_mut) {
            let mut i = 0;
            list.retain(|_| { i += 1; shown.contains(&(i - 1)) });
        }
    }
    if rel.is_empty() {
        if let Some(o) = served.as_object_mut() {
            o.remove("related");
        }
    }
}

/// What a screen needs beside the definition: each section's title, kind and
/// how many rows it shows.
pub fn annotate(served: &mut Value) {
    for (_, e) in served.get_mut("entities").and_then(Value::as_object_mut).into_iter().flatten() {
        for (name, sec) in e.get_mut("related").and_then(Value::as_object_mut).into_iter().flatten() {
            if sec.get("title").is_none() {
                sec["title"] = json!(name);
            }
            if sec.get("limit").is_none() {
                sec["limit"] = json!(SHOWN);
            }
            sec["kind"] = json!(kind(sec));
            if kind(sec) == "list" && sec.get("sort").is_none() {
                sec["sort"] = json!("-created_at");
            }
        }
    }
}

fn kind(sec: &Value) -> &'static str {
    if sec.get("timeline").is_some() { "timeline" } else { "list" }
}

fn not_found(ent: &str, id: &str) -> ApiErr {
    (404, "not_found", format!("{ent} `{id}` not found"), None)
}
fn bad(s: impl Into<String>, field: &str) -> ApiErr {
    (400, "bad_request", s.into(), Some(field.into()))
}

/// The parent record, only when this person may read it: otherwise it does
/// not exist as far as they can tell (404), exactly as `GET /records/{E}/{id}`.
fn parent<'a>(db: &Connection, c: &'a Value, actor: &Actor, ent: &str, id: &str) -> Result<&'a Value, ApiErr> {
    let edef = c["entities"].get(ent).ok_or((404, "unknown_entity", format!("unknown entity `{ent}`"), None))?;
    let rec = get_one(db, ent, id).map_err(|_| not_found(ent, id))?;
    if !access::can(db, c, edef, actor, "read", &rec) {
        return Err(not_found(ent, id));
    }
    Ok(edef)
}

/// `GET /api/v1/records/{Entity}/{id}/related`: the first page of every
/// section this person may see, in contract order.
pub fn run_all(db: &Connection, c: &Value, actor: &Actor, ent: &str, id: &str, query: &str) -> Result<Value, ApiErr> {
    if let Some(k) = query.split('&').filter(|p| !p.is_empty()).map(|p| pct(p.split('=').next().unwrap_or(""))).next() {
        return Err(bad(format!("unknown argument `{k}`: ask for one section to page it"), &k));
    }
    set_clock(c);
    let edef = parent(db, c, actor, ent, id)?;
    let mut out = vec![];
    for (name, sec) in sections(edef) {
        if !visible(c, actor, sec) {
            continue;
        }
        let limit = sec["limit"].as_u64().map_or(SHOWN, |n| n as usize);
        // one section that cannot be read (too many records to filter) does not hide the others
        out.push(match run_section(db, c, actor, id, name, sec, limit, Page::First) {
            Ok(s) => s,
            Err((_, code, message, _)) => json!({"name": name, "title": sec.get("title").unwrap_or(&json!(name)), "kind": kind(sec), "error": {"code": code, "message": message}}),
        });
    }
    Ok(json!({"entity": ent, "id": id, "sections": out}))
}

/// `GET /api/v1/records/{Entity}/{id}/related/{section}?limit=&offset=`.
pub fn run_one(db: &Connection, c: &Value, actor: &Actor, ent: &str, id: &str, name: &str, query: &str) -> Result<Value, ApiErr> {
    let mut limit = PAGE;
    let mut offset = None;
    let mut cursor = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (pct(k), pct(v));
        let num = |k: &str| v.parse::<usize>().map_err(|_| bad(format!("{k} must be a whole number"), k));
        match k.as_str() {
            "limit" => limit = num("limit")?.clamp(1, PAGE_MAX),
            "offset" => offset = Some(num("offset")?),
            "cursor" => cursor = Some(v.clone()),
            _ => return Err(bad(format!("unknown argument `{k}` (use limit, and offset or cursor)"), &k)),
        }
    }
    set_clock(c);
    let edef = parent(db, c, actor, ent, id)?;
    let sec = edef["related"].get(name).filter(|s| visible(c, actor, s)).ok_or((404, "not_found", format!("{ent} has no related section `{name}`"), None))?;
    let page = match (kind(sec), offset, cursor) {
        ("timeline", None, cursor) => Page::Cursor(cursor),
        ("timeline", Some(_), _) => return Err(bad("a timeline pages by cursor: pass next_cursor as cursor", "offset")),
        (_, _, Some(_)) => return Err(bad("this section pages by offset: pass next_offset as offset", "cursor")),
        (_, offset, None) => Page::Offset(offset.unwrap_or(0)),
    };
    run_section(db, c, actor, id, name, sec, limit, page)
}

enum Page {
    First,
    Offset(usize),
    Cursor(Option<String>),
}

#[allow(clippy::too_many_arguments)]
fn run_section(db: &Connection, c: &Value, actor: &Actor, id: &str, name: &str, sec: &Value, limit: usize, page: Page) -> Result<Value, ApiErr> {
    let title = sec.get("title").unwrap_or(&json!(name)).clone();
    if kind(sec) == "timeline" {
        let cursor = match page { Page::Cursor(Some(s)) => Some(Cursor::parse(&s)?), _ => None };
        let body = timeline(db, c, actor, id, sec, limit, cursor)?;
        let mut out = json!({"name": name, "title": title, "kind": "timeline"});
        for (k, v) in body.as_object().into_iter().flatten() {
            out[k] = v.clone();
        }
        return Ok(out);
    }
    let offset = match page { Page::Offset(n) => n, _ => 0 };
    let body = plain(db, c, actor, id, sec, limit, offset)?;
    let mut out = json!({"name": name, "title": title, "kind": "list", "entity": sec["entity"], "via": sec["via"], "sort": sec.get("sort").unwrap_or(&json!("-created_at"))});
    for (k, v) in body.as_object().into_iter().flatten() {
        out[k] = v.clone();
    }
    Ok(out)
}

/// The list filters that mean exactly the same as `where`, when there are
/// some: `field == 'text'` and `field in ['a', 'b']` on a text-like field,
/// joined by `&&`. Anything else (`None`) is worked out record by record.
fn as_filters(e: &Value, x: &Expr) -> Option<Vec<(String, String)>> {
    // what the list takes as a value: not blank (`in` refuses one), no comma, plain text
    let plain = |v: &Value| v.as_str().filter(|s| !s.trim().is_empty() && !s.contains(',') && listing::classify_filter(s) == listing::FilterClass::Plain).map(String::from);
    let texty = |f: &str| matches!(typ(e, f), "text" | "enum" | "ref" | "user" | "email") && !LIST_WORDS.contains(&f);
    match &x.kind {
        Kind::Bin(op, a, b) if op == "&&" => {
            let mut out = as_filters(e, a)?;
            out.extend(as_filters(e, b)?);
            Some(out)
        }
        Kind::Bin(op, a, b) if op == "==" => match (&a.kind, &b.kind) {
            (Kind::Path(p), Kind::Lit(v)) | (Kind::Lit(v), Kind::Path(p)) if p.len() == 1 && texty(&p[0]) => Some(vec![(p[0].clone(), plain(v)?)]),
            _ => None,
        },
        Kind::In(a, b) => match (&a.kind, &b.kind) {
            (Kind::Path(p), Kind::List(items)) if p.len() == 1 && texty(&p[0]) && (1..=50).contains(&items.len()) => {
                let vals = items.iter().map(|i| match &i.kind { Kind::Lit(v) => plain(v), _ => None }).collect::<Option<Vec<_>>>()?;
                Some(vec![(format!("{}.in", p[0]), vals.join(","))])
            }
            _ => None,
        },
        _ => None,
    }
}

fn base_query(id: &str, src: &Value, child: &Value) -> (url::form_urlencoded::Serializer<'static, String>, Option<Expr>) {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair(src["via"].as_str().unwrap_or(""), id);
    let expr = src["where"].as_str().and_then(|s| keelson_expr::parse(s).ok());
    match expr.as_ref().map(|x| as_filters(child, x)) {
        None => (q, None),
        Some(Some(filters)) => {
            for (k, v) in filters {
                q.append_pair(&k, &v);
            }
            (q, None)
        }
        Some(None) => (q, expr),
    }
}

/// Every linked record (one read), refused past the cap without reading more
/// than one past it.
fn read_all(db: &Connection, c: &Value, actor: &Actor, cname: &str, child: &Value, q: &str) -> Result<Value, ApiErr> {
    let cap = crate::views::record_cap();
    let all = listing::list(db, c, actor, cname, child, &format!("{q}&limit={}", cap + 1))?;
    let n = all["total"].as_u64().unwrap_or(0) as usize;
    if n > cap {
        return Err(too_many(n));
    }
    Ok(all)
}

/// Exactly true counts; null and errors do not (as views and rollups).
fn passes(child: &Value, x: &Expr, row: &Value) -> bool {
    keelson_expr::eval(x, &keelson_engine::bindings(child, row)).ok() == Some(json!(true))
}

fn too_many(n: usize) -> ApiErr {
    (422, "too_many_records", format!("this section reads {n} records to apply its `where`, more than {}", crate::views::record_cap()), None)
}

fn plain(db: &Connection, c: &Value, actor: &Actor, id: &str, sec: &Value, limit: usize, offset: usize) -> Result<Value, ApiErr> {
    let cname = sec["entity"].as_str().unwrap_or("");
    let child = &c["entities"][cname];
    let (mut q, slow) = base_query(id, sec, child);
    q.append_pair("sort", sec["sort"].as_str().unwrap_or("-created_at"));
    let Some(x) = slow else {
        q.append_pair("limit", &limit.to_string());
        q.append_pair("offset", &offset.to_string());
        q.append_pair("labels", "1");
        return listing::list(db, c, actor, cname, child, &q.finish());
    };
    // `where` cannot be said as list filters: read the linked records and keep those it is true for
    let q = q.finish();
    db.read_snapshot(|| {
        let all = read_all(db, c, actor, cname, child, &q)?;
        let kept: Vec<Value> = all["items"].as_array().into_iter().flatten().filter(|r| passes(child, &x, r)).cloned().collect();
        let total = kept.len();
        let items: Vec<Value> = kept.into_iter().skip(offset).take(limit).collect();
        let next = offset + items.len();
        let labels = labels::for_items(db, c, actor, cname, child, &items, None);
        let mut out = json!({"items": items, "total": total, "_labels": labels});
        if next < total {
            out["next_offset"] = json!(next);
        }
        Ok(out)
    })
    .map_err(dberr)?
}

/// Where a timeline page ends: the last item's moment (UTC), entity and id.
/// Items run newest first by (moment, entity, id), each compared as text, all
/// from last to first. A `date` is placed at 00:00 of that day in
/// `app.timezone`.
struct Cursor {
    at: String,
    entity: String,
    id: String,
}

impl Cursor {
    fn parse(s: &str) -> Result<Cursor, ApiErr> {
        let wrong = || bad("cursor is not one this section gave: pass next_cursor as it came", "cursor");
        let v: Value = serde_json::from_str(s).map_err(|_| wrong())?;
        let [at, entity, id] = v.as_array().map(|a| a.as_slice()).unwrap_or(&[]) else { return Err(wrong()) };
        // `at` is whatever `moment` gave, so any text: a stored value is never refused
        let (Some(at), Some(entity), Some(id)) = (at.as_str(), entity.as_str(), id.as_str()) else { return Err(wrong()) };
        Ok(Cursor { at: at.into(), entity: entity.into(), id: id.into() })
    }
    fn text(at: &str, entity: &str, id: &str) -> String {
        json!([at, entity, id]).to_string()
    }
}

/// The moment an item sorts at: a datetime as stored (every write keeps it
/// in UTC, `YYYY-MM-DDTHH:MM:SSZ`; the stored text is what its source's
/// keyset compares, so a value written otherwise still pages without a stall),
/// a date at 00:00 of that day in the app's time zone.
fn moment(v: &str, date: bool, offset_min: i32) -> String {
    if !date {
        return v.to_string();
    }
    let sign = if offset_min < 0 { '-' } else { '+' };
    keelson_expr::normalize_datetime(&format!("{v}T00:00:00{sign}{:02}:{:02}", offset_min.abs() / 60, offset_min.abs() % 60)).unwrap_or_else(|| v.to_string())
}

/// The day (in the app's time zone) a moment falls on, read from its text
/// `YYYY-MM-DDTHH:MM:SS` as UTC: what decides the timeline's order is the
/// stored text, so the day is found the same way.
fn local_day(utc: &str, offset_min: i32) -> Option<String> {
    let num = |r: std::ops::Range<usize>| utc.get(r).and_then(|s| s.parse::<i64>().ok());
    let days = keelson_expr::time::days_from_civil(num(0..4)?, num(5..7)?, num(8..10)?);
    let secs = days * 86400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)? + i64::from(offset_min) * 60;
    let (y, m, d) = keelson_expr::time::civil_from_days(secs.div_euclid(86400));
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// The keyset (value, id) a source continues after: its records strictly
/// older than the cursor in the timeline's order, said in its own field.
fn source_after(cname: &str, date: bool, cur: &Cursor, offset_min: i32) -> (Value, String) {
    // on the cursor's own moment: this entity's records with a lower id, all
    // of an entity that sorts before it, none of one after it
    let tie = |v: String| match cname.cmp(cur.entity.as_str()) {
        std::cmp::Ordering::Equal => (json!(v), cur.id.clone()),
        std::cmp::Ordering::Less => (json!(v), LAST_ID.to_string()),
        std::cmp::Ordering::Greater => (json!(v), String::new()),
    };
    if !date {
        return tie(cur.at.clone());
    }
    // the day the cursor falls on: its 00:00 is the cursor's moment (a tie),
    // before it (that day and every earlier one) or, for a cursor whose stored
    // text sorts below it, after it (only earlier days)
    let Some(day) = local_day(&cur.at, offset_min) else { return tie(cur.at.clone()) };
    match moment(&day, true, offset_min).cmp(&cur.at) {
        std::cmp::Ordering::Equal => tie(day),
        std::cmp::Ordering::Less => (json!(day), LAST_ID.to_string()),
        std::cmp::Ordering::Greater => (json!(day), String::new()),
    }
}

/// One page of a timeline: each source reads up to `limit` items older than
/// the cursor by its link and `at`, the pages are merged newest first and the
/// first `limit` kept. The first page (no cursor) also gives `total`, one
/// count per source of the records with `at` set, and `left_out`, those
/// without it, from the same list call as the page; later pages have neither,
/// so paging a restricted role re-checks no counts.
fn timeline(db: &Connection, c: &Value, actor: &Actor, id: &str, sec: &Value, limit: usize, cursor: Option<Cursor>) -> Result<Value, ApiErr> {
    let offset_min = timezone_offset(c).unwrap_or(0);
    let all = sources(sec);
    let shown = visible_sources(c, actor, sec);
    let first = cursor.is_none();
    db.read_snapshot(|| {
        let mut merged: Vec<(String, String, String, Value)> = vec![];
        let (mut total, mut left_out, mut more) = (0usize, 0usize, false);
        let mut used = vec![];
        for src in shown.iter().map(|i| all[*i]) {
            let cname = src["entity"].as_str().unwrap_or("");
            let child = &c["entities"][cname];
            let at = src["at"].as_str().unwrap_or("");
            let date = typ(child, at) == "date";
            let seek = listing::Seek { after: cursor.as_ref().map(|cur| source_after(cname, date, cur, offset_min)), uncounted: !first };
            let (q, slow) = base_query(id, src, child);
            let rows: Vec<Value> = match &slow {
                None => {
                    let mut q = q;
                    let shows: BTreeSet<&str> = ["at", "title", "text", "direction"].iter().filter_map(|k| src[*k].as_str()).collect();
                    q.append_pair("sort", &format!("-{at}"));
                    q.append_pair("limit", &limit.to_string());
                    q.append_pair("fields", &shows.iter().copied().collect::<Vec<_>>().join(","));
                    let page = listing::list_with(db, c, actor, cname, child, &q.finish(), Some(&seek))?;
                    total += page["total"].as_u64().unwrap_or(0) as usize;
                    left_out += page["missing"].as_u64().unwrap_or(0) as usize;
                    more |= page.get("next_after").is_some();
                    page["items"].as_array().cloned().unwrap_or_default()
                }
                Some(x) => {
                    // `where` is worked out on each linked record: one read gives the page and both counts
                    let mut q = q;
                    let every = read_all(db, c, actor, cname, child, &q.finish())?;
                    let kept = every["items"].as_array().into_iter().flatten().filter(|r| passes(child, x, r));
                    let (mut dated, empty): (Vec<&Value>, Vec<&Value>) = kept.partition(|r| !r[at].is_null() && r[at].as_str() != Some(""));
                    if first {
                        total += dated.len();
                        left_out += empty.len();
                    }
                    // the keyset order and cut listing::Seek uses: (value as text, id), newest first
                    let key = |r: &Value| (text_of(&r[at]), r["id"].as_str().unwrap_or("").to_string());
                    dated.sort_by(|a, b| key(b).cmp(&key(a)));
                    if let Some((v, after)) = &seek.after {
                        let bound = (text_of(v), after.clone());
                        dated.retain(|r| key(r) < bound);
                    }
                    more |= dated.len() > limit;
                    dated.into_iter().take(limit).cloned().collect()
                }
            };
            for r in rows {
                let rid = r["id"].as_str().unwrap_or("").to_string();
                let mut item = json!({"entity": cname, "id": rid, "at": r[at]});
                for k in ["title", "text", "direction"] {
                    if let Some(f) = src[k].as_str() {
                        item[k] = r[f].clone();
                    }
                }
                merged.push((moment(&text_of(&r[at]), date, offset_min), cname.to_string(), rid, item));
            }
            used.push(cname);
        }
        merged.sort_by(|a, b| (&b.0, &b.1, &b.2).cmp(&(&a.0, &a.1, &a.2)));
        more |= merged.len() > limit;
        merged.truncate(limit);
        let next = more.then(|| merged.last().map(|(at, e, i, _)| Cursor::text(at, e, i))).flatten();
        let items: Vec<Value> = merged.into_iter().map(|(.., item)| item).collect();
        let mut out = json!({"sources": used, "items": items});
        if first {
            out["total"] = json!(total);
            out["left_out"] = json!(left_out);
        }
        if let Some(n) = next {
            out["next_cursor"] = json!(n);
        }
        Ok(out)
    })
    .map_err(dberr)?
}

/// A stored value as the list compares it: text as it is, anything else as JSON.
fn text_of(v: &Value) -> String {
    v.as_str().map(String::from).unwrap_or_else(|| v.to_string())
}

/// Change review: sections added, changed or removed, and what each role gets.
pub fn review(old: &Value, new: &Value, roles: &[String]) -> Vec<Value> {
    let mut lines = vec![];
    let line = |kind: &str, text: String| json!({"kind": kind, "text": text});
    let empty = Map::new();
    for (ename, edef) in new["entities"].as_object().unwrap_or(&empty) {
        let before = old["entities"][ename]["related"].as_object();
        for (name, sec) in sections(edef) {
            let was = before.and_then(|b| b.get(name));
            if was == Some(sec) {
                continue;
            }
            let (change, verb) = if was.is_some() { ("related_changed", "Change") } else { ("related_added", "Add") };
            lines.push(line(change, format!("{verb} related section {name} on {ename} ({})", what(sec))));
            for role in roles {
                let actor = Actor { via: crate::auth::Via::Screen, client: None, owner: None, name: format!("{role}-user"), roles: vec![role.clone()], scope: Scope::Use, all_data: false, key: false };
                let all = sources(sec);
                let shown = visible_sources(new, &actor, sec);
                let gets = if !visible(new, &actor, sec) {
                    "nothing (withheld)".to_string()
                } else if kind(sec) == "timeline" && shown.len() < all.len() {
                    let left: Vec<&str> = (0..all.len()).filter(|i| !shown.contains(i)).filter_map(|i| all[i]["entity"].as_str()).collect();
                    format!("the timeline without {}", left.join(", "))
                } else {
                    "the section".to_string()
                };
                lines.push(line("access_changed", format!("Role {role} gets {gets} for related section {name} on {ename}")));
            }
        }
        for name in before.into_iter().flatten().map(|(k, _)| k).filter(|k| edef["related"].get(*k).is_none()) {
            lines.push(line("related_removed", format!("Remove related section {name} from {ename}")));
        }
    }
    for (ename, odef) in old["entities"].as_object().unwrap_or(&empty) {
        if new["entities"].get(ename).is_none() {
            for (name, _) in sections(odef) {
                lines.push(line("related_removed", format!("Remove related section {name} from {ename}")));
            }
        }
    }
    lines
}

fn what(sec: &Value) -> String {
    if kind(sec) == "timeline" {
        return format!("timeline of {}", sources(sec).iter().map(|s| s["entity"].as_str().unwrap_or("?")).collect::<Vec<_>>().join(", "));
    }
    format!("{} by {}", sec["entity"].as_str().unwrap_or("?"), sec["via"].as_str().unwrap_or("?"))
}
