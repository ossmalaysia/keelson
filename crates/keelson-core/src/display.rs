//! How an app is presented: names for people, the menu, list columns and the
//! lines a header is built with. All optional; none of it changes a rule.
//! `/api/v1/meta` (MCP `describe_app`) carries the result, so the built-in
//! UI, another front-end or an AI agent shows the same thing.
//!
//! ```yaml
//! entities:
//!   QuotationLine:
//!     title: Quotation line           # default: the name in words ("Quotation line")
//!     menu: false                     # not in the menu (edited inside its quotation)
//!   Quotation:
//!     menu: { group: Sales, order: 10 }
//!     list: [number, customer, status, total]   # the list's columns
//! ```
//!
//! In `/meta`, every entity has `title`, `menu: { show, group, order }`,
//! `list` (the columns, or `null` for every field), and `parts` (the entities
//! whose `part_of` field points at it: `[{ entity, via }]`); every field and
//! computed value has `title` (its `label`, or its name in words). Names a
//! person may not read are left out of `list` and `parts`.
use serde_json::{json, Map, Value};

/// A name in words: `created_by` → `Created by`, `QuotationLine` → `Quotation line`.
/// A word all in capitals stays so (`SST_rate` → `SST rate`).
pub fn humanise(name: &str) -> String {
    let mut words: Vec<String> = vec![];
    let mut cur = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' || c == '-' || c == ' ' {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        // a capital starts a word after a small letter or digit, or before a small letter in a run of capitals
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let next = chars.get(i + 1).copied();
        if c.is_uppercase() && !cur.is_empty() && (prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit()) || next.is_some_and(|n| n.is_lowercase()) && prev.is_some_and(|p| p.is_uppercase())) {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let caps = w.chars().count() > 1 && w.chars().all(|c| !c.is_lowercase());
            if caps {
                w.clone()
            } else if i == 0 {
                let mut cs = w.chars();
                cs.next().map(|f| f.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase()).unwrap_or_default()
            } else {
                w.to_lowercase()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Contract check for `title`, `menu` and `list` on each entity.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        if let Some(t) = edef.get("title") {
            if !t.as_str().is_some_and(|s| !s.trim().is_empty()) {
                errs.push(format!("{}.title: must be text, the name people see (e.g. \"Quotation line\")", ename));
            }
        }
        match edef.get("menu") {
            None | Some(Value::Bool(_)) => {}
            Some(Value::Object(o)) => {
                for k in o.keys() {
                    if k != "group" && k != "order" {
                        errs.push(format!("{}.menu: unknown option `{}` (use group, order; or `menu: false` to leave it out)", ename, k));
                    }
                }
                if let Some(g) = o.get("group") {
                    if !g.as_str().is_some_and(|s| !s.trim().is_empty()) {
                        errs.push(format!("{}.menu.group: must be text, the heading it is listed under", ename));
                    }
                }
                if let Some(n) = o.get("order") {
                    if !n.is_number() {
                        errs.push(format!("{}.menu.order: must be a number (lower comes first)", ename));
                    }
                }
            }
            Some(_) => errs.push(format!("{}.menu: must be `false` (not in the menu), `true`, or {{ group, order }}", ename)),
        }
        for (key, what, eg) in [("list", "columns to show", "[number, customer, status]"), ("form", "fields a form shows, in order", "[number, customer, status, notes]")] {
            let Some(l) = edef.get(key) else { continue };
            match l.as_array().filter(|a| !a.is_empty()) {
                None => errs.push(format!("{}.{}: must be a list of the {}, e.g. {}", ename, key, what, eg)),
                Some(cols) => {
                    let mut seen = vec![];
                    for c in cols {
                        match c.as_str() {
                            Some(n) if crate::declared(edef, n) => {
                                if seen.contains(&n) {
                                    errs.push(format!("{}.{}: `{}` is listed twice", ename, key, n));
                                }
                                seen.push(n);
                            }
                            Some(n) => errs.push(format!("{}.{}: `{}` is not a field of {}", ename, key, n, ename)),
                            None => errs.push(format!("{}.{}: each entry is a field name", ename, key)),
                        }
                    }
                    // a form must still be able to create a record: every required field
                    // without a default is on it
                    if key == "form" {
                        for (f, fd) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
                            let required = fd.get("required").and_then(|r| r.as_bool()) == Some(true);
                            if required && fd.get("default").is_none() && !crate::numbering::is_numbered(fd) && !seen.contains(&f.as_str()) {
                                errs.push(format!("{}.form: `{}` is required, so the form must show it", ename, f));
                            }
                        }
                    }
                }
            }
        }
    }
    errs
}

