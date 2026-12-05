//! Named, access-checked summaries. All record reads go through listing.
use crate::*;
use keelson_expr::{Expr, Kind};
use std::collections::{BTreeMap, BTreeSet};

pub const RECORD_CAP: usize = 20_000;
#[cfg(feature = "test-hooks")]
thread_local! { static CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(RECORD_CAP) }; }
#[cfg(feature = "test-hooks")]
pub fn set_record_cap(cap: usize) {
    CAP.with(|v| v.set(cap));
}
/// The most records a view, or a related section that filters record by
/// record, reads (lowered by tests).
pub(crate) fn record_cap() -> usize {
    cap()
}
fn cap() -> usize {
    #[cfg(feature = "test-hooks")]
    {
        CAP.with(|v| v.get())
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        RECORD_CAP
    }
}
fn strings<'a>(v: &'a Value, key: &str) -> Vec<&'a str> {
    v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}
fn field<'a>(e: &'a Value, f: &str) -> Option<&'a Value> {
    e["fields"].get(f).or_else(|| e["computed"].get(f))
}
fn typ<'a>(e: &'a Value, f: &str) -> Option<&'a str> {
    if matches!(f, "created_at" | "updated_at") {
        Some("datetime")
    } else {
        field(e, f).and_then(|v| v["type"].as_str())
    }
}
fn own(e: &Value, f: &str) -> bool {
    !f.contains('.') && (field(e, f).is_some() || matches!(f, "created_at" | "updated_at"))
}
fn call<'a>(s: &'a str, fun: &str) -> Option<&'a str> {
    s.strip_prefix(fun)?.strip_prefix('(')?.strip_suffix(')')
}
fn group_field(s: &str) -> &str {
    call(s, "month").or_else(|| call(s, "day")).unwrap_or(s)
}
fn valid_name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn pinned(e: &Expr, field: &str) -> bool {
    match &e.kind {
        Kind::Bin(op, a, b) if op == "&&" => pinned(a, field) || pinned(b, field),
        Kind::Bin(op, a, b) if op == "==" => {
            matches!((&a.kind, &b.kind), (Kind::Path(p), Kind::Lit(Value::String(_))) if p == &[field])
        }
        _ => false,
    }
}

pub fn check(c: &Value) -> Vec<String> {
    let mut errors = vec![];
    let Some(views) = c.get("views") else {
        return errors;
    };
    let Some(views) = views.as_object() else {
        return vec!["views: must be a map".into()];
    };
    for (name, v) in views {
        errors.extend(check_view(c, name, v, &BTreeSet::new()));
    }
    errors
}

