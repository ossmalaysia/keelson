//! List execution and the permanent in-memory reference implementation.
use crate::*;
use crate::db::Db;
use std::collections::BTreeSet;

/// Keyset paging, for a caller inside the engine (never a query word, so no
/// field name is taken): only records with a value in the sort field, in the
/// sort's order with ties broken by `id` in the same direction, and with
/// `after` only those strictly after that (value, id). The total counts every
/// record with a value, wherever the page starts; `next_after` is the last
/// item's (value, id) when more follow, and `missing` counts the records the
/// list would hold but for an empty sort field. A number field takes a number
/// value, any other field a text value. `uncounted` skips both counts (and
/// their full access re-check for a role with a row rule), for a page after
/// the first: the answer then has neither `total` nor `missing`.
#[derive(Clone, Debug, Default)]
pub struct Seek { pub after: Option<(Value, String)>, pub uncounted: bool }

pub struct ListQuery {
    pub filters: Vec<(String, String)>,
    pub needles: Vec<String>,
    pub sort: Option<(String, bool)>,
    pub limit: Option<usize>,
    pub offset: usize,
    pub fields: Option<BTreeSet<String>>,
    pub labels: bool,
    pub seek: Option<Seek>,
}

pub fn parse(contract: &Value, edef: &Value, actor: &Actor, query: &str) -> Result<ListQuery, ApiErr> {
    let (query, labels) = labels_flag(edef, query);
    let (query, fields) = fields_param(&query);
    let hide = access::hidden(contract, edef, actor);
    if let Some(k) = query.split('&').filter_map(|p| p.split('=').next()).map(pct).find(|k| hide.contains(filter_key(k).0)) {
        return Err((400, "unknown_filter", format!("cannot filter on `{}`: it is not a field", k), Some(k)));
    }
    query_page_at(edef, &query, vec![], timezone_offset(contract).unwrap_or(0), None)?;
    let mut out = ListQuery { filters: vec![], needles: vec![], sort: None, limit: None, offset: 0, fields: None, labels, seek: None };
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (pct(k), pct(v));
        match k.as_str() {
            "q" => { let n = v.trim().to_lowercase(); if !n.is_empty() { out.needles.push(n); } }
            "limit" => out.limit = Some(v.parse().unwrap()),
            "offset" => out.offset = v.parse().unwrap(),
            "sort" => { let f = v.strip_prefix('-').unwrap_or(&v); out.sort = (!hide.contains(f)).then(|| (f.into(), v.starts_with('-'))); }
            _ => { let v = prepare_filter(edef, &k, v, timezone_offset(contract).unwrap_or(0))?; out.filters.push((k, v)); }
        }
    }
    out.fields = check_fields(contract, edef, actor, fields)?;
    Ok(out)
}

/// The request with the entity's own starting order (`sort: -at` in the
/// contract) added when it names none and the person may see that field;
/// without one, the newest record made comes first (`-created_at`).
/// Every path below reads the order from the request, so it is put there.
fn with_starting_order(contract: &Value, actor: &Actor, edef: &Value, query: &str, seek: bool) -> String {
    let hide = access::hidden(contract, edef, actor);
    // a sort on a field the person may not see is dropped, so it counts as
    // none; keyset paging keeps it, to refuse a walk on a hidden field
    let asked = query.split('&').filter_map(|p| p.split_once('=').or(Some((p, "")))).any(|(k, v)| pct(k) == "sort" && (seek || { let v = pct(v); !hide.contains(v.strip_prefix('-').unwrap_or(&v)) }));
    let v = match edef.get("sort").and_then(|s| s.as_str()) {
        Some(v) if !hide.contains(v.strip_prefix('-').unwrap_or(v)) => v,
        _ => "-created_at",
    };
    if asked { query.to_string() } else if query.is_empty() { format!("sort={}", v) } else { format!("{}&sort={}", query, v) }
}

pub fn list(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str) -> Result<Value, ApiErr> {
    list_with(db, contract, actor, ent, edef, query, None)
}

/// The sort field and direction a keyset page walks, once the request is
/// known to allow one.
fn seek_parse(edef: &Value, q: &mut ListQuery, seek: Option<&Seek>) -> Result<(), ApiErr> {
    let Some(seek) = seek else { return Ok(()) };
    let bad = |m: &str| (400, "bad_request", m.to_string(), Some("sort".to_string()));
    let Some((f, _)) = &q.sort else { return Err(bad("keyset paging needs a sort on a field the caller may read")) };
    if q.offset != 0 { return Err(bad("keyset paging starts after a record, not at an offset")); }
    if let Some((v, _)) = &seek.after {
        let number = matches!(filter_type(edef, f), "number" | "money");
        if (number && !v.is_number()) || (!number && !v.is_string()) { return Err(bad("the keyset value does not fit the sort field")); }
    }
    q.seek = Some(seek.clone());
    Ok(())
}

