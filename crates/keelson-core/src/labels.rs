//! Record labels: what a record is called where another record points at it.
//!
//! ```yaml
//! entities:
//!   Customer:
//!     label: company_name            # one field
//!   Product:
//!     label: "{code} {name}"         # or a text with {field} placeholders
//! ```
//!
//! - `label` names one stored field, or is a text with `{field}`
//!   placeholders (and the formats documents use: `{date|DD/MM/YYYY}`,
//!   `{name|upper}`, `{x|or:TEXT}`). Only the entity's own stored fields (and
//!   `id`): no computed values, no `ref` (an id is no name) and no `file`.
//!   Labelling a page of records is then one read per entity it points at,
//!   with no totals or lookups worked out.
//! - Without `label`, the first required `text` field names the record, then
//!   a field called `title` or `name`, then a numbered field; an entity with
//!   none of these has no label and is shown by its id.
//! - A label is given only to someone who may read the record and every
//!   field the label is made from; anyone else gets no label (and sees the
//!   id), never a label with parts missing.
//! - `GET /api/v1/records/{Entity}?labels=1` adds `_labels: { Entity: { id:
//!   label } }` for the records listed and for every record their `ref`
//!   fields point at, read only for the ids on the page; on one record
//!   (`GET .../{id}?labels=1`) the same for it. MCP `list_records` and
//!   `get_record` take `labels: true`.
use crate::auth::Actor;
use crate::{access, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Ids read in one query (the Cloudflare D1 limit on bound values is 100).
const CHUNK: usize = 100;

const TEXT_LIKE: [&str; 4] = ["text", "email", "phone", "url"];

fn field_type<'a>(edef: &'a Value, name: &str) -> Option<&'a str> {
    edef.get("fields")?.get(name)?.get("type")?.as_str()
}

/// The field a record is named by when the contract gives no `label`.
fn default_field(edef: &Value) -> Option<String> {
    let fields = edef.get("fields")?.as_object()?;
    let required_text = fields.iter().find(|(_, d)| d.get("type").and_then(|t| t.as_str()) == Some("text") && d.get("required").and_then(|r| r.as_bool()) == Some(true));
    if let Some((k, _)) = required_text {
        return Some(k.clone());
    }
    for k in ["title", "name"] {
        if field_type(edef, k).is_some_and(|t| TEXT_LIKE.contains(&t)) {
            return Some(k.to_string());
        }
    }
    fields.iter().find(|(_, d)| d.get("numbering").is_some()).map(|(k, _)| k.clone())
}

/// The label of an entity as a text with `{field}` placeholders: its own
/// `label`, or the default. `None`: its records have no label.
pub fn template(edef: &Value) -> Option<String> {
    match edef.get("label").and_then(|l| l.as_str()) {
        Some(l) if l.contains('{') => Some(l.to_string()),
        Some(l) if !l.trim().is_empty() => Some(format!("{{{}}}", l.trim())),
        _ => default_field(edef).map(|f| format!("{{{}}}", f)),
    }
}

/// The fields a label is made from.
pub fn fields_of(template: &str) -> BTreeSet<String> {
    crate::blocks::placeholders(template).into_iter().map(|(n, _)| n).collect()
}

/// Contract check: each entity's `label`.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        let Some(l) = edef.get("label") else { continue };
        let at = format!("{}.label", ename);
        let Some(s) = l.as_str().filter(|s| !s.trim().is_empty()) else {
            errs.push(format!("{}: must be a field name such as `name`, or a text with {{field}} placeholders such as \"{{code}} {{name}}\"", at));
            continue;
        };
        let t = template(edef).unwrap_or_default();
        let names = crate::blocks::placeholders(&t);
        if names.is_empty() {
            errs.push(format!("{}: \"{}\" names no field; use a field name, or {{field}} placeholders such as \"{{code}} {{name}}\"", at, s));
        }
        for (name, fmt) in names {
            if name == "id" {
                continue;
            }
            match field_type(edef, &name) {
                Some("ref") => errs.push(format!("{}: `{}` is a link (its value is an id, not a name); name a field of {} itself", at, name, ename)),
                Some("file") => errs.push(format!("{}: `{}` is a file field; a label is made from text, numbers, dates and choices", at, name)),
                Some(_) => {}
                None if edef.get("computed").and_then(|c| c.get(&name)).is_some() => {
                    errs.push(format!("{}: `{}` is worked out (computed), and a label is made only from stored fields so a list can name the records it points at in one read", at, name))
                }
                None => errs.push(format!("{}: `{}` is not a field of {}", at, name, ename)),
            }
            if let Some(f) = fmt {
                if !crate::blocks::format_ok(&f) {
                    errs.push(format!("{}: `{{{}|{}}}`: unknown format; use {}", at, name, f, crate::blocks::FORMATS_HELP));
                }
            }
        }
    }
    errs
}

/// The label of one record, filled in from its values. `None` when every
/// field it is made from is empty.
pub fn of(template: &str, rec: &Value) -> Option<String> {
    let doc = Value::Null;
    let lines = crate::blocks::fill(template, &crate::blocks::Ctx { record: rec, doc: &doc, line: None })?;
    let s = lines.iter().map(crate::blocks::plain).collect::<Vec<_>>().join(" ");
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (!s.is_empty()).then_some(s)
}

/// The template this person may be given for an entity: `None` when the
/// entity has no label or they may not read a field it is made from.
pub fn template_for(contract: &Value, edef: &Value, actor: &Actor) -> Option<String> {
    let t = template(edef)?;
    let hide = access::hidden(contract, edef, actor);
    fields_of(&t).iter().all(|f| !hide.contains(f)).then_some(t)
}