fn check_view(c: &Value, name: &str, v: &Value, pins: &BTreeSet<String>) -> Vec<String> {
    let mut errors = vec![];
    let mut error = |s: String| errors.push(format!("views.{name}: {s}"));
    if !valid_name(name) {
        error("name must match [a-z][a-z0-9_]*".into());
    }
    let Some(obj) = v.as_object() else {
        error("must be a map".into());
        return errors;
    };
    for k in obj.keys() {
        if ![
            "label",
            "description",
            "on",
            "where",
            "date",
            "filters",
            "group_by",
            "measures",
            "sort",
            "limit",
        ]
        .contains(&k.as_str())
        {
            error(format!("unknown key `{k}`"));
        }
    }
    for k in ["label", "description", "where", "date", "sort"] {
        if v.get(k).is_some_and(|x| !x.is_string()) {
            error(format!("{k} must be text"));
        }
    }
    let Some(e) = v["on"].as_str().and_then(|s| c["entities"].get(s)) else {
        error("on must name an entity".into());
        return errors;
    };
    let expr = v["where"]
        .as_str()
        .and_then(|s| match keelson_expr::parse(s) {
            Ok(x) => {
                for p in keelson_expr::paths(&x) {
                    if p.len() != 1 || !own(e, &p[0]) {
                        error(format!("where: `{}` is not an own field", p.join(".")));
                    }
                }
                Some(x)
            }
            Err(x) => {
                error(format!("where: {x}"));
                None
            }
        });
    for k in ["filters", "group_by"] {
        if v.get(k).is_some_and(|x| {
            x.as_array()
                .is_none_or(|a| a.iter().any(|x| !x.is_string()))
        }) {
            error(format!("{k} must be a list of fields"));
        }
    }
    let groups = strings(v, "group_by");
    for g in &groups {
        let f = group_field(g);
        if !own(e, f)
            || if f != *g {
                !matches!(typ(e, f), Some("date" | "datetime"))
            } else {
                typ(e, f) == Some("file")
            }
        {
            error(format!("group_by: `{g}` must be an own non-file field or month/date bucket of a date or datetime"));
        }
    }
    if let Some(f) = v["date"].as_str() {
        if !matches!(typ(e, f), Some("date" | "datetime")) {
            error(format!("date: `{f}` must be a date or datetime own field"));
        }
    }
    for f in strings(v, "filters") {
        if !e["fields"].get(f).is_some_and(|d| {
            matches!(
                d["type"].as_str(),
                Some("text" | "enum" | "ref" | "user" | "email" | "bool")
            )
        }) {
            error(format!(
                "filters: `{f}` must be a stored text, enum, ref, user, email or bool field"
            ));
        }
    }
    let measures = v["measures"].as_object();
    if measures.is_none_or(|m| m.is_empty()) {
        error("measures must contain at least one measure".into());
    }
    for (m, of) in measures.into_iter().flatten() {
        if !valid_name(m) {
            error(format!("measure `{m}` must match [a-z][a-z0-9_]*"));
        }
        let s = of.as_str().unwrap_or("");
        if s == "count()" {
            continue;
        }
        let Some(f) =
            call(s, "sum").filter(|f| own(e, f) && matches!(typ(e, f), Some("number" | "money")))
        else {
            error(format!(
                "{m}: must be count() or sum(f) of a number or money own field"
            ));
            continue;
        };
        if typ(e, f) == Some("money") {
            if let Some(currency) = field(e, f)
                .and_then(|d| d["currency"].as_str())
                .filter(|s| own(e, s))
            {
                if !groups.contains(&currency)
                    && !pins.contains(currency)
                    && !expr.as_ref().is_some_and(|x| pinned(x, currency))
                {
                    error(format!(
                        "{m} adds up {f} in different currencies: add {currency} to group_by"
                    ));
                }
            }
        }
    }
    if let Some(s) = v["sort"].as_str() {
        let s = s.strip_prefix('-').unwrap_or(s);
        if !groups.contains(&s) && !measures.is_some_and(|m| m.contains_key(s)) {
            error(format!("sort: `{s}` is not a group entry or measure name"));
        }
    }
    if v.get("limit")
        .is_some_and(|n| !n.as_u64().is_some_and(|n| (1..=1000).contains(&n)))
    {
        error("limit must be 1..1000".into());
    }
    errors
}

