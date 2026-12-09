//! Automatic document numbers: a `text` field with `numbering` gets the next
//! number of its series when a record is created or makes a named move.
//!
//! ```yaml
//! number: { type: text, numbering: { pattern: "INV-{yyyy}-{seq:4}", on: issue } }
//! ```
//!
//! The series is the pattern with everything but `{seq}` filled in, so
//! `INV-2026-` and `INV-2027-` count separately (a yearly restart with no extra
//! setting) and `{branch}` gives each branch its own count. The counter lives
//! in `_sequences` and is raised inside the write's transaction, after every
//! rule has passed: a refused write uses no number, and because writes run one
//! at a time two saves never get the same one. Once given, a number is fixed.
//! Where a write cannot be undone (Cloudflare Worker), the checks that can
//! refuse it run before the number is taken, and so does a dry render of the
//! documents the move keeps (see documents.rs, "Numbers").
use crate::auth::Actor;
use crate::db::Db as Connection;
use crate::lookups;
use crate::{label, params, ApiErr};
use serde_json::{json, Map, Value};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _sequences (entity TEXT NOT NULL, field TEXT NOT NULL, series TEXT NOT NULL, last BIGINT NOT NULL, PRIMARY KEY (entity, field, series));";

/// The highest number an admin can set a series to carry on from.
const MAX_NEXT: i64 = 1_000_000_000_000;

const DATE_TOKENS: [&str; 4] = ["yyyy", "yy", "mm", "dd"];

#[derive(Debug, PartialEq)]
enum Part {
    Text(String),
    Seq(usize),
    Date(String),
    /// `{field}`, `{link.field}` or a computed field's name
    Field(String),
    /// `{field|map:A=x,B=y}`: the text the field's value maps to
    Map(String, Vec<(String, String)>),
}

impl Part {
    /// The field a `{field}` or `{field|map:..}` part reads.
    fn field(&self) -> Option<&str> {
        match self {
            Part::Field(f) | Part::Map(f, _) => Some(f),
            _ => None,
        }
    }
}