/// `list`, with keyset paging when `seek` is given (see `Seek`).
pub fn list_with(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, seek: Option<&Seek>) -> Result<Value, ApiErr> {
    let query = &with_starting_order(contract, actor, edef, query, seek.is_some());
    #[cfg(feature = "test-hooks")]
    if STRATEGY.with(|s| s.get()) == Strategy::Reference { return reference_with(db, contract, actor, ent, edef, query, seek); }
    let mut q = parse(contract, edef, actor, query)?;
    seek_parse(edef, &mut q, seek)?;
    let mut wheres = vec![];
    let mut binds = vec![];
    let mut exact = q.needles.is_empty();
    let access = access::read_sql(db, contract, edef, actor);
    #[cfg(feature = "test-hooks")]
    let access = if STRATEGY.with(|s| s.get()) == Strategy::CorruptAccess && !matches!(access, access::AccessSql::All) { access::AccessSql::Pred("1 = 1".into(), vec![]) } else { access };
    let verify_total = matches!(access, access::AccessSql::Pred(..));
    match access {
        access::AccessSql::All => {},
        access::AccessSql::Pred(sql, params) => { wheres.push(format!("({sql})")); binds.extend(params); },
        access::AccessSql::Untranslatable => exact = false,
    }
    for (f, v) in &q.filters {
        if let Some(sql) = filter_sql(db, edef, f, v, &mut binds) { wheres.push(sql); } else { exact = false; }
    }
    let hide = access::hidden(contract, edef, actor);
    exact &= !needs_computed_for(edef, &fields_param(&labels_flag(edef, query).0).0, &hide);
    let sort_kind = q.sort.as_ref().and_then(|(f, _)| crate::db::sortable_fields(edef).into_iter().find(|(n, _)| n == f).map(|(_, k)| k));
    if let Some((f, _)) = &q.sort { exact &= matches!(f.as_str(), "id" | "created_at" | "updated_at" | "version") || sort_kind.is_some(); }
    // keyset pages in SQL only on an indexed sort field; otherwise the rows are paged here
    exact &= q.seek.is_none() || sort_kind.is_some();
    let visible_computed = edef.get("computed").and_then(Value::as_object).is_some_and(|c| c.keys().any(|k| !hide.contains(k)));
    if !visible_computed {
        for n in &q.needles {
            if let Some(pattern) = search_pattern(n) {
                let mark = bind(&mut binds, &pattern);
                let op = if db.is_postgres() { "ILIKE" } else { "LIKE" };
                wheres.push(format!("({})", ["data", "id", "created_at", "updated_at"].iter().map(|c| format!("{c} {op} {mark} ESCAPE '\\'")).collect::<Vec<_>>().join(" OR ")));
            }
        }
    }
    let predicate = if wheres.is_empty() { "1 = 1".into() } else { wheres.join(" AND ") };
    // On Postgres, do not run lists in a caller's open write transaction:
    // a SQL error aborts it and the reference fallback would fail too.
    if exact {
        match db.read_snapshot(|| exact_page(db, contract, actor, ent, edef, query, &q, &predicate, &binds, sort_kind, verify_total)) {
            Ok(Ok(Some(out))) => { return Ok(out); }
            Ok(Ok(None)) => {},
            _ => {
                // Do not include the database error: it can contain stored data.
                eprintln!("keelson: exact list query failed; using reference");
                note_path(2);
                return reference_with(db, contract, actor, ent, edef, query, seek);
            }
        }
    }
    let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {predicate} ORDER BY {}", db.order_tail());
    match db.read_snapshot(|| {
        let items = read_rows(db, &sql, binds)?;
        note_path(1);
        render(db, contract, actor, ent, edef, query, &q, items, None)
    }) {
        Ok(Ok(out)) => Ok(out),
        _ => {
            eprintln!("keelson: narrowed list query failed; using reference");
            note_path(2);
            reference_with(db, contract, actor, ent, edef, query, seek)
        }
    }
}

pub fn reference(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str) -> Result<Value, ApiErr> {
    reference_with(db, contract, actor, ent, edef, query, None)
}

/// The reference implementation, with keyset paging when `seek` is given.
pub fn reference_with(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, seek: Option<&Seek>) -> Result<Value, ApiErr> {
    let query = &with_starting_order(contract, actor, edef, query, seek.is_some());
    let mut parsed = parse(contract, edef, actor, query)?;
    seek_parse(edef, &mut parsed, seek)?;
    let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" ORDER BY {}", db.order_tail());
    db.read_snapshot(|| {
        let items = read_rows(db, &sql, vec![])?;
        render(db, contract, actor, ent, edef, query, &parsed, items, None)
    }).map_err(dberr)?
}