/// Shared visibility decision for discovery, execution and the served contract.
pub(crate) fn visible(c: &Value, actor: &Actor, v: &Value) -> Option<BTreeSet<String>> {
    let e = c["entities"].get(v["on"].as_str()?)?;
    if !access::may_ever(c, e, actor, "read") {
        return None;
    }
    let hidden = access::hidden_paths(c, e, actor);
    if v["where"]
        .as_str()
        .is_some_and(|s| access::expr_reveals(s, &hidden))
        || strings(v, "group_by")
            .iter()
            .any(|g| hidden.contains(group_field(g)))
        || strings(v, "filters").iter().any(|f| hidden.contains(*f))
        || v["date"].as_str().is_some_and(|f| hidden.contains(f))
    {
        return None;
    }
    let measures: BTreeSet<String> = v["measures"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, of)| {
            of.as_str()
                .and_then(|s| call(s, "sum"))
                .is_some_and(|f| hidden.contains(f))
        })
        .map(|(m, _)| m.clone())
        .collect();
    // Every view has a limit, including the default of 100.
    if v["sort"]
        .as_str()
        .is_some_and(|s| measures.contains(s.strip_prefix('-').unwrap_or(s)))
    {
        return None;
    }
    Some(measures)
}
fn measure_meta(v: &Value, hidden: &BTreeSet<String>) -> Vec<Value> {
    v["measures"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(m, of)| {
            let mut x = json!({"name": m, "of": of});
            if hidden.contains(m) {
                x["hidden"] = json!(true);
            }
            x
        })
        .collect()
}
pub fn filter_contract(c: &Value, actor: &Actor, out: &mut Value) {
    if let Some(vs) = out.get_mut("views").and_then(Value::as_object_mut) {
        vs.retain(|_, v| {
            let Some(hidden) = visible(c, actor, v) else {
                return false;
            };
            if let Some(m) = v["measures"].as_object_mut() {
                m.retain(|k, _| !hidden.contains(k));
            }
            true
        });
    }
}
pub fn list(c: &Value, actor: &Actor) -> Vec<Value> {
    c["views"].as_object().into_iter().flatten().filter_map(|(name, v)| {
        let hidden = visible(c, actor, v)?;
        Some(json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"], "on": v["on"], "date": v["date"], "filters": strings(v,"filters"), "group_by": strings(v,"group_by"), "measures": measure_meta(v, &hidden)}))
    }).collect()
}
fn bad(s: impl Into<String>) -> ApiErr {
    (400, "bad_request", s.into(), None)
}
fn scalar(v: &Value) -> Result<String, ApiErr> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Bool(_) | Value::Number(_) | Value::Null => Ok(v.to_string()),
        _ => Err(bad("filter values must be scalars")),
    }
}
pub fn query_args(query: &str) -> Result<Value, ApiErr> {
    let mut args = json!({});
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if let Some(g) = k.strip_prefix("group.") {
            if args.get("group").is_none() {
                args["group"] = json!({});
            }
            args["group"][g] = serde_json::from_str(&v).unwrap_or_else(|_| json!(v));
        } else {
            if k == "group" {
                return Err(bad("use group.<entry> for drill-down arguments"));
            }
            args[k.as_ref()] = json!(v);
        }
    }
    Ok(args)
}
fn bucket(g: &str, row: &Value, e: &Value) -> Value {
    let f = group_field(g);
    if f == g {
        return if row[f] == "" {
            Value::Null
        } else {
            row[f].clone()
        };
    }
    let pattern = if g.starts_with("month(") {
        "YYYY-MM"
    } else {
        "YYYY-MM-DD"
    };
    keelson_expr::parse(&format!("date({f}, '{pattern}')"))
        .and_then(|x| keelson_expr::eval(&x, &keelson_engine::bindings(e, row)))
        .unwrap_or(Value::Null)
}
fn cmp(a: &Value, b: &Value, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a.is_null(), b.is_null()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    let o = match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        _ => a
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| a.to_string())
            .cmp(
                &b.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| b.to_string()),
            ),
    };
    if desc {
        o.reverse()
    } else {
        o
    }
}

