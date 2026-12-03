//! List execution and the permanent in-memory reference implementation.
use crate::*;
use crate::db::Db;
use std::collections::BTreeSet;

pub struct ListQuery {
    pub filters: Vec<(String, String)>,
    pub needles: Vec<String>,
    pub sort: Option<(String, bool)>,
    pub limit: Option<usize>,
    pub offset: usize,
    pub fields: Option<BTreeSet<String>>,
    pub labels: bool,
}

pub fn parse(contract: &Value, edef: &Value, actor: &Actor, query: &str) -> Result<ListQuery, ApiErr> {
    let (query, labels) = labels_flag(edef, query);
    let (query, fields) = fields_param(&query);
    let hide = access::hidden(contract, edef, actor);
    if let Some(k) = query.split('&').filter_map(|p| p.split('=').next()).map(pct).find(|k| hide.contains(k)) {
        return Err((400, "unknown_filter", format!("cannot filter on `{}`: it is not a field", k), Some(k)));
    }
    query_page(edef, &query, vec![])?;
    let mut out = ListQuery { filters: vec![], needles: vec![], sort: None, limit: None, offset: 0, fields: None, labels };
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (pct(k), pct(v));
        match k.as_str() {
            "q" => { let n = v.trim().to_lowercase(); if !n.is_empty() { out.needles.push(n); } }
            "limit" => out.limit = Some(v.parse().unwrap()),
            "offset" => out.offset = v.parse().unwrap(),
            "sort" => { let f = v.strip_prefix('-').unwrap_or(&v); out.sort = (!hide.contains(f)).then(|| (f.into(), v.starts_with('-'))); }
            _ => { let v = filter_value(edef, &k, v); out.filters.push((k, v)); }
        }
    }
    out.fields = check_fields(contract, edef, actor, fields)?;
    Ok(out)
}

pub fn list(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str) -> Result<Value, ApiErr> {
    #[cfg(feature = "test-hooks")]
    if STRATEGY.with(|s| s.get()) == Strategy::Reference { return reference(db, contract, actor, ent, edef, query); }
    let q = parse(contract, edef, actor, query)?;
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
                return reference(db, contract, actor, ent, edef, query);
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
            reference(db, contract, actor, ent, edef, query)
        }
    }
}

pub fn reference(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str) -> Result<Value, ApiErr> {
    let parsed = parse(contract, edef, actor, query)?;
    let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" ORDER BY {}", db.order_tail());
    db.read_snapshot(|| {
        let items = read_rows(db, &sql, vec![])?;
        render(db, contract, actor, ent, edef, query, &parsed, items, None)
    }).map_err(dberr)?
}

fn read_rows(db: &Db, sql: &str, binds: Vec<crate::db::Param>) -> Result<Vec<Value>, ApiErr> {
    Ok(db.prepare(sql).map_err(dberr)?.query_map(binds, |r| Ok(record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))).map_err(dberr)?.flatten().collect())
}

fn render(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, parsed: &ListQuery, items: Vec<Value>, exact: Option<(usize, Option<usize>)>) -> Result<Value, ApiErr> {
    let hide = access::hidden(contract, edef, actor);
    let (query, want_labels) = labels_flag(edef, query);
    let (query, _) = fields_param(&query);
    let query = query.as_str();
    // Computed values and rollups are worked out only for the page
    // returned, unless the list is searched, sorted or filtered on
    // something that needs them first. Hidden fields are removed
    // before any search or sort either way.
    let (only, reads_links) = closure_for(edef, &parsed);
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
    let (mut items, next_offset, total) = match exact { Some((total, next)) => (items, next, total), None => query_page(edef, query, items)? };
    if !all_first { prefetch(&mut items)?; }
    let items: Vec<Value> = if all_first { items } else { items.into_iter().map(|r| finish(&loader, r)).collect() };
    #[cfg(feature = "test-hooks")]
    LAST_CACHE.with(|n| n.set(loader.stored_len()));
    let mut out = json!({ "items": items, "total": total });
    if let Some(n) = next_offset {
        out["next_offset"] = json!(n);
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
    let q = ListQuery { filters: vec![], needles: vec![], sort: None, limit: None, offset: 0, fields, labels };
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
    seeds.extend(q.filters.iter().map(|(k, _)| k.clone()));
    if let Some((f, _)) = &q.sort { seeds.insert(f.clone()); }
    if q.labels { if let Some(t) = labels::template(edef) { seeds.extend(labels::fields_of(&t)); } }
    computed_closure(edef, &seeds)
}


pub fn needs_computed_for(edef: &Value, query: &str, hide: &BTreeSet<String>) -> bool {
    let mut def = edef.clone();
    if let Some(c) = def.get_mut("computed").and_then(Value::as_object_mut) { c.retain(|k, _| !hide.contains(k)); }
    needs_computed(&def, query)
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

fn exact_page(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, q: &ListQuery, predicate: &str, binds: &[crate::db::Param], kind: Option<crate::db::SortKind>, verify_total: bool) -> Result<Option<Value>, ApiErr> {
    #[cfg(feature = "test-hooks")]
    if STRATEGY.with(|s| s.get()) == Strategy::SqlError {
        db.execute_batch("SELECT keelson_missing_list_function()").map_err(dberr)?;
    }
    if let (Some((f, _)), Some(k)) = (&q.sort, kind) {
        use crate::db::OptionalExtension;
        if db.query_row(&format!("SELECT 1 FROM \"{ent}\" WHERE {} = 1 LIMIT 1", db.offkind(f, k)), [], |r| r.get::<_, i64>(0)).optional().map_err(dberr)?.is_some() { return Ok(None); }
    }
    let base = format!("created_at IS NOT NULL AND updated_at IS NOT NULL AND ({predicate})");
    let count = |extra: &str| -> Result<usize, ApiErr> { db.query_row(&format!("SELECT COUNT(*) FROM \"{ent}\" WHERE {base} {extra}"), binds.to_vec(), |r| r.get::<_, i64>(0)).map(|n| n as usize).map_err(dberr) };
    let total = count("")?;
    if verify_total {
        // S6: SQL is an optimization, never the authority for visibility.
        // The reference count also detects under-inclusive translations.
        let count_query = format!("{query}&limit=0&offset=0");
        let checked = reference(db, contract, actor, ent, edef, &count_query)?;
        if checked["total"].as_u64() != Some(total as u64) {
            eprintln!("keelson: list access count disagreed; using reference");
            note_disagreement();
            note_path(2);
            return reference(db, contract, actor, ent, edef, query).map(Some);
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
    let items = if let Some((f, desc)) = &q.sort {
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
    render(db, contract, actor, ent, edef, query, q, items, Some((total, (q.limit.is_some() && next < total).then_some(next)))).map(Some)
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