fn is_path(tok: &str) -> bool {
    !tok.is_empty() && tok.split('.').all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// `A=x,B=y` (after `map:`): each value on the left gives the text on the right.
fn parse_map(tok: &str, spec: &str) -> Result<Vec<(String, String)>, String> {
    let usage = || format!("`{{{}}}`: write a map as {{field|map:VALUE=TEXT,VALUE=TEXT}}, e.g. {{kind|map:INVOICE=I,CREDIT_NOTE=C}}", tok);
    let Some(pairs) = spec.strip_prefix("map:") else { return Err(usage()) };
    let mut out: Vec<(String, String)> = vec![];
    for pair in pairs.split(',') {
        let (k, v) = pair.split_once('=').ok_or_else(usage)?;
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty() || v.contains(['=', '|', '{']) {
            return Err(usage());
        }
        if out.iter().any(|(x, _)| x == k) {
            return Err(format!("`{{{}}}`: `{}` is mapped twice", tok, k));
        }
        out.push((k.to_string(), v.to_string()));
    }
    Ok(out)
}

fn parse(pattern: &str) -> Result<Vec<Part>, String> {
    let mut parts = vec![];
    let mut rest = pattern;
    while !rest.is_empty() {
        match rest.find('{') {
            None => {
                parts.push(Part::Text(rest.to_string()));
                break;
            }
            Some(open) => {
                if open > 0 {
                    parts.push(Part::Text(rest[..open].to_string()));
                }
                let close = rest[open..].find('}').ok_or("a `{` has no closing `}`")? + open;
                let tok = &rest[open + 1..close];
                // `|` first: a map has `:` in it too
                if let Some((f, spec)) = tok.split_once('|').filter(|(f, _)| is_path(f)) {
                    parts.push(Part::Map(f.to_string(), parse_map(tok, spec)?));
                    rest = &rest[close + 1..];
                    continue;
                }
                parts.push(match tok.split_once(':') {
                    Some(("seq", w)) => Part::Seq(w.parse().ok().filter(|w| (1..=12).contains(w)).ok_or("`{seq:N}` needs N from 1 to 12")?),
                    _ if tok == "seq" => Part::Seq(0),
                    _ if DATE_TOKENS.contains(&tok) => Part::Date(tok.to_string()),
                    _ if is_path(tok) => Part::Field(tok.to_string()),
                    _ => return Err(format!("`{{{}}}` is not a known part; use {{seq}}, {{seq:4}}, {{yyyy}}, {{yy}}, {{mm}}, {{dd}}, {{field}}, {{link.field}} or {{field|map:A=x,B=y}}", tok)),
                });
                rest = &rest[close + 1..];
            }
        }
    }
    if parts.iter().filter(|p| matches!(p, Part::Seq(_))).count() != 1 {
        return Err("the pattern needs `{seq}` (or `{seq:4}`) exactly once".to_string());
    }
    Ok(parts)
}

fn numbering(fdef: &Value) -> Option<(&str, &str)> {
    let n = fdef.get("numbering")?;
    Some((n.get("pattern").and_then(|p| p.as_str()).unwrap_or(""), n.get("on").and_then(|o| o.as_str()).unwrap_or("create")))
}

fn numbered(edef: &Value) -> Vec<(&String, &Value)> {
    edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten().filter(|(_, d)| d.get("numbering").is_some()).collect()
}

/// Does this field get its value from a series? Such a field counts as unique.
pub fn is_numbered(fdef: &Value) -> bool {
    fdef.get("numbering").is_some()
}

/// Contract checks for every `numbering`.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        let moves: Vec<&str> = edef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).into_iter().flatten().filter_map(|t| t.get("name").and_then(|n| n.as_str())).collect();
        for (fname, fdef) in numbered(edef) {
            let at = format!("{}.fields.{}.numbering", ename, fname);
            if !fdef["numbering"].is_object() {
                errs.push(format!("{}: must be a map, e.g. {{ pattern: \"INV-{{yyyy}}-{{seq:4}}\", on: create }}", at));
                continue;
            }
            if fdef.get("type").and_then(|t| t.as_str()) != Some("text") {
                errs.push(format!("{}: only a `text` field can be numbered", at));
            }
            if fdef.get("default").is_some() {
                errs.push(format!("{}: a numbered field cannot also have a `default`", at));
            }
            let (pattern, on) = numbering(fdef).unwrap_or(("", "create"));
            match parse(pattern) {
                Err(e) => errs.push(format!("{}.pattern: {}", at, e)),
                Ok(parts) => {
                    for p in &parts {
                        let Some(f) = p.field() else { continue };
                        let f = f.to_string();
                        // a map gives text for each value an enum can hold
                        if let Part::Map(_, pairs) = p {
                            let source = if f.contains('.') {
                                lookups::resolve(contract, edef, &f.split('.').map(String::from).collect::<Vec<_>>()).ok().filter(|t| !t.computed).map(|t| t.def)
                            } else {
                                edef.pointer(&format!("/fields/{}", f))
                            };
                            if let Some(values) = source.filter(|d| d.get("type").and_then(|t| t.as_str()) == Some("enum")).and_then(|d| d.get("values")).and_then(|v| v.as_array()) {
                                let names: Vec<String> = values.iter().map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).collect();
                                let missing: Vec<&String> = names.iter().filter(|v| !pairs.iter().any(|(k, _)| k == *v)).collect();
                                if !missing.is_empty() {
                                    errs.push(format!("{}.pattern: `{{{}|map:..}}` gives no text for {}; map every value of `{}`", at, f, missing.iter().map(|m| format!("`{}`", m)).collect::<Vec<_>>().join(", "), f));
                                }
                                for (k, _) in pairs.iter().filter(|(k, _)| !names.contains(k)) {
                                    errs.push(format!("{}.pattern: `{{{}|map:..}}` maps `{}`, which is not a value of `{}`", at, f, k, f));
                                }
                            }
                        }
                        if f.contains('.') {
                            errs.extend(check_linked(contract, edef, fname, fdef, &f).into_iter().map(|e| format!("{}.pattern: {}", at, e)));
                            continue;
                        }
                        if edef.pointer(&format!("/fields/{}", f)).is_none() && edef.pointer(&format!("/computed/{}", f)).is_some() {
                            errs.extend(check_computed(contract, edef, fname, &f).into_iter().map(|e| format!("{}.pattern: {}", at, e)));
                            continue;
                        }
                        match edef.pointer(&format!("/fields/{}", f)) {
                            None => errs.push(format!("{}.pattern: `{{{}}}` is not a field of {}", at, f, ename)),
                            Some(_) if f == *fname => errs.push(format!("{}.pattern: the number cannot contain itself", at)),
                            Some(d) if is_numbered(d) => errs.push(format!("{}.pattern: `{{{}}}` is itself numbered", at, f)),
                            Some(d) => {
                                if d.get("required").and_then(|r| r.as_bool()) != Some(true) && d.get("default").is_none() && d.get("code").is_none() {
                                    errs.push(format!("{}.pattern: `{{{}}}` must be `required` (or have a `default`), or numbers would have a gap where it is empty", at, f));
                                }
                                if !reads_within(fdef, d) {
                                    errs.push(format!("{}.pattern: `{{{}}}` may be read only by some roles, so the number would show it to others; give `{}` a `read` list within `{}`'s", at, f, fname, f));
                                }
                            }
                        }
                    }
                }
            }
            let set_by_move = edef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).into_iter().flatten().any(|t| t.pointer(&format!("/set/{}", fname)).is_some());
            if set_by_move {
                errs.push(format!("{}: a numbered field cannot also be filled by a move's `set`", at));
            }
            if on != "create" && !moves.contains(&on) {
                errs.push(format!("{}.on: `{}` is not a move of {}; use `create` or one of: {}", at, on, ename, moves.join(", ")));
            }
        }
    }
    errs
}