/// Records of `ent` by id, read in chunks: only the ids asked for.
fn read_ids(db: &Connection, ent: &str, ids: &[String]) -> Vec<Value> {
    let mut out = vec![];
    for chunk in ids.chunks(CHUNK) {
        let marks: Vec<String> = (1..=chunk.len()).map(|i| format!("?{}", i)).collect();
        let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE id IN ({})", ent, marks.join(", "));
        let Ok(mut st) = db.prepare(&sql) else { continue };
        let params: Vec<crate::db::Param> = chunk.iter().map(|i| crate::db::ToParam::to_param(i)).collect();
        if let Ok(rows) = st.query_map(params, |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))) {
            out.extend(rows.flatten());
        }
    }
    out
}

/// `{ Entity: { id: label } }` for `items` (records of `ent` as this person
/// gets them) and for every record their `ref` fields point at. Only the
/// records the person may read, and only for entities whose label fields
/// they may all read.
pub fn for_items(db: &Connection, contract: &Value, actor: &Actor, ent: &str, edef: &Value, items: &[Value], only_refs: Option<&BTreeSet<String>>) -> Value {
    let mut out: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    if let Some(t) = template_for(contract, edef, actor) {
        let own = out.entry(ent.to_string()).or_default();
        for r in items {
            if let (Some(id), Some(l)) = (r.get("id").and_then(|i| i.as_str()), of(&t, r)) {
                own.insert(id.to_string(), json!(l));
            }
        }
    }
    // the ids each entity is pointed at by, from the fields this person may read
    let hide = access::hidden(contract, edef, actor);
    let mut wanted: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (fname, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if fdef.get("type").and_then(|t| t.as_str()) != Some("ref") || hide.contains(fname) || only_refs.is_some_and(|s| !s.contains(fname)) {
            continue;
        }
        let Some(target) = fdef.get("entity").and_then(|e| e.as_str()) else { continue };
        for r in items {
            if let Some(id) = r.get(fname).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                wanted.entry(target.to_string()).or_default().insert(id.to_string());
            }
        }
    }
    for (target, ids) in wanted {
        let Some(tdef) = contract.get("entities").and_then(|e| e.get(&target)) else { continue };
        let Some(t) = template_for(contract, tdef, actor) else { continue };
        if !access::may_ever(contract, tdef, actor, "read") {
            continue;
        }
        let known = out.entry(target.clone()).or_default();
        let ids: Vec<String> = ids.into_iter().filter(|i| !known.contains_key(i)).collect();
        // a record is named only if this person may read it, links its access rules read included
        let links = access::Links::new(db, contract);
        for r in access::readable(&links, tdef, actor, read_ids(db, &target, &ids)) {
            if let (Some(id), Some(l)) = (r.get("id").and_then(|i| i.as_str()), of(&t, &r)) {
                known.insert(id.to_string(), json!(l));
            }
        }
    }
    out.retain(|_, m| !m.is_empty());
    json!(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_first_required_text_then_title_or_name_then_a_number() {
        let e = |f: Value| json!({"fields": f});
        assert_eq!(template(&e(json!({"code": {"type": "text"}, "company_name": {"type": "text", "required": true}, "name": {"type": "text"}}))).as_deref(), Some("{company_name}"));
        assert_eq!(template(&e(json!({"customer": {"type": "ref", "entity": "C", "required": true}, "name": {"type": "text"}}))).as_deref(), Some("{name}"));
        assert_eq!(template(&e(json!({"number": {"type": "text", "numbering": {"pattern": "Q-{seq}"}}, "amount": {"type": "money"}}))).as_deref(), Some("{number}"));
        assert_eq!(template(&e(json!({"amount": {"type": "money"}}))), None);
        assert_eq!(template(&json!({"label": "code", "fields": {}})).as_deref(), Some("{code}"));
        assert_eq!(template(&json!({"label": "{code} {name}", "fields": {}})).as_deref(), Some("{code} {name}"));
    }

    #[test]
    fn a_label_is_filled_in_and_empty_parts_close_up() {
        assert_eq!(of("{code} {name}", &json!({"code": "C-1", "name": "Happy Client"})).as_deref(), Some("C-1 Happy Client"));
        assert_eq!(of("{code} {name}", &json!({"code": null, "name": "Happy"})).as_deref(), Some("Happy"));
        assert_eq!(of("{name}", &json!({"name": ""})), None);
        assert_eq!(of("{name|upper}", &json!({"name": "a"})).as_deref(), Some("A"));
    }

    #[test]
    fn the_contract_check_names_what_is_wrong() {
        let c = |label: Value| json!({"entities": {"C": {"label": label, "fields": {"name": {"type": "text"}, "boss": {"type": "ref", "entity": "C"}, "logo": {"type": "file"}}, "computed": {"n2": {"type": "text", "expr": "name"}}}}});
        let errs = |l: Value| check(&c(l)).join("\n");
        assert_eq!(errs(json!("name")), "");
        assert_eq!(errs(json!("{id}: {name|upper}")), "");
        assert!(errs(json!("nme")).contains("`nme` is not a field of C"));
        assert!(errs(json!("boss")).contains("is a link"));
        assert!(errs(json!("logo")).contains("is a file field"));
        assert!(errs(json!("n2")).contains("is worked out"));
        assert!(errs(json!("{name|fancy}")).contains("unknown format"));
        assert!(errs(json!(3)).contains("must be a field name"));
    }
}