fn menu_of(edef: &Value) -> Value {
    match edef.get("menu") {
        Some(Value::Bool(false)) => json!({"show": false, "group": null, "order": null}),
        Some(Value::Object(o)) => json!({"show": true, "group": o.get("group").cloned().unwrap_or(Value::Null), "order": o.get("order").cloned().unwrap_or(Value::Null)}),
        _ => json!({"show": true, "group": null, "order": null}),
    }
}

/// Fills in the presentation of every entity in `meta` (the contract as one
/// person may know it, from `access::contract_for`), from `contract`.
pub fn annotate(contract: &Value, meta: &mut Value) {
    let Some(ents) = meta.get_mut("entities").and_then(|e| e.as_object_mut()) else { return };
    let names: Vec<String> = ents.keys().cloned().collect();
    // the parts of each entity, among those this person may know
    let mut parts: Map<String, Value> = Map::new();
    for child in &names {
        for (via, f) in ents[child].get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
            if f.get("type").and_then(|t| t.as_str()) == Some("ref") && f.get("part_of").and_then(|p| p.as_bool()) == Some(true) {
                if let Some(parent) = f.get("entity").and_then(|e| e.as_str()) {
                    let list = parts.entry(parent.to_string()).or_insert_with(|| json!([]));
                    list.as_array_mut().unwrap().push(json!({"entity": child, "via": via}));
                }
            }
        }
    }
    for name in names {
        let full = contract.get("entities").and_then(|e| e.get(&name)).cloned().unwrap_or(Value::Null);
        let e = ents.get_mut(&name).unwrap();
        let title = full.get("title").and_then(|t| t.as_str()).map(String::from).unwrap_or_else(|| humanise(&name));
        e["title"] = json!(title);
        e["menu"] = menu_of(&full);
        for part in ["fields", "computed"] {
            for (k, d) in e.get_mut(part).and_then(|f| f.as_object_mut()).into_iter().flatten() {
                let t = d.get("label").and_then(|l| l.as_str()).filter(|l| !l.is_empty()).map(String::from).unwrap_or_else(|| humanise(k));
                d["title"] = json!(t);
            }
        }
        // only the columns this person may read
        let list = full.get("list").and_then(|l| l.as_array()).map(|cols| {
            cols.iter().filter_map(|c| c.as_str()).filter(|c| crate::META.contains(c) || crate::declared(e, c)).map(|c| json!(c)).collect::<Vec<_>>()
        });
        e["list"] = json!(list);
        // the form's fields, in order (a move's `inputs` are shown when the move is picked)
        let form = full.get("form").and_then(|l| l.as_array()).map(|cols| {
            cols.iter().filter_map(|c| c.as_str()).filter(|c| crate::declared(e, c)).map(|c| json!(c)).collect::<Vec<_>>()
        });
        e["form"] = json!(form);
        e["parts"] = parts.remove(&name).unwrap_or_else(|| json!([]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_words() {
        assert_eq!(humanise("created_by"), "Created by");
        assert_eq!(humanise("QuotationLine"), "Quotation line");
        assert_eq!(humanise("SST_rate"), "SST rate");
        assert_eq!(humanise("display_total"), "Display total");
        assert_eq!(humanise("PDFExport"), "PDF export");
        assert_eq!(humanise("id"), "Id");
        assert_eq!(humanise("line2_total"), "Line2 total");
    }

    #[test]
    fn the_check_names_what_is_wrong() {
        let c = |extra: Value| {
            let mut e = json!({"fields": {"name": {"type": "text"}}, "computed": {"n": {"type": "number", "expr": "1"}}});
            for (k, v) in extra.as_object().unwrap() {
                e[k] = v.clone();
            }
            check(&json!({"entities": {"A": e}})).join("\n")
        };
        assert_eq!(c(json!({"title": "A thing", "menu": {"group": "Sales", "order": 2}, "list": ["name", "n", "id"]})), "");
        assert_eq!(c(json!({"menu": false})), "");
        assert!(c(json!({"title": ""})).contains("A.title"));
        assert!(c(json!({"menu": "Sales"})).contains("A.menu: must be"));
        assert!(c(json!({"menu": {"groups": "x"}})).contains("unknown option `groups`"));
        assert!(c(json!({"menu": {"order": "first"}})).contains("menu.order"));
        assert!(c(json!({"list": ["nme"]})).contains("`nme` is not a field of A"));
        assert!(c(json!({"list": ["name", "name"]})).contains("listed twice"));
        assert!(c(json!({"list": []})).contains("A.list: must be"));
        assert_eq!(c(json!({"form": ["name", "n"]})), "");
        assert!(c(json!({"form": ["nme"]})).contains("A.form: `nme` is not a field of A"));
        let req = check(&json!({"entities": {"A": {"fields": {"name": {"type": "text", "required": true}, "note": {"type": "text"}}, "form": ["note"]}}})).join("\n");
        assert!(req.contains("A.form: `name` is required, so the form must show it"), "{}", req);
    }
}