/// `{letter}` where `letter` is a computed field: an expression (a rollup has
/// nothing to total when a record is created), not worked out from the number
/// itself, and readable by everyone who can read the number. It is read when
/// the number is given; if it is empty then, the write is refused.
fn check_computed(contract: &Value, edef: &Value, fname: &str, f: &str) -> Vec<String> {
    let mut errs = vec![];
    let Some(src) = edef.pointer(&format!("/computed/{}/expr", f)).and_then(|e| e.as_str()) else {
        return vec![format!("`{{{}}}`: a number can use a computed expression, not a rollup", f)];
    };
    // what it is worked out from, through other computed fields, must not include the number
    let (mut seen, mut todo) = (vec![f.to_string()], vec![src.to_string()]);
    while let Some(src) = todo.pop() {
        let Ok(ast) = keelson_expr::parse(&src) else { continue };
        for name in keelson_expr::references(&ast).0 {
            if name == fname {
                errs.push(format!("`{{{}}}` is worked out from `{}` itself", f, fname));
                return errs;
            }
            if !seen.contains(&name) {
                if let Some(e) = edef.pointer(&format!("/computed/{}/expr", name)).and_then(|e| e.as_str()) {
                    todo.push(e.to_string());
                }
                seen.push(name);
            }
        }
    }
    if let Some(role) = crate::access::lookup_leak(contract, edef, fname, &[f.to_string()]) {
        errs.push(format!("`{{{}}}` is not visible to everyone who can read `{}` ({} cannot read it), so the number would show it to them; give `{}` a `read` list that only allows people who can read `{}`", f, fname, role, fname, f));
    }
    errs
}

/// `{customer.code}`: every link on the way must always be filled (`required`
/// or a `default`), the value read must be a stored field that is too, and no
/// one who can read the number may be unable to read the linked value.
fn check_linked(contract: &Value, edef: &Value, fname: &str, fdef: &Value, f: &str) -> Vec<String> {
    let path: Vec<String> = f.split('.').map(String::from).collect();
    let target = match lookups::resolve(contract, edef, &path) {
        Ok(t) => t,
        Err(e) => return vec![e],
    };
    // a `code:` field is filled when its record is made and can never be emptied
    let filled = |d: &Value| d.get("required").and_then(|r| r.as_bool()) == Some(true) || d.get("default").is_some() || d.get("code").is_some();
    let mut errs = vec![];
    // the links on the way, then the value
    let mut def = edef;
    for seg in &path[..path.len() - 1] {
        let Some(link) = def.pointer(&format!("/fields/{}", seg)) else { break };
        if !filled(link) {
            errs.push(format!("`{{{}}}`: the link `{}` must be `required` (or have a `default`), or numbers would have a gap where it is empty", f, seg));
        }
        let Some(next) = lookups::ref_target(def, seg).and_then(|t| contract.pointer(&format!("/entities/{}", t))) else { break };
        def = next;
    }
    if target.computed {
        errs.push(format!("`{{{}}}`: a number can use a stored field of {}, not a computed one", f, target.entity));
    } else if is_numbered(target.def) {
        // numbered when created is always there; numbered by a move may not be yet
        if numbering(target.def).map(|(_, on)| on) != Some("create") {
            errs.push(format!("`{{{}}}`: `{}` of {} is numbered by a move, so it may still be empty", f, path[path.len() - 1], target.entity));
        }
    } else if !filled(target.def) {
        errs.push(format!("`{{{}}}`: `{}` of {} must be `required` (or have a `default`), or numbers would have a gap where it is empty", f, path[path.len() - 1], target.entity));
    }
    if let Some(role) = crate::access::lookup_leak(contract, edef, fname, &path) {
        errs.push(format!(
            "`{{{}}}` is not visible to everyone who can read `{}` ({} cannot read it), so the number would show it to them; give `{}` a `read` list that only allows people who can read {}.{}",
            f, fname, role, fname, target.entity, path[path.len() - 1]
        ));
    }
    let _ = fdef;
    errs
}

