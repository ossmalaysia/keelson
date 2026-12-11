//! Named, access-checked summaries and calendars. All record reads go through listing.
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
            "layout",
            "calendar",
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
    if let Some(layout) = v.get("layout") {
        if layout == "calendar" {
            check_calendar(c, e, v, &mut error);
        } else {
            error("layout must be calendar".into());
        }
        check_limit(v, &mut error);
        return errors;
    }
    if v.get("calendar").is_some() {
        error("calendar requires layout: calendar".into());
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
    check_limit(v, &mut error);
    errors
}

fn check_limit(v: &Value, error: &mut impl FnMut(String)) {
    if v.get("limit")
        .is_some_and(|n| !n.as_u64().is_some_and(|n| (1..=1000).contains(&n)))
    {
        error("limit must be 1..1000".into());
    }
}

fn paths(value: &Value) -> Option<Vec<&str>> {
    if let Some(s) = value.as_str() {
        return Some(vec![s]);
    }
    value
        .as_array()
        .filter(|a| (1..=3).contains(&a.len()))?
        .iter()
        .map(Value::as_str)
        .collect()
}

fn calendar_path_field<'a>(c: &'a Value, e: &'a Value, path: &str) -> Option<&'a Value> {
    if let Some((link, f)) = path.split_once('.') {
        if f.contains('.') {
            return None;
        }
        let target = lookups::ref_target(e, link)?;
        c["entities"][target]["fields"].get(f)
    } else {
        field(e, path)
    }
}