fn read_rows(db: &Db, sql: &str, binds: Vec<crate::db::Param>) -> Result<Vec<Value>, ApiErr> {
    Ok(db.prepare(sql).map_err(dberr)?.query_map(binds, |r| Ok(record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))).map_err(dberr)?.flatten().collect())
}

#[allow(clippy::too_many_arguments)]
fn render(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, parsed: &ListQuery, items: Vec<Value>, exact: Option<(usize, Option<usize>, usize)>) -> Result<Value, ApiErr> {
    let hide = access::hidden(contract, edef, actor);
    let (query, want_labels) = labels_flag(edef, query);
    let (query, _) = fields_param(&query);
    let query = query.as_str();
    // Computed values and rollups are worked out only for the page
    // returned, unless the list is searched, sorted or filtered on
    // something that needs them first. Hidden fields are removed
    // before any search or sort either way.
    let (only, reads_links) = closure_for(edef, parsed);
    let computed = keelson_engine::Computed::compile_only(edef, &only);
    let all_first = exact.is_none() && needs_computed_for(edef, query, &hide);
    // One loader for the returned page: shared links are read once.
    let loader = lookups::Loader::new(db, contract);
    // Exact execution has only the page. The reference re-reads raw page
    // inputs after paging, rather than retaining every full record twice.
    let raw_page = (exact.is_some() && (!only.is_empty() || reads_links)).then(|| items.clone());
    if let Some(raw) = &raw_page { for r in raw { loader.know_stored(ent, r); } }
    let prefetch = |items: &mut Vec<Value>| -> Result<(), ApiErr> {
        let ids: Vec<String> = items.iter().filter_map(|r| r.get("id").and_then(Value::as_str).map(String::from)).collect();
        let raw: Vec<Value> = if exact.is_none() && (!only.is_empty() || reads_links) {
            let mut raw = Vec::with_capacity(ids.len());
            // Bound parameters; one read for normal pages, below SQLite's limit.
            for chunk in ids.chunks(500) {
                let mut binds = vec![];
                let marks = chunk.iter().map(|id| bind(&mut binds, id)).collect::<Vec<_>>().join(",");
                raw.extend(read_rows(db, &format!(r#"SELECT id, version, created_at, updated_at, data FROM "{ent}" WHERE id IN ({marks})"#), binds)?);
            }
            // The snapshot keeps rows stable. Defensively omit missing raw
            // inputs rather than returning half-rendered computed records.
            let found: BTreeSet<_> = raw.iter().filter_map(|r| r["id"].as_str()).collect();
            items.retain(|r| r["id"].as_str().is_some_and(|id| found.contains(id)));
            raw
        } else { raw_page.as_deref().unwrap_or(items).to_vec() };
        if exact.is_none() && !only.is_empty() { for r in &raw { loader.know_stored(ent, r); } }
        loader.prefetch_rollups(ent, edef, &ids, Some(&only), 0);
        if reads_links { loader.prefetch_links(ent, edef, &raw); }
        Ok(())
    };
    let finish = |loader: &lookups::Loader, rec: Value| -> Value {
        let mut rec = rec;
        let id = rec.get("id").and_then(|i| i.as_str()).map(|s| s.to_string());
        rollups_at(loader, ent, edef, id.as_deref(), &mut rec, 0, 0, Some(&only));
        if reads_links { loader.attach(ent, edef, &mut rec, 0); }
        computed.apply(edef, &mut rec);
        let mut r = visible(edef, rec);
        access::strip(&mut r, &hide);
        r
    };
    // what access rules read through links is read for all rows at once
    // Exact pages were already checked inside their snapshot. Narrowed
    // rows always pass the full batched access check here.
    let items = if exact.is_some() { items } else { access::readable(&access::Links::new(db, contract), edef, actor, items) };
    let items: Vec<Value> = if all_first {
        // Bound raw/computed caches even when search or sort needs every
        // record. Batching preserves shared-link/rollup reads within a chunk.
        let mut input = items.into_iter();
        let mut output = Vec::new();
        let batch_size = 100;
        loop {
            let batch: Vec<_> = input.by_ref().take(batch_size).collect();
            if batch.is_empty() { break; }
            let batch_loader = lookups::Loader::new(db, contract);
            let ids: Vec<String> = batch.iter().filter_map(|r| r["id"].as_str().map(String::from)).collect();
            for r in &batch { batch_loader.know_stored(ent, r); }
            batch_loader.prefetch_rollups(ent, edef, &ids, Some(&only), 0);
            if reads_links { batch_loader.prefetch_links(ent, edef, &batch); }
            output.extend(batch.into_iter().map(|r| finish(&batch_loader, r)));
        }
        output
    } else {
        items.into_iter().map(|r| {
            let mut v = visible(edef, r);
            access::strip(&mut v, &hide);
            v
        }).collect()
    };
    // A link sorts by the name of the record it points at, as this person
    // may see it (a name they may not read counts as none and goes last),
    // never by its id. Keyset paging keeps the id order.
    let by_name = match (&exact, &parsed.sort, &parsed.seek) {
        (None, Some((f, desc)), None) if edef["fields"][f.as_str()]["type"] == "ref" => Some((f.clone(), *desc)),
        _ => None,
    };
    let unsorted;
    let (items, query) = match by_name {
        Some((f, desc)) => {
            let mut items = items;
            let target = edef["fields"][f.as_str()]["entity"].as_str().unwrap_or("").to_string();
            let names = labels::for_items(db, contract, actor, ent, edef, &items, Some(&BTreeSet::from([f.clone()])));
            let name_of = |r: &Value| r.get(f.as_str()).and_then(Value::as_str).and_then(|id| names[target.as_str()][id].as_str()).map(str::to_lowercase);
            items.sort_by_cached_key(|r| name_of(r));
            // records with no name go last either way
            let (mut named, none): (Vec<Value>, Vec<Value>) = items.into_iter().partition(|r| name_of(r).is_some());
            if desc { named.reverse(); }
            named.extend(none);
            unsorted = query.split('&').filter(|p| pct(p.split('=').next().unwrap_or("")) != "sort").collect::<Vec<_>>().join("&");
            (named, unsorted.as_str())
        }
        None => (items, query),
    };
    let (mut items, next_offset, total, missing) = match exact { Some((total, next, missing)) => (items, next, total, missing), None => query_page_at(edef, query, items, timezone_offset(contract).unwrap_or(0), parsed.seek.as_ref())? };
    if !all_first { prefetch(&mut items)?; }
    let items: Vec<Value> = if all_first { items } else { items.into_iter().map(|r| finish(&loader, r)).collect() };
    #[cfg(feature = "test-hooks")]
    LAST_CACHE.with(|n| n.set(loader.stored_len()));
    let mut out = json!({ "items": items, "total": total });
    match (&parsed.seek, &parsed.sort, next_offset) {
        // keyset: where the next page starts, before any `fields` leave the sort field out
        (Some(_), Some((f, _)), Some(_)) => if let Some(last) = out["items"].as_array().and_then(|a| a.last()) { out["next_after"] = json!([last[f.as_str()], last["id"]]); },
        (Some(_), _, _) => {}
        (None, _, Some(n)) => out["next_offset"] = json!(n),
        (None, _, None) => {}
    }
    match &parsed.seek {
        Some(s) if s.uncounted => { out.as_object_mut().unwrap().remove("total"); }
        Some(_) => out["missing"] = json!(missing),
        None => {}
    }
    if want_labels {
        out["_labels"] = labels::for_items(db, contract, actor, ent, edef, out["items"].as_array().map(|a| a.as_slice()).unwrap_or(&[]), parsed.fields.as_ref());
    }
    for r in out["items"].as_array_mut().unwrap() { project(r, parsed.fields.as_ref()); }
    Ok(out)
}

pub fn get_one_shown(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, rec: Value, query: &str) -> Result<Value, ApiErr> {
    let (_, names) = fields_param(query);
    let fields = check_fields(contract, edef, actor, names)?;
    let labels = labels_flag(edef, query).1;
    let q = ListQuery { filters: vec![], needles: vec![], sort: None, limit: None, offset: 0, fields, labels, seek: None };
    let (only, reads_links) = closure_for(edef, &q);
    let loader = lookups::Loader::new(db, contract);
    let mut r = rec;
    let id = r.get("id").and_then(Value::as_str).map(String::from);
    rollups_at(&loader, ent, edef, id.as_deref(), &mut r, 0, 0, Some(&only));
    if reads_links { loader.attach(ent, edef, &mut r, 0); }
    keelson_engine::Computed::compile_only(edef, &only).apply(edef, &mut r);
    let mut r = visible(edef, r);
    access::strip(&mut r, &access::hidden(contract, edef, actor));
    let names = labels.then(|| labels::for_items(db, contract, actor, ent, edef, std::slice::from_ref(&r), q.fields.as_ref()));
    project(&mut r, q.fields.as_ref());
    if let Some(names) = names { r["_labels"] = names; }
    Ok(r)
}

pub fn fields_param(query: &str) -> (String, Option<Vec<String>>) {
    let mut fields = None;
    let mut rest = vec![];
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if pct(k) == "fields" {
            let names = fields.get_or_insert_with(Vec::new);
            names.extend(pct(v).split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from));
        } else { rest.push(pair); }
    }
    (rest.join("&"), fields)
}

pub fn check_fields(contract: &Value, edef: &Value, actor: &Actor, fields: Option<Vec<String>>) -> Result<Option<BTreeSet<String>>, ApiErr> {
    let Some(fields) = fields else { return Ok(None) };
    if fields.is_empty() { return Err((400, "bad_request", "fields must name at least one field".into(), Some("fields".into()))); }
    let hide = access::hidden(contract, edef, actor);
    for f in &fields {
        if !declared(edef, f) || hide.contains(f) {
            return Err((400, "unknown_field", format!("cannot return `{f}`: it is not a field"), Some("fields".into())));
        }
    }
    Ok(Some(fields.into_iter().collect()))
}

pub fn project(rec: &mut Value, fields: Option<&BTreeSet<String>>) {
    if let (Some(fields), Some(o)) = (fields, rec.as_object_mut()) {
        o.retain(|k, _| matches!(k.as_str(), "id" | "version" | "created_at" | "updated_at") || fields.contains(k));
    }
}

pub fn computed_closure(edef: &Value, seeds: &BTreeSet<String>) -> (BTreeSet<String>, bool) {
    let is_computed = |n: &str| edef.get("computed").and_then(|c| c.get(n)).is_some();
    let mut only: BTreeSet<String> = seeds.iter().filter(|n| is_computed(n)).cloned().collect();
    let mut links = false;
    loop {
        let before = only.len();
        for n in only.clone() {
            if let Some(src) = edef["computed"][&n]["expr"].as_str() {
                if let Ok(ast) = keelson_expr::parse(src) {
                    for p in keelson_expr::paths(&ast) {
                        if let Some(first) = p.first() {
                            if is_computed(first) { only.insert(first.clone()); }
                            links |= p.len() > 1 && lookups::ref_target(edef, first).is_some();
                        }
                    }
                }
            }
        }
        if only.len() == before { break; }
    }
    (only, links)
}

fn closure_for(edef: &Value, q: &ListQuery) -> (BTreeSet<String>, bool) {
    let mut seeds = q.fields.clone().unwrap_or_else(|| edef.get("computed").and_then(Value::as_object).into_iter().flat_map(|c| c.keys().cloned()).collect());
    if !q.needles.is_empty() { seeds.extend(edef.get("computed").and_then(Value::as_object).into_iter().flat_map(|c| c.keys().cloned())); }
    seeds.extend(q.filters.iter().map(|(k, _)| filter_key(k).0.to_string()));
    if let Some((f, _)) = &q.sort { seeds.insert(f.clone()); }
    if q.labels { if let Some(t) = labels::template(edef) { seeds.extend(labels::fields_of(&t)); } }
    computed_closure(edef, &seeds)
}


pub fn needs_computed_for(edef: &Value, query: &str, hide: &BTreeSet<String>) -> bool {
    let mut def = edef.clone();
    if let Some(c) = def.get_mut("computed").and_then(Value::as_object_mut) { c.retain(|k, _| !hide.contains(k)); }
    needs_computed(&def, query)
}

/// Split the operator from an own-field name (never a linked field path).
pub fn filter_key(key: &str) -> (&str, &str) {
    key.split_once('.').unwrap_or((key, "eq"))
}

fn filter_type<'a>(edef: &'a Value, field: &str) -> &'a str {
    if matches!(field, "created_at" | "updated_at") { return "stamp"; }
    if field == "id" { return "id"; }
    edef["fields"].get(field).or_else(|| edef["computed"].get(field))
        .and_then(|f| f["type"].as_str()).unwrap_or("")
}