/// Can only people allowed to read `inner` read the number that contains it?
/// True when `inner` has no `read` list, or the number's `read` list is a
/// subset of it.
fn reads_within(number: &Value, inner: &Value) -> bool {
    let list = |d: &Value| d.get("read").and_then(|r| r.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).map(String::from).collect::<Vec<_>>());
    match (list(number), list(inner)) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(n), Some(i)) => !n.is_empty() && n.iter().all(|r| i.contains(r)),
    }
}

/// The workspace's date now (`app.timezone`), as `YYYY-MM-DD`.
fn today() -> String {
    let from_clock = keelson_engine::clock().and_then(|c| {
        let mut b = json!({});
        c.bind(&mut b);
        keelson_expr::parse("today()").and_then(|e| keelson_expr::eval(&e, &b)).ok()
    });
    match from_clock.as_ref().and_then(|v| v.as_str()) {
        Some(d) => d.to_string(),
        None => crate::now()[..10].to_string(),
    }
}

fn text_of(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// The pattern with everything but the counter filled in, and the counter's width.
/// `Err` names the field of a `{field|map:..}` part whose value the map does not give text for.
fn series(parts: &[Part], rec: &Map<String, Value>, date: &str) -> Result<(String, String, usize), String> {
    let (mut before, mut after, mut width, mut seen) = (String::new(), String::new(), 0, false);
    for p in parts {
        let s = match p {
            Part::Seq(w) => {
                width = *w;
                seen = true;
                continue;
            }
            Part::Text(t) => t.clone(),
            Part::Date(d) => match d.as_str() {
                "yyyy" => date[..4].to_string(),
                "yy" => date[2..4].to_string(),
                "mm" => date[5..7].to_string(),
                _ => date[8..10].to_string(),
            },
            Part::Field(f) => text_of(rec.get(f)),
            Part::Map(f, pairs) => {
                let v = text_of(rec.get(f));
                pairs.iter().find(|(k, _)| *k == v).map(|(_, t)| t.clone()).ok_or_else(|| f.clone())?
            }
        };
        if seen { after.push_str(&s) } else { before.push_str(&s) }
    }
    Ok((before, after, width))
}

fn is_empty(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null)) || v.and_then(|v| v.as_str()) == Some("")
}

/// Refuses a write that would set or change a numbered field itself: numbers
/// come only from their series. Sending the value it already has is fine.
pub fn protect(edef: &Value, old: Option<&Value>, rec: &Value) -> Result<(), ApiErr> {
    for (fname, fdef) in numbered(edef) {
        let before = old.and_then(|o| o.get(fname));
        let after = rec.get(fname);
        let same = before == after || (is_empty(before) && is_empty(after));
        if !same {
            let (_, on) = numbering(fdef).unwrap_or(("", "create"));
            let when = if on == "create" { "when the record is created".to_string() } else { format!("by {}", on) };
            return Err((403, "not_allowed", format!("{} is numbered automatically {}; it cannot be set or changed", label(fname, fdef), when), Some(fname.clone())));
        }
    }
    Ok(())
}

/// The numbered fields this write gives a number to: on create, or when `mv`
/// (the move this write makes) is the one named in `on`, and only while empty.
fn due_fields<'a>(edef: &'a Value, creating: bool, mv: Option<&Value>, data: &Map<String, Value>) -> Vec<(&'a String, &'a Value)> {
    let move_name = mv.and_then(|t| t.get("name")).and_then(|n| n.as_str());
    numbered(edef)
        .into_iter()
        .filter(|(fname, fdef)| {
            let (_, on) = numbering(fdef).unwrap_or(("", "create"));
            let due = if on == "create" { creating } else { move_name == Some(on) };
            due && is_empty(data.get(*fname))
        })
        .collect()
}

/// Does this write give any field a number?
pub fn due(edef: &Value, creating: bool, mv: Option<&Value>, data: &Map<String, Value>) -> bool {
    !due_fields(edef, creating, mv, data).is_empty()
}

/// Gives each numbered field that is due its next number: on create, or when
/// `mv` (the move this write makes) is the one named in `on`. Run inside the
/// write's transaction, after the rules, so a refused write uses nothing.
pub fn assign(db: &Connection, contract: &Value, ent: &str, edef: &Value, creating: bool, mv: Option<&Value>, data: &mut Map<String, Value>) -> Result<(), ApiErr> {
    fill(db, contract, ent, edef, creating, mv, data, true)
}