pub fn run(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    args: &Value,
) -> Result<Value, ApiErr> {
    let not_found = || (404, "not_found", "no such view".into(), None);
    let v = c["views"].get(name).ok_or_else(not_found)?;
    let hidden = visible(c, actor, v).ok_or_else(not_found)?;
    let args = args
        .as_object()
        .ok_or_else(|| bad("arguments must be an object"))?;
    let filters = strings(v, "filters");
    let groups = strings(v, "group_by");
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    let mut applied = Map::new();
    for (k, val) in args {
        match k.as_str() {
            "group" => {}
            "from" | "to" => {
                let date = v["date"]
                    .as_str()
                    .ok_or_else(|| bad(format!("{k}: this view has no date field")))?;
                let s = val
                    .as_str()
                    .ok_or_else(|| bad(format!("{k} must be a date or datetime")))?;
                query.append_pair(&format!("{date}.{k}"), s);
            }
            _ if filters.contains(&k.as_str()) => {
                query.append_pair(k, &scalar(val)?);
                applied.insert(k.clone(), val.clone());
            }
            _ => return Err(bad(format!("unknown argument `{k}`"))),
        }
    }
    let drill = args
        .get("group")
        .map(|g| g.as_object().ok_or_else(|| bad("group must be an object")))
        .transpose()?;
    if let Some(g) = drill {
        if g.len() != groups.len() || g.keys().any(|k| !groups.contains(&k.as_str())) {
            return Err(bad("group must name exactly the group_by entries"));
        }
    }
    execute(
        db,
        c,
        actor,
        name,
        v,
        &hidden,
        args,
        Value::Object(applied),
        query.finish(),
        drill,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    v: &Value,
    hidden: &BTreeSet<String>,
    args: &Map<String, Value>,
    applied: Value,
    base_query: String,
    drill: Option<&Map<String, Value>>,
    list_filters: bool,
) -> Result<Value, ApiErr> {
    let ent = v["on"].as_str().unwrap();
    let e = &c["entities"][ent];
    let groups = strings(v, "group_by");
    let mut query = url::form_urlencoded::Serializer::new(base_query.clone());
    let expr = v["where"]
        .as_str()
        .and_then(|s| keelson_expr::parse(s).ok());
    let mut fields: BTreeSet<String> = groups.iter().map(|g| group_field(g).to_string()).collect();
    fields.insert("id".into());
    if let Some(x) = &expr {
        fields.extend(keelson_expr::paths(x).into_iter().map(|p| p[0].clone()));
    }
    if let Some(f) = v["date"].as_str() {
        fields.insert(f.into());
    }
    let measures: Vec<_> = v["measures"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(m, _)| !hidden.contains(*m))
        .map(|(m, of)| (m.as_str(), of.as_str().and_then(|s| call(s, "sum"))))
        .collect();
    for (_, f) in &measures {
        if let Some(f) = f {
            fields.insert((*f).into());
        }
    }
    query.append_pair("fields", &fields.into_iter().collect::<Vec<_>>().join(","));
    if groups.iter().any(|g| typ(e, g) == Some("ref")) {
        query.append_pair("labels", "1");
    }
    let query = query.finish();
    set_clock(c);
    // Keep the count and full listing in the same read snapshot.
    db.read_snapshot(|| {
        let count = listing::list(db, c, actor, ent, e, &format!("{query}&limit=1"))?;
        let total = count["total"].as_u64().unwrap_or(0) as usize;
        if total > cap() { return Err((422, "too_many_records", format!("this view reads {total} records, more than {}: narrow it with from/to", if cap() == RECORD_CAP { "20,000".into() } else { cap().to_string() }), None)); }
        let data = listing::list(db, c, actor, ent, e, &format!("{query}&limit={RECORD_CAP}"))?;
        let mut rows: BTreeMap<String, (Value, Vec<i64>, Vec<usize>)> = BTreeMap::new();
        let mut ids = vec![]; let mut matches = 0; let mut records = 0;
        if groups.is_empty() && drill.is_none() { rows.insert("[]".into(), (json!({}), vec![0; measures.len()], vec![0; measures.len()])); }
        for row in data["items"].as_array().into_iter().flatten() {
            if expr.as_ref().is_some_and(|x| keelson_expr::eval(x, &keelson_engine::bindings(e, row)).ok() != Some(json!(true))) { continue; }
            let keys: Vec<Value> = groups.iter().map(|g| bucket(g, row, e)).collect();
            if let Some(g) = drill {
                if groups.iter().zip(&keys).all(|(k, val)| &g[*k] == val) { matches += 1; if ids.len() < 500 { ids.push(row["id"].clone()); } }
                continue;
            }
            records += 1;
            let key = serde_json::to_string(&keys).unwrap();
            let (out, sums, empty) = rows.entry(key).or_insert_with(|| (json!({}), vec![0; measures.len()], vec![0; measures.len()]));
            for (g, val) in groups.iter().zip(keys) {
                out[*g] = val.clone();
                if typ(e, g) == Some("ref") {
                    if let Some(id) = val.as_str() {
                        let target = e["fields"][*g]["entity"].as_str().unwrap_or("");
                        if let Some(label) = data["_labels"][target].get(id) { out[format!("{g}_label")] = label.clone(); }
                    }
                }
            }
            for (i, (_, f)) in measures.iter().enumerate() {
                match f { None => sums[i] += 1, Some(f) => match row[*f].as_f64() { Some(n) => sums[i] = sums[i].saturating_add((n * 100.0).round() as i64), None => empty[i] += 1 } }
            }
        }
        if drill.is_some() { return Ok(json!({"records": ids, "truncated": matches > 500})); }
        let mut rows: Vec<Value> = rows.into_values().map(|(mut row, sums, empty)| { for (i, (m, f)) in measures.iter().enumerate() { row[*m] = if f.is_none() { json!(sums[i]) } else { json!(sums[i] as f64 / 100.0) }; row[format!("{m}_empty")] = json!(empty[i]); } row }).collect();
        rows.sort_by(|a, b| {
            if let Some(s) = v["sort"].as_str() { let k = s.strip_prefix('-').unwrap_or(s); let o = cmp(&a[k], &b[k], s.starts_with('-')); if !o.is_eq() { return o; } }
            groups.iter().map(|g| cmp(&a[*g], &b[*g], false)).find(|o| !o.is_eq()).unwrap_or(std::cmp::Ordering::Equal)
        });
        if list_filters {
            for row in &mut rows {
                row["list_filter"] = json!(row_filter(&base_query, &groups, row)?);
            }
        }
        let groups_total = rows.len(); let limit = v["limit"].as_u64().unwrap_or(100) as usize; rows.truncate(limit);
        Ok(json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"], "on": ent, "where": v["where"], "date": v["date"].as_str().map(|f| json!({"field": f, "from": args.get("from"), "to": args.get("to")})), "filters_applied": applied, "timezone": c["app"].get("timezone").unwrap_or(&json!("+00:00")), "as_of": now(), "group_by": groups, "measures": measure_meta(v, hidden), "rows": rows, "records": records, "groups_total": groups_total, "truncated": groups_total > limit}))
    }).map_err(|_| (500, "db_error", "the view could not be read".to_string(), None))?
    // no database text: it can contain stored data
}

/// Structured summaries share validation and execution with contract views.
pub fn summarize(db: &Connection, c: &Value, actor: &Actor, spec: &Value) -> Result<Value, ApiErr> {
    let obj = spec
        .as_object()
        .ok_or_else(|| bad("spec must be an object"))?;
    for k in obj.keys() {
        if !["entity", "filters", "group_by", "measures", "sort", "limit"].contains(&k.as_str()) {
            return Err(bad(format!("unknown argument `{k}`")));
        }
    }
    let ent = spec["entity"]
        .as_str()
        .ok_or_else(|| bad("entity is required"))?;
    let e = c["entities"]
        .get(ent)
        .filter(|e| access::may_ever(c, e, actor, "read"))
        .ok_or_else(|| (404, "not_found", "no such entity".into(), None))?;
    let hidden = access::hidden_paths(c, e, actor);
    let readable = |f: &str| -> Result<(), ApiErr> {
        if !own(e, f) || hidden.contains(f) {
            Err((
                400,
                "unknown_filter",
                format!("cannot filter on `{f}`: it is not a field"),
                Some(f.into()),
            ))
        } else {
            Ok(())
        }
    };
    let mut v = json!({"on": ent});
    for k in ["group_by", "measures", "sort", "limit"] {
        if let Some(x) = spec.get(k) {
            v[k] = x.clone();
        }
    }
    for g in strings(&v, "group_by") {
        readable(group_field(g))?;
    }
    for of in v["measures"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, of)| of)
    {
        if let Some(f) = of.as_str().and_then(|s| call(s, "sum")) {
            readable(f)?;
        }
    }
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    let mut pins = BTreeSet::new();
    let empty = vec![];
    let filters = spec
        .get("filters")
        .map(|x| x.as_array().ok_or_else(|| bad("filters must be a list")))
        .transpose()?
        .unwrap_or(&empty);
    for filter in filters {
        let o = filter
            .as_object()
            .ok_or_else(|| bad("each filter must be an object"))?;
        if o.keys()
            .any(|k| !["field", "op", "value"].contains(&k.as_str()))
        {
            return Err(bad("filter accepts only field, op and value"));
        }
        let f = filter["field"]
            .as_str()
            .ok_or_else(|| bad("filter field is required"))?;
        readable(f)?;
        // These names control listing rather than selecting a field.
        if ["q", "fields", "labels", "sort", "limit", "offset"].contains(&f) {
            return Err(bad("this field cannot be used as a list filter"));
        }
        let value = filter
            .get("value")
            .ok_or_else(|| bad("filter value is required"))?;
        let op = filter["op"].as_str().unwrap_or("");
        let (key, value) = match op {
            "eq" => {
                pins.insert(f.to_string());
                (
                    f.to_string(),
                    if value.is_null() {
                        String::new()
                    } else {
                        scalar(value)?
                    },
                )
            }
            "is_null" if value == true => (f.to_string(), String::new()),
            "from" | "to" => (format!("{f}.{op}"), scalar(value)?),
            "in" => {
                let values = value
                    .as_array()
                    .filter(|a| (1..=50).contains(&a.len()))
                    .ok_or_else(|| bad("in needs 1 to 50 scalars"))?;
                let values = values.iter().map(scalar).collect::<Result<Vec<_>, _>>()?;
                if values
                    .iter()
                    .any(|s| s.contains(',') || s.trim().is_empty())
                {
                    return Err(bad("in values must be non-empty and cannot contain commas"));
                }
                (format!("{f}.in"), values.join(","))
            }
            _ => return Err(bad("op must be eq, in, from, to, or is_null (value true)")),
        };
        query.append_pair(&key, &value);
    }
    let errors = check_view(c, "summarize", &v, &pins);
    if !errors.is_empty() {
        return Err(bad(errors.join("; ")));
    }
    let query = query.finish();
    listing::parse(c, e, actor, &query)?;
    execute(
        db,
        c,
        actor,
        "summarize",
        &v,
        &BTreeSet::new(),
        &Map::new(),
        json!(filters),
        query,
        None,
        true,
    )
}

fn row_filter(base: &str, groups: &[&str], row: &Value) -> Result<String, ApiErr> {
    let mut query = url::form_urlencoded::Serializer::new(base.to_string());
    for g in groups {
        let f = group_field(g);
        let val = &row[*g];
        if val.is_null() || f == *g {
            query.append_pair(
                f,
                &if val.is_null() {
                    String::new()
                } else {
                    scalar(val)?
                },
            );
        } else {
            let date = val.as_str().ok_or_else(|| bad("invalid date bucket"))?;
            let (from, to) = if g.starts_with("month(") {
                let (year, month) = date
                    .split_once('-')
                    .ok_or_else(|| bad("invalid month bucket"))?;
                let y: i64 = year.parse().map_err(|_| bad("invalid year"))?;
                let m: i64 = month.parse().map_err(|_| bad("invalid month"))?;
                let next = keelson_expr::time::days_from_civil(
                    if m == 12 { y + 1 } else { y },
                    if m == 12 { 1 } else { m + 1 },
                    1,
                );
                let (_, _, last) = keelson_expr::time::civil_from_days(next - 1);
                (format!("{date}-01"), format!("{date}-{last:02}"))
            } else {
                (date.into(), date.into())
            };
            query.append_pair(&format!("{f}.from"), &from);
            query.append_pair(&format!("{f}.to"), &to);
        }
    }
    Ok(query.finish())
}

/// The structured API shape, shared by REST documentation and MCP discovery.
pub fn summarize_schema() -> Value {
    json!({"type":"object", "additionalProperties":false, "required":["entity","group_by","measures"], "properties": {
        "entity":{"type":"string"},
        "filters":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["field","op","value"],"properties":{
            "field":{"type":"string"},"op":{"enum":["eq","in","from","to","is_null"]},
            "value":{"oneOf":[{"type":["string","number","boolean","null"]},{"type":"array","minItems":1,"maxItems":50,"items":{"type":["string","number","boolean","null"]}}]}}}},
        "group_by":{"type":"array","items":{"type":"string"}},
        "measures":{"type":"object","minProperties":1,"additionalProperties":{"type":"string","pattern":"^(count\\(\\)|sum\\([a-zA-Z_][a-zA-Z0-9_]*\\))$"}},
        "sort":{"type":"string"}, "limit":{"type":"integer","minimum":1,"maximum":1000}
    }})
}

/// Named-view arguments used by MCP and contract cases.
pub fn action_args(a: &Value) -> Result<Value, ApiErr> {
    let o = a
        .as_object()
        .ok_or_else(|| bad("view action must be an object"))?;
    if let Some(k) = o
        .keys()
        .find(|k| !["name", "as", "from", "to", "filters", "group"].contains(&k.as_str()))
    {
        return Err(bad(format!("unknown argument `{k}`")));
    }
    let mut args = a.get("filters").cloned().unwrap_or_else(|| json!({}));
    let o = args
        .as_object_mut()
        .ok_or_else(|| bad("filters must be an object"))?;
    if o.keys()
        .any(|k| matches!(k.as_str(), "from" | "to" | "group"))
    {
        return Err(bad("filters must contain only declared filter fields"));
    }
    for k in ["from", "to", "group"] {
        if let Some(v) = a.get(k) {
            o.insert(k.into(), v.clone());
        }
    }
    Ok(args)
}