pub(crate) fn prepare_filter(edef: &Value, key: &str, v: String, offset: i32) -> Result<String, ApiErr> {
    let (field, op) = filter_key(key);
    if !declared(edef, field) || (key.contains('.') && !matches!(op, "from" | "to" | "in")) {
        return Err((400, "unknown_filter", format!("cannot filter on `{key}`: it is not a field"), Some(key.into())));
    }
    let bad = |msg: String| (400, "bad_filter", msg, Some(key.into()));
    let ty = filter_type(edef, field);
    if op == "eq" {
        if is_file_field(edef, field) {
            return Err((400, "unknown_filter", format!("cannot filter on `{key}`: it is a file field"), Some(key.into())));
        }
        return Ok(if ty == "datetime" { keelson_expr::normalize_datetime(&v).unwrap_or(v) } else { v });
    }
    if op == "in" {
        if !matches!(ty, "text" | "enum" | "ref" | "user" | "email" | "id") {
            return Err(bad("`in` works on text, enums, refs, users and email".into()));
        }
        if v.split(',').count() > 50 || v.split(',').any(|s| s.trim().is_empty()) {
            return Err(bad("`in` needs 1 to 50 non-empty values".into()));
        }
        return Ok(v);
    }
    if !matches!(ty, "date" | "datetime" | "stamp" | "number" | "money") {
        return Err(bad(format!("`{op}` works on dates, times and numbers")));
    }
    let normalized = match ty {
        "number" | "money" => v.parse::<f64>().ok().filter(|n| n.is_finite()).map(|_| v.clone()),
        "date" => (v.len() == 10 && keelson_expr::normalize_datetime(&format!("{v}T00:00:00Z")).is_some()).then(|| v.clone()),
        "datetime" | "stamp" if v.len() == 10 => {
            let time = if op == "from" { "00:00:00" } else { "23:59:59" };
            let sign = if offset < 0 { "-" } else { "+" };
            keelson_expr::normalize_datetime(&format!("{v}T{time}{sign}{:02}:{:02}", offset.abs() / 60, offset.abs() % 60))
        }
        _ => keelson_expr::normalize_datetime(&v),
    };
    // `created_at`/`updated_at` keep milliseconds (`...T16:00:00.123Z`), and
    // text order puts `.` before `Z`: write the bound with them too.
    let normalized = if ty == "stamp" {
        normalized.map(|n| n.trim_end_matches('Z').to_string() + if op == "from" { ".000Z" } else { ".999Z" })
    } else { normalized };
    normalized.ok_or_else(|| bad(format!("invalid {ty} value for `{key}`")))
}