/// Fills each due numbered field with the number it would most likely get,
/// without taking it: for a dry run of what a write will show (a document
/// rendered before the number is taken, where a failed write cannot be undone).
pub fn preview(db: &Connection, contract: &Value, ent: &str, edef: &Value, creating: bool, mv: Option<&Value>, data: &mut Map<String, Value>) -> Result<(), ApiErr> {
    fill(db, contract, ent, edef, creating, mv, data, false)
}

#[allow(clippy::too_many_arguments)]
fn fill(db: &Connection, contract: &Value, ent: &str, edef: &Value, creating: bool, mv: Option<&Value>, data: &mut Map<String, Value>, take: bool) -> Result<(), ApiErr> {
    // every series first, so a part that refuses does so before any number is taken
    let mut due = vec![];
    for (fname, fdef) in due_fields(edef, creating, mv, data) {
        let (pattern, _) = numbering(fdef).unwrap_or(("", "create"));
        let parts = parse(pattern).map_err(|e| (500, "rule_error", e, Some(fname.clone())))?;
        // `{customer.code}`: the linked value as it is now, read once per number
        let mut values = data.clone();
        let loader = lookups::Loader::new(db, contract);
        for f in parts.iter().filter_map(Part::field) {
            if f.contains('.') {
                let path: Vec<String> = f.split('.').map(String::from).collect();
                values.insert(f.to_string(), loader.value(edef, &Value::Object(data.clone()), &path));
            } else if edef.pointer(&format!("/computed/{}", f)).is_some() && is_empty(values.get(f)) {
                // a computed part (`data` holds the values the rules worked out) with
                // no value would leave a gap: refused here, before any number is taken
                return Err((422, "rule_error", format!("{} cannot be given yet: `{}` has no value", label(fname, fdef), f), Some(fname.clone())));
            }
        }
        let (before, after, width) = series(&parts, &values, &today())
            .map_err(|f| (422, "rule_error", format!("{} cannot be given: the number has no text for this value of `{}`", label(fname, fdef), f), Some(fname.clone())))?;
        due.push((fname, before, after, width));
    }
    for (fname, before, after, width) in due {
        let key = format!("{}{{seq}}{}", before, after);
        // a number some record already holds (another series' text can look the
        // same, or values carried over from before) is skipped, not reused
        if !take {
            let last: i64 = db
                .query_row("SELECT last FROM _sequences WHERE entity = ?1 AND field = ?2 AND series = ?3", params![ent, fname, key], |r| r.get(0))
                .unwrap_or(0);
            data.insert(fname.clone(), json!(format!("{}{:0w$}{}", before, last + 1, after, w = width)));
            continue;
        }
        let mut tries = 0;
        let number = loop {
            let n: i64 = db
                .query_row(
                    "INSERT INTO _sequences (entity, field, series, last) VALUES (?1, ?2, ?3, 1) ON CONFLICT (entity, field, series) DO UPDATE SET last = _sequences.last + 1 RETURNING last",
                    params![ent, fname, key],
                    |r| r.get(0),
                )
                .map_err(|e| (500, "db_error", e.to_string(), None))?;
            let candidate = format!("{}{:0w$}{}", before, n, after, w = width);
            let taken: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM \"{}\" WHERE {} = ?1", ent, db.data_field(fname)), params![candidate], |r| r.get(0))
                .unwrap_or(0);
            tries += 1;
            if taken == 0 || tries >= 1000 {
                break candidate;
            }
        };
        data.insert(fname.clone(), json!(number));
    }
    Ok(())
}

/// Where an existing number sits in its field's pattern, for an import: the
/// series it belongs to, written as `list` shows it (`INV-2026-{seq}`), and its
/// counter. `field` gives the value of a `{field}` or `{link.field}` part for
/// this record; one it cannot give matches any text (for a `{field|map:..}`
/// part, any text of the map; one it gives, the text it maps to). Date parts match their
/// digits, whatever the date. `None` when the value does not follow the
/// pattern (a number from an older scheme), and then no series is touched.
pub fn locate(pattern: &str, value: &str, field: &dyn Fn(&str) -> Option<String>) -> Option<(String, i64)> {
    let parts = parse(pattern).ok()?;
    let mut seq = None;
    if !match_from(&parts, value, 0, field, &mut seq) {
        return None;
    }
    let (a, b) = seq?;
    let n: i64 = value[a..b].parse().ok().filter(|n| (1..=MAX_NEXT).contains(n))?;
    Some((format!("{}{{seq}}{}", &value[..a], &value[b..]), n))
}