fn check_calendar(c: &Value, e: &Value, v: &Value, error: &mut impl FnMut(String)) {
    for k in ["group_by", "measures", "sort"] {
        if v.get(k).is_some() {
            error(format!("{k} is not allowed for a calendar"));
        }
    }
    let cal = &v["calendar"];
    let Some(obj) = cal.as_object() else {
        error("layout: calendar requires a calendar map".into());
        return;
    };
    for k in obj.keys() {
        if !["date", "end", "lane", "colour_by", "label"].contains(&k.as_str()) {
            error(format!("calendar: unknown key `{k}`"));
        }
    }
    for k in ["date", "end"] {
        if (k == "date" || cal.get(k).is_some())
            && !cal[k]
                .as_str()
                .is_some_and(|f| own(e, f) && matches!(typ(e, f), Some("date" | "datetime")))
        {
            error(format!(
                "calendar.{k} must name an own date or datetime field"
            ));
        }
    }
    if v.get("date").is_some_and(|f| f != &cal["date"]) {
        error("date must equal calendar.date".into());
    }
    if cal.get("lane").is_some_and(|f| {
        !f.as_str()
            .and_then(|f| e["fields"].get(f))
            .is_some_and(|d| {
                matches!(
                    d["type"].as_str(),
                    Some("ref" | "enum" | "text" | "user" | "email" | "bool")
                )
            })
    }) {
        error("calendar.lane must name a stored ref, enum, text, user, email or bool field".into());
    }
    for k in ["colour_by", "label"] {
        let Some(value) = cal.get(k) else { continue };
        let Some(paths) = paths(value) else {
            error(format!(
                "calendar.{k} must be a path or a list of 1 to 3 paths"
            ));
            continue;
        };
        for path in paths {
            let linked = path.contains('.');
            let valid = if linked {
                calendar_path_field(c, e, path)
                    .is_some_and(|f| !matches!(f["type"].as_str(), Some("file" | "ref")))
            } else {
                own(e, path)
                    && match typ(e, path) {
                        Some("file") => false,
                        Some("ref") => k == "label" && lookups::ref_target(e, path).is_some(),
                        _ => true,
                    }
            };
            if !valid {
                error(format!("calendar.{k}: `{path}` must name an own non-file field or one link to a stored non-file, non-ref field{}", if k == "colour_by" { "; an own ref cannot supply a colour" } else { "" }));
            }
        }
    }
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
    if v["layout"] == "calendar" {
        return ["date", "end", "lane"]
            .iter()
            .all(|k| {
                v["calendar"][*k]
                    .as_str()
                    .is_none_or(|f| !hidden.contains(f))
            })
            .then(BTreeSet::new);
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
    // Every summary has a limit, including the default of 100.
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

pub(crate) fn readable_calendar(c: &Value, actor: &Actor, v: &Value) -> Value {
    let e = &c["entities"][v["on"].as_str().unwrap()];
    let hidden = access::hidden(c, e, actor);
    let readable = |path: &str| {
        let (own, linked) = path
            .split_once('.')
            .map_or((path, None), |(r, f)| (r, Some(f)));
        if hidden.contains(own) {
            return false;
        }
        let Some(target) = lookups::ref_target(e, own) else {
            return true;
        };
        let target = &c["entities"][target];
        access::may_ever(c, target, actor, "read")
            && match linked {
                Some(f) => !access::hidden(c, target, actor).contains(f),
                None => {
                    labels::template(target).is_none()
                        || labels::template_for(c, target, actor).is_some()
                }
            }
    };
    let mut cal = v["calendar"].as_object().unwrap().clone();
    for k in ["colour_by", "label"] {
        match cal.get_mut(k) {
            Some(Value::Array(a)) => {
                a.retain(|p| p.as_str().is_some_and(readable));
                if a.is_empty() {
                    cal.remove(k);
                }
            }
            Some(p) if !p.as_str().is_some_and(readable) => {
                cal.remove(k);
            }
            _ => {}
        }
    }
    Value::Object(cal)
}

fn calendar_meta(c: &Value, actor: &Actor, v: &Value) -> Value {
    let mut cal = readable_calendar(c, actor, v);
    for k in ["colour_by", "label"] {
        if let Some(path) = cal[k].as_str() {
            cal[k] = json!([path]);
        }
    }
    cal
}

pub fn filter_contract(c: &Value, actor: &Actor, out: &mut Value) {
    if let Some(vs) = out.get_mut("views").and_then(Value::as_object_mut) {
        vs.retain(|_, v| {
            let Some(hidden) = visible(c, actor, v) else {
                return false;
            };
            if v["layout"] == "calendar" {
                v["calendar"] = readable_calendar(c, actor, v);
            } else if let Some(m) = v["measures"].as_object_mut() {
                m.retain(|k, _| !hidden.contains(k));
            }
            true
        });
    }
}
pub fn list(c: &Value, actor: &Actor) -> Vec<Value> {
    c["views"].as_object().into_iter().flatten().filter_map(|(name, v)| {
        let hidden = visible(c, actor, v)?;
        let mut item = json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"], "on": v["on"], "date": v["date"], "filters": strings(v,"filters"), "group_by": strings(v,"group_by"), "measures": measure_meta(v, &hidden)});
        if v["layout"] == "calendar" {
            item["layout"] = json!("calendar");
            item["calendar"] = calendar_meta(c, actor, v);
            item["date"] = item["calendar"]["date"].clone();
        }
        Some(item)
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
    if v["layout"] == "calendar" {
        return run_calendar(db, c, actor, name, v, args);
    }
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

fn matches_where(expr: Option<&Expr>, e: &Value, row: &Value) -> bool {
    expr.is_none_or(|x| {
        keelson_expr::eval(x, &keelson_engine::bindings(e, row)).ok() == Some(json!(true))
    })
}

fn check_cap(total: usize) -> Result<(), ApiErr> {
    let cap = cap();
    if total > cap {
        let max = if cap == RECORD_CAP {
            "20,000".into()
        } else {
            cap.to_string()
        };
        return Err((
            422,
            "too_many_records",
            format!("this view reads {total} records, more than {max}: narrow it with from/to"),
            None,
        ));
    }
    Ok(())
}

fn calendar_date(value: &Value, key: &str) -> Result<i64, ApiErr> {
    use keelson_expr::time::days_from_civil;
    let date = value
        .as_str()
        .filter(|s| is_iso_date(s) && !s.starts_with("0000"))
        .ok_or_else(|| bad(format!("{key} must be a date (YYYY-MM-DD)")))?;
    Ok(days_from_civil(
        date[..4].parse().unwrap(),
        date[5..7].parse().unwrap(),
        date[8..].parse().unwrap(),
    ))
}

pub(crate) fn calendar_bounds(args: &Map<String, Value>) -> Result<Option<(i64, i64)>, ApiErr> {
    match (args.get("from"), args.get("to")) {
        (Some(from), Some(to)) => {
            let from = calendar_date(from, "from")?;
            let to = calendar_date(to, "to")?;
            if from > to {
                return Err(bad("from must be on or before to"));
            }
            Ok(Some((from, to)))
        }
        (None, None) => Ok(None),
        _ => Err(bad("a calendar needs both from and to, or neither")),
    }
}

fn calendar_range(args: &Map<String, Value>, millis: u64, offset: i32) -> Result<(i64, i64), ApiErr> {
    use keelson_expr::time::{civil_from_days, days_from_civil};
    if let Some(bounds) = calendar_bounds(args)? {
        return Ok(bounds);
    }
    let local_day = ((millis / 1000) as i64 + i64::from(offset) * 60).div_euclid(86_400);
    let (y, m, _) = civil_from_days(local_day);
    let next = if m == 12 {
        days_from_civil(y + 1, 1, 1)
    } else {
        days_from_civil(y, m + 1, 1)
    };
    Ok((days_from_civil(y, m, 1), next - 1))
}

fn calendar_day(value: &Value, offset: i32) -> Option<String> {
    let date = value.as_str()?;
    if date.len() == 10 {
        Some(date.into())
    } else {
        keelson_expr::time::format_datetime(date, offset, "YYYY-MM-DD")
    }
}

fn calendar_link_rows<'a>(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    target: &str,
    mut fields: BTreeSet<String>,
    ids: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, Value>, ApiErr> {
    let t = &c["entities"][target];
    let mut found = BTreeMap::new();
    if !access::may_ever(c, t, actor, "read") {
        return Ok(found);
    }
    let hidden = access::hidden(c, t, actor);
    fields.retain(|f| !hidden.contains(f));
    if fields.is_empty() {
        return Ok(found);
    }
    let (single, batch): (Vec<_>, Vec<_>) = ids
        .filter(|id| !id.trim().is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .partition(|id| id.contains(','));
    let fields = fields.into_iter().collect::<Vec<_>>().join(",");
    let mut read = |key, ids: &str| -> Result<(), ApiErr> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair(key, ids)
            .append_pair("fields", &fields)
            .append_pair("sort", "id")
            .finish();
        let mut data = listing::list(db, c, actor, target, t, &query)?;
        if let Value::Array(items) = data["items"].take() {
            for row in items {
                found.insert(row["id"].as_str().unwrap().to_string(), row);
            }
        }
        Ok(())
    };
    for chunk in batch.chunks(50) {
        read("id.in", &chunk.join(","))?;
    }
    // Imported ids can contain commas, which are separators in id.in.
    for id in single {
        read("id", id)?;
    }
    Ok(found)
}

fn nonempty(value: &Value) -> bool {
    !value.is_null() && value != ""
}

fn run_calendar(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    v: &Value,
    args: &Map<String, Value>,
) -> Result<Value, ApiErr> {
    use keelson_expr::time::civil_from_days;
    let ent = v["on"].as_str().unwrap();
    let e = &c["entities"][ent];
    let cal = calendar_meta(c, actor, v);
    let date = cal["date"].as_str().unwrap();
    let end = cal["end"].as_str();
    let lane = cal["lane"].as_str();
    let lane_target = lane.and_then(|f| lookups::ref_target(e, f));
    let colours_by = strings(&cal, "colour_by");
    let labels_by = strings(&cal, "label");
    let paths = || colours_by.iter().chain(&labels_by).copied();
    let expr = v["where"]
        .as_str()
        .and_then(|s| keelson_expr::parse(s).ok());
    let mut fields = BTreeSet::from(["id".to_string(), date.to_string()]);
    fields.extend(end.into_iter().chain(lane).map(String::from));
    fields.extend(paths().map(|p| p.split_once('.').map_or(p, |(r, _)| r).to_string()));
    if let Some(x) = &expr {
        fields.extend(keelson_expr::paths(x).into_iter().map(|p| p[0].clone()));
    }
    let mut base = url::form_urlencoded::Serializer::new(String::new());
    base.append_pair("fields", &fields.into_iter().collect::<Vec<_>>().join(","));
    base.append_pair("sort", "id");
    let filters = strings(v, "filters");
    let mut applied = Map::new();
    for (k, val) in args {
        match k.as_str() {
            "from" | "to" => {}
            "group" => return Err(bad("group is not allowed for a calendar")),
            _ if filters.contains(&k.as_str()) => {
                base.append_pair(k, &scalar(val)?);
                applied.insert(k.clone(), val.clone());
            }
            _ => return Err(bad(format!("unknown argument `{k}`"))),
        }
    }
    set_clock(c);
    let clock = keelson_engine::clock().unwrap();
    let millis = clock.now_ms as u64;
    let offset = clock.offset_min;
    let (first, last) = calendar_range(args, millis, offset)?;
    let day_string = |days| {
        let (y, m, d) = civil_from_days(days);
        format!("{y:04}-{m:02}-{d:02}")
    };
    let (from, to) = (day_string(first), day_string(last));
    let base = base.finish();
    let range_query = |a, from: &str, b, to: &str| {
        url::form_urlencoded::Serializer::new(base.clone())
            .append_pair(&format!("{a}.from"), from)
            .append_pair(&format!("{b}.to"), to)
            .finish()
    };
    let mut queries = vec![range_query(date, &from, date, &to)];
    if let Some(end) = end.filter(|_| civil_from_days(first - 1).0 >= 1) {
        queries.push(range_query(end, &from, date, &day_string(first - 1)));
    }
    let mut colours = vec![];
    for path in &colours_by {
        if let Some(f) = calendar_path_field(c, e, path).filter(|f| f["type"] == "enum") {
            for value in f["values"].as_array().into_iter().flatten() {
                colours.push(json!({"field": path, "value": value, "index": colours.len()}));
            }
        }
    }
    let limit = v["limit"].as_u64().unwrap_or(500) as usize;
    db.read_snapshot(|| {
        let mut total = 0;
        for query in &queries {
            let count = listing::list(db, c, actor, ent, e, &format!("{query}&limit=1"))?;
            total += count["total"].as_u64().unwrap_or(0) as usize;
        }
        check_cap(total)?;
        let mut items = vec![];
        for query in &queries {
            let mut data = listing::list(db, c, actor, ent, e, &format!("{query}&limit={RECORD_CAP}"))?;
            if let Value::Array(page) = data["items"].take() {
                items.extend(page.into_iter().filter(|r| matches_where(expr.as_ref(), e, r)));
            }
        }
        // Lane labels break sort ties, so resolve these before choosing the page.
        let mut lane_labels = BTreeMap::new();
        if let Some((lane, target)) = lane.zip(lane_target) {
            if let Some(t) = labels::template_for(c, &c["entities"][target], actor) {
                let ids = items.iter().filter_map(|r| r[lane].as_str());
                let linked = calendar_link_rows(db, c, actor, target, labels::fields_of(&t), ids)?;
                lane_labels.extend(linked.into_iter().filter_map(|(id, r)| Some((id, labels::of(&t, &r)?))));
            }
        }
        let mut rows: Vec<_> = items.into_iter().filter_map(|r| {
            let day = calendar_day(&r[date], offset)?;
            let end_value = end.map_or(&Value::Null, |f| &r[f]);
            let end_day = calendar_day(end_value, offset).filter(|d| {
                let (start, end) = (r[date].as_str().unwrap(), end_value.as_str().unwrap());
                // Whole days are inclusive. Within a day, compare the instants when both have times.
                d >= &day && (d != &day || start.len() == 10 || end.len() == 10
                    || start.trim_end_matches('Z') <= end.trim_end_matches('Z'))
            });
            let end_value = if end_day.is_some() { end_value } else { &Value::Null };
            let lane_value = lane.and_then(|f| r.get(f)).filter(|val| nonempty(val)).unwrap_or(&Value::Null);
            let lane_label = if lane_target.is_some() {
                json!(lane_value.as_str().and_then(|id| lane_labels.get(id)))
            } else {
                lane_value.clone()
            };
            let out = json!({"id": r["id"], "date": r[date], "end": end_value, "day": day,
                "end_day": end_day.as_ref().unwrap_or(&day), "lane": lane_value, "lane_label": lane_label});
            Some((r, out))
        }).collect();
        rows.sort_by(|(_, a), (_, b)| ["date", "end", "lane_label", "id"].iter()
            .map(|k| cmp(&a[*k], &b[*k], false)).find(|o| !o.is_eq()).unwrap_or(std::cmp::Ordering::Equal));
        let records = rows.len();
        rows.truncate(limit);

        let links: BTreeSet<_> = paths().filter_map(|p| {
            p.split_once('.').map(|(r, _)| r).or_else(|| lookups::ref_target(e, p).map(|_| p))
        }).collect();
        let mut linked = BTreeMap::new();
        for link in links {
            let target = lookups::ref_target(e, link).unwrap();
            let template = if Some(link) != lane && labels_by.contains(&link) {
                labels::template_for(c, &c["entities"][target], actor)
            } else { None };
            let mut fields = template.as_deref().map(labels::fields_of).unwrap_or_default();
            fields.extend(paths().filter_map(|p| {
                let (r, f) = p.split_once('.')?;
                (r == link).then(|| f.to_string())
            }));
            let ids = rows.iter().filter_map(|(r, _)| r[link].as_str());
            let values = calendar_link_rows(db, c, actor, target, fields, ids)?;
            linked.insert(link, (template, values));
        }
        let rows: Vec<_> = rows.into_iter().map(|(r, mut out)| {
            let value = |path: &str| {
                if let Some((link, f)) = path.split_once('.') {
                    r[link].as_str().and_then(|id| linked[link].1.get(id)).map_or(Value::Null, |r| r[f].clone())
                } else if let Some((template, rows)) = linked.get(path) {
                    if Some(path) == lane {
                        return out["lane_label"].clone();
                    }
                    json!(template.as_deref().zip(r[path].as_str()).and_then(|(t, id)| labels::of(t, rows.get(id)?)))
                } else {
                    r[path].clone()
                }
            };
            let choose = |paths: &[&str]| paths.iter().find_map(|p| {
                let v = value(p);
                nonempty(&v).then(|| (v, json!(p)))
            }).unwrap_or_default();
            let (colour, colour_field) = choose(&colours_by);
            let (label, label_field) = choose(&labels_by);
            out["colour"] = colour;
            out["colour_field"] = colour_field;
            out["label"] = label;
            out["label_field"] = label_field;
            out
        }).collect();
        Ok(json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"],
            "on": ent, "where": v["where"], "layout": "calendar", "date": {"field": date, "from": from, "to": to},
            "calendar": cal, "filters_applied": applied, "timezone": c["app"]["timezone"].as_str().unwrap_or("+00:00"),
            "as_of": iso(millis), "rows": rows, "colours": colours, "records": records, "limit": limit, "truncated": records > limit}))
    }).map_err(|_| (500, "db_error", "the view could not be read".to_string(), None))?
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
        check_cap(total)?;
        let data = listing::list(db, c, actor, ent, e, &format!("{query}&limit={RECORD_CAP}"))?;
        let mut rows: BTreeMap<String, (Value, Vec<i64>, Vec<usize>)> = BTreeMap::new();
        let mut ids = vec![]; let mut matches = 0; let mut records = 0;
        if groups.is_empty() && drill.is_none() { rows.insert("[]".into(), (json!({}), vec![0; measures.len()], vec![0; measures.len()])); }
        for row in data["items"].as_array().into_iter().flatten() {
            if !matches_where(expr.as_ref(), e, row) { continue; }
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