pub(crate) fn matches_filter(edef: &Value, key: &str, v: &str, r: &Value) -> bool {
    let (field, op) = filter_key(key);
    let value = r.get(field).unwrap_or(&Value::Null);
    match op {
        "in" => value.as_str().is_some_and(|s| v.split(',').any(|x| x == s)),
        "from" | "to" => {
            let ord = if matches!(filter_type(edef, field), "number" | "money") {
                value.as_f64().and_then(|n| n.partial_cmp(&v.parse::<f64>().unwrap()))
            } else { value.as_str().map(|s| s.cmp(v)) };
            ord.is_some_and(|o| if op == "from" { !o.is_lt() } else { !o.is_gt() })
        }
        _ => match value {
            Value::String(s) => s == v,
            Value::Null => v.is_empty(),
            #[allow(clippy::cmp_owned)] // Compare with the JSON spelling of mixed stored kinds.
            other => other.to_string() == v,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum FilterClass { Plain, Bool, Empty, Rust }
pub fn classify_filter(v: &str) -> FilterClass {
    if v.is_empty() { FilterClass::Empty }
    else if matches!(v, "true" | "false") { FilterClass::Bool }
    else { match serde_json::from_str::<Value>(v) { Err(_) | Ok(Value::String(_)) | Ok(Value::Null) => FilterClass::Plain, _ => FilterClass::Rust } }
}

fn bind(binds: &mut Vec<crate::db::Param>, v: &str) -> String {
    binds.push(crate::db::Param::Text(v.into())); format!("?{}", binds.len())
}

fn filter_sql(db: &Db, edef: &Value, f: &str, v: &str, binds: &mut Vec<crate::db::Param>) -> Option<String> {
    let (f, op) = filter_key(f);
    if op != "eq" {
        if edef["computed"].get(f).is_some() { return None; }
        let ty = filter_type(edef, f);
        let e = db.data_field(f);
        let kind = db.data_kind(f);
        if op == "in" {
            let marks = v.split(',').map(|v| bind(binds, v)).collect::<Vec<_>>().join(",");
            if f == "id" { return Some(format!("\"id\" IN ({marks})")); }
            let text = if db.is_postgres() { "string" } else { "text" };
            return Some(format!("({kind} = '{text}' AND {e} IN ({marks}))"));
        }
        let cmp = if op == "from" { ">=" } else { "<=" };
        let mark = bind(binds, v);
        if ty == "stamp" { return Some(format!("\"{f}\" {cmp} {mark}")); }
        if matches!(ty, "number" | "money") {
            let e = db.sort_key(f, crate::db::SortKind::Number);
            let cast = if db.is_postgres() { "DOUBLE PRECISION" } else { "REAL" };
            return Some(format!("{e} {cmp} CAST({mark} AS {cast})"));
        }
        let text = if db.is_postgres() { "string" } else { "text" };
        return Some(format!("({kind} = '{text}' AND {e} {cmp} {mark})"));
    }
    if matches!(f, "id" | "created_at" | "updated_at") { return Some(format!("\"{f}\" = {}", bind(binds, v))); }
    if f == "version" { return Some(format!("CAST(version AS TEXT) = {}", bind(binds, v))); }
    if edef.get("computed").and_then(|c| c.get(f)).is_some() { return None; }
    let e = db.data_field(f);
    Some(match classify_filter(v) {
        FilterClass::Empty => format!("({e} IS NULL OR {e} = '')"),
        FilterClass::Plain => format!("{e} = {}", bind(binds, v)),
        FilterClass::Bool if db.is_postgres() => format!("{e} = {}", bind(binds, v)),
        FilterClass::Bool => format!("({e} = {} OR {} = {})", bind(binds, v), db.data_kind(f), bind(binds, v)),
        FilterClass::Rust => return None,
    })
}

#[allow(clippy::too_many_arguments)]
fn exact_page(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, q: &ListQuery, predicate: &str, binds: &[crate::db::Param], kind: Option<crate::db::SortKind>, verify_total: bool) -> Result<Option<Value>, ApiErr> {
    #[cfg(feature = "test-hooks")]
    if STRATEGY.with(|s| s.get()) == Strategy::SqlError {
        db.execute_batch("SELECT keelson_missing_list_function()").map_err(dberr)?;
    }
    if let (Some((f, _)), Some(k)) = (&q.sort, kind) {
        use crate::db::OptionalExtension;
        if db.query_row(&format!("SELECT 1 FROM \"{ent}\" WHERE {} = 1 LIMIT 1", db.offkind(f, k)), [], |r| r.get::<_, i64>(0)).optional().map_err(dberr)?.is_some() { return Ok(None); }
    }
    let mut base = format!("created_at IS NOT NULL AND updated_at IS NOT NULL AND ({predicate})");
    // keyset: only records with a value in the (indexed) sort field; `empty` is the rest
    let mut empty = None;
    let seek_key = match (&q.seek, &q.sort, kind) {
        (Some(_), Some((f, _)), Some(k)) => {
            let key = db.sort_key(f, k);
            let text = matches!(k, crate::db::SortKind::Text);
            empty = Some(format!("{base} AND ({key} IS NULL{})", if text { format!(" OR {key} = ''") } else { String::new() }));
            base.push_str(&if text { format!(" AND {key} IS NOT NULL AND {key} <> ''") } else { format!(" AND {key} IS NOT NULL") });
            Some((key, k))
        }
        _ => None,
    };
    let count_in = |cond: &str| -> Result<usize, ApiErr> { db.query_row(&format!("SELECT COUNT(*) FROM \"{ent}\" WHERE {cond}"), binds.to_vec(), |r| r.get::<_, i64>(0)).map(|n| n as usize).map_err(dberr) };
    let count = |extra: &str| -> Result<usize, ApiErr> { count_in(&format!("{base} {extra}")) };
    let uncounted = q.seek.as_ref().is_some_and(|s| s.uncounted);
    let total = if uncounted { 0 } else { count("")? };
    let missing = match &empty { Some(cond) if !uncounted => count_in(cond)?, _ => 0 };
    if verify_total && !uncounted {
        // S6: SQL is an optimization, never the authority for visibility.
        // The reference count also detects under-inclusive translations.
        let count_query = format!("{query}&limit=0&offset=0");
        let checked = reference_with(db, contract, actor, ent, edef, &count_query, q.seek.as_ref())?;
        if checked["total"].as_u64() != Some(total as u64) || (q.seek.is_some() && checked["missing"].as_u64() != Some(missing as u64)) {
            eprintln!("keelson: list access count disagreed; using reference");
            note_disagreement();
            note_path(2);
            return reference_with(db, contract, actor, ent, edef, query, q.seek.as_ref()).map(Some);
        }
    }
    let fetch = |extra: &str, order: &str, limit: Option<usize>, offset: usize| -> Result<Vec<Value>, ApiErr> {
        let mut params = binds.to_vec();
        let mut sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {base} {extra} ORDER BY {order}");
        if let Some(n) = limit {
            params.push(crate::db::Param::Int(n.min(i64::MAX as usize) as i64));
            sql.push_str(&format!(" LIMIT ?{}", params.len()));
        } else if !db.is_postgres() { sql.push_str(" LIMIT -1"); }
        params.push(crate::db::Param::Int(offset.min(i64::MAX as usize) as i64));
        sql.push_str(&format!(" OFFSET ?{}", params.len()));
        read_rows(db, &sql, params)
    };
    let mut more = false;
    let items = if let (Some((key, k)), Some((_, desc)), Some(seek)) = (&seek_key, &q.sort, &q.seek) {
        // keyset: (value, id) in the sort's direction; one row past the page says whether more follow
        let (direction, op) = if *desc { ("DESC", "<") } else { ("ASC", ">") };
        let id = if db.is_postgres() { "\"id\" COLLATE \"C\"" } else { "\"id\"" };
        let mut params = binds.to_vec();
        let mut sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {base}");
        if let Some((v, after)) = &seek.after {
            let text = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
            let mark = bind(&mut params, &text);
            let mark = if matches!(k, crate::db::SortKind::Number) { format!("CAST({mark} AS {})", if db.is_postgres() { "DOUBLE PRECISION" } else { "REAL" }) } else { mark };
            let after = bind(&mut params, after);
            sql.push_str(&format!(" AND ({key} {op} {mark} OR ({key} = {mark} AND {id} {op} {after}))"));
        }
        sql.push_str(&format!(" ORDER BY {key} {direction}, {id} {direction}"));
        if let Some(n) = q.limit {
            params.push(crate::db::Param::Int(n.saturating_add(1).min(i64::MAX as usize) as i64));
            sql.push_str(&format!(" LIMIT ?{}", params.len()));
        }
        let mut rows = read_rows(db, &sql, params)?;
        if let Some(n) = q.limit { more = rows.len() > n; rows.truncate(n); }
        rows
    } else if let Some((f, desc)) = &q.sort {
        let direction = if *desc { "DESC" } else { "ASC" };
        if let Some(k) = kind {
            let key = db.sort_key(f, k);
            let mut rows = fetch(&format!("AND {key} IS NOT NULL"), &format!("{key} {direction}, {}", db.order_tail()), q.limit, q.offset)?;
            if q.limit.is_none_or(|n| rows.len() < n) {
                let nn = if !rows.is_empty() { q.offset.saturating_add(rows.len()) } else { total - count(&format!("AND {key} IS NULL"))? };
                let rest = fetch(&format!("AND {key} IS NULL"), db.order_tail(), q.limit.map(|n| n - rows.len()), q.offset.saturating_sub(nn))?;
                rows.extend(rest);
            }
            rows
        } else {
            // The reference compares JSON numbers as f64, including version.
            // Large imported integers can tie after rounding to f64.
            let key = if f == "version" {
                if db.is_postgres() { "version::float8".into() } else { "CAST(version AS REAL)".into() }
            } else if db.is_postgres() { format!("\"{f}\" COLLATE \"C\"") } else { format!("\"{f}\"") };
            fetch("", &format!("{key} {direction}, {}", db.order_tail()), q.limit, q.offset)?
        }
    } else { fetch("", db.order_tail(), q.limit, q.offset)? };
    let readable = access::readable(&access::Links::new(db, contract), edef, actor, items.clone());
    if readable.len() != items.len() {
        eprintln!("keelson: list of {ent}: SQL and access rules disagreed; answered from the full check");
        note_disagreement();
        note_path(2);
        return reference(db, contract, actor, ent, edef, query).map(Some);
    }
    note_path(0);
    let next = q.offset.saturating_add(items.len());
    let next = if q.seek.is_some() { more.then_some(next) } else { (q.limit.is_some() && next < total).then_some(next) };
    render(db, contract, actor, ent, edef, query, q, items, Some((total, next, missing))).map(Some)
}


#[cfg(feature = "test-hooks")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Strategy { Auto, Reference, CorruptAccess, SqlError }
#[cfg(feature = "test-hooks")]
thread_local! { static STRATEGY: std::cell::Cell<Strategy> = const { std::cell::Cell::new(Strategy::Auto) }; }
#[cfg(feature = "test-hooks")]
pub fn set_strategy(s: Strategy) { STRATEGY.with(|v| v.set(s)); }


pub fn search_pattern(needle: &str) -> Option<String> {
    if needle.is_empty() || needle.chars().any(|c| !(' '..='~').contains(&c) || c == '"' || c == '\\') { return None; }
    let mut out = String::from("%");
    for c in needle.chars() {
        match c { '%' | '_' => { out.push('\\'); out.push(c); }, 'k' | 'i' => out.push('_'), _ => out.push(c) }
    }
    out.push('%'); Some(out)
}

#[cfg(feature = "test-hooks")]
thread_local! {
    static PATHS: std::cell::Cell<[usize; 3]> = const { std::cell::Cell::new([0; 3]) };
    static LAST_CACHE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
fn note_path(path: usize) {
    #[cfg(feature = "test-hooks")]
    PATHS.with(|n| { let mut v = n.get(); v[path] += 1; n.set(v); });
    #[cfg(not(feature = "test-hooks"))]
    let _ = path;
}
#[cfg(feature = "test-hooks")]
pub fn path_counts() -> [usize; 3] { PATHS.with(|n| n.replace([0; 3])) }
#[cfg(feature = "test-hooks")]
pub fn last_loader_cache_size() -> usize { LAST_CACHE.with(|n| n.get()) }

fn note_disagreement() {
    #[cfg(feature = "test-hooks")]
    DISAGREEMENTS.with(|n| n.set(n.get() + 1));
}
#[cfg(feature = "test-hooks")]
thread_local! { static DISAGREEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(feature = "test-hooks")]
pub fn disagreement_fallbacks() -> usize { DISAGREEMENTS.with(|n| n.replace(0)) }