fn match_from(parts: &[Part], s: &str, pos: usize, field: &dyn Fn(&str) -> Option<String>, seq: &mut Option<(usize, usize)>) -> bool {
    let Some(p) = parts.first() else { return pos == s.len() };
    let rest = &s[pos..];
    let next = |at: usize, seq: &mut Option<(usize, usize)>| match_from(&parts[1..], s, at, field, seq);
    match p {
        Part::Text(t) => rest.starts_with(t.as_str()) && next(pos + t.len(), seq),
        Part::Date(d) => {
            let n = if d == "yyyy" { 4 } else { 2 };
            rest.len() >= n && rest.as_bytes()[..n].iter().all(u8::is_ascii_digit) && next(pos + n, seq)
        }
        Part::Field(f) => match field(f).filter(|v| !v.is_empty()) {
            Some(v) => rest.starts_with(v.as_str()) && next(pos + v.len(), seq),
            None => (1..=rest.len()).filter(|end| rest.is_char_boundary(*end)).any(|end| next(pos + end, seq)),
        },
        // the text the record's value maps to; with no value known, any text the map gives
        Part::Map(f, pairs) => {
            let known = field(f).filter(|v| !v.is_empty());
            let texts: Vec<&str> = match &known {
                Some(v) => pairs.iter().filter(|(k, _)| k == v).map(|(_, t)| t.as_str()).collect(),
                None => pairs.iter().map(|(_, t)| t.as_str()).collect(),
            };
            texts.into_iter().any(|t| rest.starts_with(t) && next(pos + t.len(), seq))
        }
        Part::Seq(w) => {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            for len in ((*w).max(1)..=digits).rev() {
                if next(pos + len, seq) {
                    *seq = Some((pos, pos + len));
                    return true;
                }
            }
            false
        }
    }
}

/// Every series in use: `{ items: [{ entity, field, series, last }] }`.
pub fn list(db: &Connection) -> Value {
    let mut items = vec![];
    if let Ok(mut st) = db.prepare("SELECT entity, field, series, last FROM _sequences ORDER BY entity, field, series") {
        if let Ok(rows) = st.query_map(params![], |r| Ok(json!({"entity": r.get::<_, String>(0)?, "field": r.get::<_, String>(1)?, "series": r.get::<_, String>(2)?, "last": r.get::<_, i64>(3)?}))) {
            items = rows.flatten().collect();
        }
    }
    json!({ "items": items })
}

/// Sets the number the next record of a series gets, e.g. to carry on from
/// another system. `series` is as `list` shows it (`INV-2026-{seq}`). Lowering
/// it below a number already given is refused, so no number is given twice.
pub fn set_next(db: &Connection, contract: &Value, actor: &Actor, ent: &str, field: &str, body: &Map<String, Value>) -> Result<Value, ApiErr> {
    let fdef = contract.pointer(&format!("/entities/{}/fields/{}", ent, field)).filter(|f| is_numbered(f));
    if fdef.is_none() {
        return Err((404, "not_found", format!("{}.{} is not a numbered field", ent, field), None));
    }
    let series = body.get("series").and_then(|s| s.as_str()).filter(|s| s.contains("{seq}")).ok_or((422, "invalid_series", "give `series` as listed by GET /api/v1/sequences, e.g. \"INV-2026-{seq}\"".to_string(), Some("series".into())))?;
    let next = body.get("next").and_then(|n| n.as_i64()).filter(|n| (1..=MAX_NEXT).contains(n)).ok_or((422, "invalid_next", format!("`next` must be a whole number from 1 to {}", MAX_NEXT), Some("next".into())))?;
    db.transaction(|| {
        let last: Option<i64> = db.query_row("SELECT last FROM _sequences WHERE entity = ?1 AND field = ?2 AND series = ?3", params![ent, field, series], |r| r.get(0)).ok();
        if let Some(l) = last.filter(|l| next <= *l) {
            return Err((409, "already_used", format!("{} has already been given in this series; the next number must be above it", l), Some("next".to_string())));
        }
        db.execute(
            "INSERT INTO _sequences (entity, field, series, last) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (entity, field, series) DO UPDATE SET last = ?4",
            params![ent, field, series, next - 1],
        )
        .map_err(|e| (500, "db_error", e.to_string(), None))?;
        Ok(())
    })
    .map_err(|e| (500, "db_error", e.to_string(), None))??;
    crate::audit(db, ent, field, &format!("numbering: next in {} set to {} by {}", series, next, actor.name));
    Ok(json!({"entity": ent, "field": field, "series": series, "next": next}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_parse_and_fill() {
        let parts = parse("INV-{yyyy}-{branch}-{seq:4}/{mm}").unwrap();
        let rec: Map<String, Value> = serde_json::from_value(json!({"branch": "KL"})).unwrap();
        assert_eq!(series(&parts, &rec, "2026-11-30"), Ok(("INV-2026-KL-".to_string(), "/11".to_string(), 4)));
        assert_eq!(parse("Q{seq}").unwrap(), vec![Part::Text("Q".into()), Part::Seq(0)]);
        assert!(parse("INV-{yyyy}").unwrap_err().contains("exactly once"));
        assert!(parse("{seq}{seq}").unwrap_err().contains("exactly once"));
        assert!(parse("{seq:0}").unwrap_err().contains("N from 1 to 12"));
        assert!(parse("{seq").unwrap_err().contains("closing"));
        assert!(parse("{a-b}{seq}").unwrap_err().contains("not a known part"));
        assert!(parse("{a.}{seq}").unwrap_err().contains("not a known part"));
        assert_eq!(parse("{customer.code}-{seq}").unwrap()[0], Part::Field("customer.code".into()));
    }

    #[test]
    fn a_map_part_gives_text_for_a_value() {
        let parts = parse("{kind|map:INVOICE=I, CREDIT_NOTE=C,PROFORMA=}-{yyyy}-{seq:4}").unwrap();
        assert_eq!(parts[0], Part::Map("kind".into(), vec![("INVOICE".into(), "I".into()), ("CREDIT_NOTE".into(), "C".into()), ("PROFORMA".into(), "".into())]));
        let rec = |k: &str| serde_json::from_value::<Map<String, Value>>(json!({"kind": k})).unwrap();
        assert_eq!(series(&parts, &rec("CREDIT_NOTE"), "2026-11-30"), Ok(("C-2026-".to_string(), "".to_string(), 4)));
        assert_eq!(series(&parts, &rec("PROFORMA"), "2026-11-30"), Ok(("-2026-".to_string(), "".to_string(), 4)), "a value may map to no text");
        assert_eq!(series(&parts, &rec("DEBIT_NOTE"), "2026-11-30"), Err("kind".to_string()), "a value with no text refuses");
        assert!(parse("{kind|map:}{seq}").unwrap_err().contains("write a map as"));
        assert!(parse("{kind|map:A=1,A=2}{seq}").unwrap_err().contains("mapped twice"));
        assert!(parse("{kind|upper}{seq}").unwrap_err().contains("write a map as"));
        assert_eq!(parse("{customer.kind|map:A=x}{seq}").unwrap()[0], Part::Map("customer.kind".into(), vec![("A".into(), "x".into())]));
        // locate: the record's own value, or any text of the map when it is not known
        let none = |_: &str| None;
        let credit = |f: &str| (f == "kind").then(|| "CREDIT_NOTE".to_string());
        assert_eq!(locate("{kind|map:INVOICE=I,CREDIT_NOTE=C}-{yyyy}-{seq:4}", "C-2025-0042", &none), Some(("C-2025-{seq}".to_string(), 42)));
        assert_eq!(locate("{kind|map:INVOICE=I,CREDIT_NOTE=C}-{yyyy}-{seq:4}", "C-2025-0042", &credit), Some(("C-2025-{seq}".to_string(), 42)));
        assert_eq!(locate("{kind|map:INVOICE=I,CREDIT_NOTE=C}-{yyyy}-{seq:4}", "I-2025-0042", &credit), None, "the record's own value must match");
        assert_eq!(locate("{kind|map:INVOICE=I,CREDIT_NOTE=C}-{yyyy}-{seq:4}", "X-2025-0042", &none), None);
    }

    #[test]
    fn computed_and_mapped_parts_are_checked() {
        let c = |pattern: &str, extra: Value| {
            let mut e = json!({"fields": {"number": {"type": "text", "numbering": {"pattern": pattern}}, "kind": {"type": "enum", "values": ["INVOICE", "CREDIT_NOTE"], "required": true}, "secret": {"type": "text", "read": ["boss"]}},
                "computed": {"letter": {"type": "text", "expr": "if(kind == 'INVOICE', 'I', 'C')"}, "lines": {"type": "number", "rollup": {"entity": "Invoice", "via": "x", "op": "count"}},
                    "loop": {"type": "text", "expr": "letter + number"}, "via_loop": {"type": "text", "expr": "loop"}, "peek": {"type": "text", "expr": "secret"}}});
            if let (Some(o), Some(x)) = (e.as_object_mut(), extra.as_object()) {
                for (k, v) in x {
                    o.insert(k.clone(), v.clone());
                }
            }
            check(&json!({"roles": {"boss": {"title": "Boss"}}, "entities": {"Invoice": e}})).join("\n")
        };
        assert_eq!(c("{letter}-{seq}", json!({})), "");
        assert_eq!(c("{kind|map:INVOICE=I,CREDIT_NOTE=C}-{seq}", json!({})), "");
        assert!(c("{kind|map:INVOICE=I}-{seq}", json!({})).contains("gives no text for `CREDIT_NOTE`"));
        assert!(c("{kind|map:INVOICE=I,CREDIT_NOTE=C,DEBIT=D}-{seq}", json!({})).contains("maps `DEBIT`, which is not a value"));
        assert!(c("{lines}-{seq}", json!({})).contains("not a rollup"));
        assert!(c("{via_loop}-{seq}", json!({})).contains("worked out from `number` itself"));
        assert!(c("{peek}-{seq}", json!({})).contains("not visible to everyone"));
        assert!(c("{letter|map:I=INV,C=CN}-{seq}", json!({})).is_empty(), "a computed value can be mapped too");
    }

    #[test]
    fn numbers_are_located_in_their_series() {
        let none = |_: &str| None;
        assert_eq!(locate("Q-{yyyy}-{seq:4}", "Q-2025-0042", &none), Some(("Q-2025-{seq}".to_string(), 42)));
        assert_eq!(locate("Q-{yyyy}-{seq:4}", "Q-2025-12345", &none), Some(("Q-2025-{seq}".to_string(), 12345)));
        assert_eq!(locate("Q-{yyyy}-{seq:4}", "QT/2025/42", &none), None, "an older scheme is left alone");
        assert_eq!(locate("Q-{yyyy}-{seq:4}", "Q-2025-0000", &none), None);
        let branch = |f: &str| (f == "branch").then(|| "KL".to_string());
        assert_eq!(locate("INV-{branch}-{yy}{mm}-{seq:3}", "INV-KL-2611-007", &branch), Some(("INV-KL-2611-{seq}".to_string(), 7)));
        assert_eq!(locate("INV-{branch}-{yy}{mm}-{seq:3}", "INV-PG-2611-007", &branch), None, "the record's own branch must match");
        // a value not known matches any text
        assert_eq!(locate("{customer.code}-Q{seq}/{yy}", "ABC-Q12/26", &none), Some(("ABC-Q{seq}/26".to_string(), 12)));
    }

    #[test]
    fn the_contract_is_checked() {
        let c = |num: Value, extra: Value| {
            let mut fields = json!({"number": {"type": "text", "numbering": num}, "branch": {"type": "text", "required": true}, "status": {"type": "enum", "values": ["Draft", "Issued"]}});
            if let (Some(f), Some(x)) = (fields.as_object_mut(), extra.as_object()) {
                for (k, v) in x {
                    f.insert(k.clone(), v.clone());
                }
            }
            check(&json!({"entities": {"Invoice": {"fields": fields, "lifecycle": {"field": "status", "transitions": [{"name": "issue", "from": ["Draft"], "to": "Issued"}]}}}})).join("\n")
        };
        assert_eq!(c(json!({"pattern": "INV-{yyyy}-{branch}-{seq:4}", "on": "issue"}), json!({})), "");
        assert!(c(json!({"pattern": "INV-{seq}", "on": "send"}), json!({})).contains("`send` is not a move"));
        assert!(c(json!({"pattern": "INV-{region}-{seq}"}), json!({})).contains("`{region}` is not a field"));
        assert!(c(json!({"pattern": "{number}-{seq}"}), json!({})).contains("cannot contain itself"));
        assert!(c(json!("INV"), json!({})).contains("must be a map"));
        assert!(c(json!({"pattern": "{seq}"}), json!({"number": {"type": "number", "numbering": {"pattern": "{seq}"}}})).contains("only a `text` field"));
        assert!(c(json!({"pattern": "{note}-{seq}"}), json!({"note": {"type": "text"}})).contains("must be `required`"));
        // a number must not show a field to people who may not read it
        let secret = json!({"cc": {"type": "text", "required": true, "read": ["finance"]}});
        assert!(c(json!({"pattern": "{cc}-{seq}"}), secret.clone()).contains("may be read only by some roles"));
        let mut both = secret.clone();
        both["number"] = json!({"type": "text", "read": ["finance"], "numbering": {"pattern": "{cc}-{seq}"}});
        assert_eq!(c(json!({"pattern": "{cc}-{seq}"}), both), "");
    }
}
