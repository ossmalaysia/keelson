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
//! Two more options shape the lists on small screens and the page length:
//!
//! ```yaml
//!   Quotation:
//!     page_size: 25                   # records per page (1 to 200); default 25, 20 on a phone
//!     card:                           # a record in a phone's list: one compact card
//!       title: number                 # default: the record's name (`label`)
//!       subtitle: [customer, deal]    # one or two fields, on one line under the title
//!       amount: display_total         # a number or money value, on the right
//!       badge: status                 # a short value shown as a chip (a choice, yes/no ...)
//!       meta: [days_open, next_follow_up_at]  # one or two more fields, each with its label,
//!                                     # on a small line of their own; an empty one is left out
//! ```
//!
//! Without `card`, a front-end takes the record's name for the title, the next
//! one or two `list` columns for the subtitle, the first money column for the
//! amount and the first choice column for the badge, and no meta line. `/meta` gives `page_size`
//! (a number or `null`) and `card` (`{ title, subtitle: [..], amount, badge, meta: [..] }`
//! with only the names this person may read, or `null`).
//!
//! Menu groups can nest: `menu: { group: [Sales, Quotations] }` puts an
//! entity under Quotations inside Sales (a plain `group: Sales` is one level;
//! a `/` in a name is just a character). Siblings in the menu, entities and
//! groups alike, come lowest `order` first; a group's order is its own (from
//! `menu_groups`) or else the lowest order of anything inside it; without any
//! order, contract order, after those with one.
//!
//! ```yaml
//! menu_groups:                        # optional, by group name (at any level)
//!   Sales: { order: 1 }
//!   Settings: { title: Administration, order: 900 }
//! ```
//!
//! In `/meta`, every entity has `title`, `menu: { show, group, path, order }`,
//! `list` (the columns, or `null` for every field), and `parts` (the entities
//! whose `part_of` field points at it: `[{ entity, via }]`); every field and
//! computed value has `title` (its `label`, or its name in words). Names a
//! person may not read are left out of `list` and `parts`. `/meta` also has
//! `menu`: the menu as a tree, already in order, of only the entities this
//! person may know (`[{ entity, title } | { group, title, path, items }]`),
//! so every front-end shows the same menu without sorting it itself.
//! Each lifecycle move gets a `title` too (its own, or its name in words).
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
        // how a person fills a field in: `input: barcode` (scanned), on a text field
        for (fname, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
            let Some(i) = fdef.get("input") else { continue };
            if i.as_str() != Some("barcode") {
                errs.push(format!("{}.fields.{}.input: must be `barcode` (filled in by a scanner or the phone camera)", ename, fname));
            } else if fdef.get("type").and_then(|t| t.as_str()) != Some("text") {
                errs.push(format!("{}.fields.{}.input: `barcode` is for a text field (a scanned code is text, whatever it encodes)", ename, fname));
            }
        }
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
                    let ok = match g {
                        Value::String(s) => !s.trim().is_empty(),
                        Value::Array(a) => !a.is_empty() && a.len() <= MAX_DEPTH && a.iter().all(|x| x.as_str().is_some_and(|s| !s.trim().is_empty())),
                        _ => false,
                    };
                    if !ok {
                        errs.push(format!("{}.menu.group: must be the heading it is listed under (`group: Sales`), or a list of headings for groups inside groups, outermost first (`group: [Sales, Quotations]`, at most {} levels)", ename, MAX_DEPTH));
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
        if let Some(n) = edef.get("page_size") {
            if !n.as_u64().is_some_and(|n| (1..=MAX_PAGE_SIZE).contains(&n)) {
                errs.push(format!("{}.page_size: must be a whole number from 1 to {} (records per page; default 25, 20 on a phone)", ename, MAX_PAGE_SIZE));
            }
        }
        // the order a list starts in, when the person has not chosen one: `at` or `-at` (newest first)
        if let Some(s) = edef.get("sort") {
            let name = s.as_str().map(|s| s.strip_prefix('-').unwrap_or(s));
            let fdef = name.and_then(|n| edef.get("fields").and_then(|f| f.get(n)));
            match (name, fdef) {
                (Some("created_at" | "updated_at"), _) => {}
                (Some(_), Some(f)) if f.get("type").and_then(|t| t.as_str()) != Some("file") => {}
                (Some(n), Some(_)) => errs.push(format!("{}.sort: `{}` is a file field, which cannot be sorted on", ename, n)),
                // a computed value (a lookup such as a bin's code, a total): worked out for the list, then sorted
                (Some(n), None) if edef.get("computed").and_then(|c| c.get(n)).is_some() => {}
                (Some(n), None) => errs.push(format!("{}.sort: `{}` is not a field of {} (write a field's name, with `-` in front for the largest or newest first)", ename, n, ename)),
                (None, _) => errs.push(format!("{}.sort: must be a field's name, with `-` in front for the largest or newest first (for example `-at`)", ename)),
            }
        }
        if let Some(sections) = edef.get("sections") {
            sections_check(ename, edef, sections, &mut errs);
        }
        if let Some(c) = edef.get("card") {
            card_check(ename, edef, c, &mut errs);
        }
        if let Some(v) = edef.get("search") {
            if !v.is_boolean() {
                errs.push(format!("{}.search: must be true (found by the search across the app) or false (left out of it)", ename));
            }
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
    // the groups' own titles and order
    match contract.get("menu_groups") {
        None => {}
        Some(Value::Object(gs)) => {
            let used: Vec<String> = contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten().filter_map(|(_, d)| menu_path(d)).flatten().collect();
            for (g, d) in gs {
                let at = format!("menu_groups.{}", g);
                if !used.contains(g) {
                    errs.push(format!("{}: no entity is listed under `{}` (menu: {{ group: {} }})", at, g, g));
                }
                match d.as_object() {
                    None => errs.push(format!("{}: must be {{ title, order }}", at)),
                    Some(o) => {
                        for k in o.keys() {
                            if k != "title" && k != "order" {
                                errs.push(format!("{}: unknown option `{}` (use title, order)", at, k));
                            }
                        }
                        if o.get("title").is_some_and(|t| !t.as_str().is_some_and(|s| !s.trim().is_empty())) {
                            errs.push(format!("{}.title: must be text, the heading people see", at));
                        }
                        if o.get("order").is_some_and(|n| !n.is_number()) {
                            errs.push(format!("{}.order: must be a number (lower comes first)", at));
                        }
                    }
                }
            }
        }
        Some(_) => errs.push("menu_groups: must be a map of group name to { title, order }".to_string()),
    }
    errs
}

fn sections_check(ename: &str, edef: &Value, sections: &Value, errs: &mut Vec<String>) {
    let Some(sections) = sections.as_array() else {
        errs.push(format!("{}.sections: must be a list", ename));
        return;
    };
    let mut titles = vec![];
    let mut seen = vec![];
    for section in sections {
        let Some(o) = section.as_object() else {
            errs.push(format!("{}.sections: each section must be an object", ename));
            continue;
        };
        for k in o.keys() {
            if !["title", "fields", "folded"].contains(&k.as_str()) {
                errs.push(format!("{}.sections: unknown option `{}` (use title, fields, folded)", ename, k));
            }
        }
        match o.get("title").and_then(|t| t.as_str()).filter(|t| !t.trim().is_empty()) {
            Some(title) => {
                if titles.contains(&title) {
                    errs.push(format!("{}.sections: titles must be unique (`{}`)", ename, title));
                }
                titles.push(title);
            }
            None => errs.push(format!("{}.sections: title must be non-blank text", ename)),
        }
        if o.get("folded").is_some_and(|v| !v.is_boolean()) {
            errs.push(format!("{}.sections: folded must be true or false", ename));
        }
        let Some(fields) = o.get("fields").and_then(|f| f.as_array()).filter(|f| !f.is_empty()) else {
            errs.push(format!("{}.sections: fields must be a non-empty list", ename));
            continue;
        };
        for field in fields {
            match field.as_str() {
                Some(n) if crate::declared(edef, n) => {
                    if seen.contains(&n) {
                        errs.push(format!("{}.sections: `{}` is in two sections", ename, n));
                    }
                    seen.push(n);
                }
                Some(n) => errs.push(format!("{}.sections: `{}` is not a field of {}", ename, n, ename)),
                None => errs.push(format!("{}.sections: each entry is a field name", ename)),
            }
        }
    }
}

/// The most records one page of a list may hold.
pub const MAX_PAGE_SIZE: u64 = 200;

const CARD_KEYS: [&str; 5] = ["title", "subtitle", "amount", "badge", "meta"];

fn field_type<'a>(edef: &'a Value, n: &str) -> Option<&'a str> {
    edef.get("fields").and_then(|f| f.get(n)).or_else(|| edef.get("computed").and_then(|f| f.get(n))).and_then(|f| f.get("type")).and_then(|t| t.as_str())
}

fn card_check(ename: &str, edef: &Value, c: &Value, errs: &mut Vec<String>) {
    let Some(o) = c.as_object() else {
        errs.push(format!("{}.card: must be {{ title, subtitle, amount, badge, meta }}, each naming a field (e.g. {{ subtitle: [customer], amount: total, badge: status, meta: [days_open] }})", ename));
        return;
    };
    for k in o.keys() {
        if !CARD_KEYS.contains(&k.as_str()) {
            errs.push(format!("{}.card: unknown option `{}` (use title, subtitle, amount, badge, meta)", ename, k));
        }
    }
    for (k, v) in o {
        let names: Vec<&Value> = match (k.as_str(), v) {
            (list @ ("subtitle" | "meta"), Value::Array(a)) => {
                if a.is_empty() || a.len() > 2 {
                    errs.push(format!("{}.card.{}: one or two fields", ename, list));
                }
                a.iter().collect()
            }
            _ => vec![v],
        };
        for n in names {
            match n.as_str() {
                None => errs.push(format!("{}.card.{}: must be a field name", ename, k)),
                Some(n) if !crate::declared(edef, n) => errs.push(format!("{}.card.{}: `{}` is not a field of {}", ename, k, n, ename)),
                Some(n) => {
                    let t = field_type(edef, n);
                    if k == "amount" && !matches!(t, Some("money") | Some("number")) {
                        errs.push(format!("{}.card.amount: `{}` must be a money or number value", ename, n));
                    }
                    if t == Some("file") {
                        errs.push(format!("{}.card.{}: `{}` is a file, which a card cannot show", ename, k, n));
                    }
                }
            }
        }
    }
}

/// `card`, as `/meta` gives it: only names this person may read; `None` when there is no `card`.
fn card_of(full: &Value, readable: &dyn Fn(&str) -> bool) -> Value {
    let Some(o) = full.get("card").and_then(|c| c.as_object()) else { return Value::Null };
    let one = |k: &str| o.get(k).and_then(|v| v.as_str()).filter(|n| readable(n)).map(|n| json!(n)).unwrap_or(Value::Null);
    let many = |k: &str| -> Vec<Value> {
        let names: Vec<&str> = match o.get(k) {
            Some(Value::String(s)) => vec![s.as_str()],
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).collect(),
            _ => vec![],
        };
        names.into_iter().filter(|n| readable(n)).map(|n| json!(n)).collect()
    };
    json!({"title": one("title"), "subtitle": many("subtitle"), "amount": one("amount"), "badge": one("badge"), "meta": many("meta")})
}

/// The fields a compact summary of a record carries (MCP `list_records` without
/// `fields`): the card's title, subtitle, amount (and `currency` beside a money
/// amount), badge and meta, plus the name (`label`) fields, only those this person
/// may read. `None` when the entity has no `card`.
pub fn card_fields(edef: &Value, readable: &dyn Fn(&str) -> bool) -> Option<Vec<String>> {
    let c = card_of(edef, readable);
    if c.is_null() { return None; }
    let mut out: Vec<String> = vec![];
    let mut add = |n: &str| if readable(n) && crate::declared(edef, n) && !out.iter().any(|x| x == n) { out.push(n.to_string()) };
    match edef.get("label").and_then(Value::as_str) {
        Some(l) if l.contains('{') => for part in l.split('{').skip(1) {
            let name: String = part.chars().take_while(|ch| ch.is_alphanumeric() || *ch == '_').collect();
            add(&name);
        },
        Some(l) => add(l.trim()),
        None => {}
    }
    for k in ["title", "amount", "badge"] {
        if let Some(n) = c[k].as_str() { add(n); }
    }
    for k in ["subtitle", "meta"] {
        for n in c[k].as_array().into_iter().flatten().filter_map(Value::as_str) { add(n); }
    }
    if c["amount"].as_str().is_some_and(|n| field_type(edef, n) == Some("money")) { add("currency"); }
    Some(out)
}

/// Groups inside groups, at most this deep.
pub const MAX_DEPTH: usize = 4;

/// Where an entity sits in the menu: `None` when it is left out of it, `[]`
/// at the top, `[Sales, Quotations]` inside Quotations inside Sales.
pub fn menu_path(edef: &Value) -> Option<Vec<String>> {
    match edef.get("menu") {
        Some(Value::Bool(false)) => None,
        Some(Value::Object(o)) => Some(match o.get("group") {
            Some(Value::String(s)) => vec![s.trim().to_string()],
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).map(|s| s.trim().to_string()).collect(),
            _ => vec![],
        }),
        _ => Some(vec![]),
    }
}

fn menu_order(edef: &Value) -> Option<f64> {
    edef.get("menu").and_then(|m| m.get("order")).and_then(|o| o.as_f64())
}

fn menu_of(edef: &Value) -> Value {
    match menu_path(edef) {
        None => json!({"show": false, "group": null, "path": [], "order": null}),
        // `group` stays one text (the levels joined) for front-ends that know only one level
        Some(p) => json!({"show": true, "group": if p.is_empty() { Value::Null } else { json!(p.join(" / ")) }, "path": p, "order": edef.get("menu").and_then(|m| m.get("order")).cloned().unwrap_or(Value::Null)}),
    }
}

/// (entity, menu path, order, contract position)
type Member = (String, Vec<String>, Option<f64>, usize);

/// The menu as a tree in the order it is shown, of the entities in `known`
/// (those this person may know) that are in the menu. Empty groups are left
/// out, so a menu does not name a group it has nothing in.
pub fn menu_tree(contract: &Value, known: &[String]) -> Value {
    let members: Vec<Member> = contract
        .get("entities")
        .and_then(|e| e.as_object())
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, (n, _))| known.contains(n))
        .filter_map(|(i, (n, d))| menu_path(d).map(|p| (n.clone(), p, menu_order(d), i)))
        .collect();
    let refs: Vec<&Member> = members.iter().collect();
    Value::Array(level(contract, &[], &refs).into_iter().map(|x| x.2).collect())
}

/// The entities in menu order (for anything else listed the way the menu is).
pub fn menu_sequence(contract: &Value, known: &[String]) -> Vec<String> {
    fn walk(items: &Value, out: &mut Vec<String>) {
        for it in items.as_array().into_iter().flatten() {
            if let Some(e) = it.get("entity").and_then(|e| e.as_str()) {
                out.push(e.to_string());
            }
            if let Some(i) = it.get("items") {
                walk(i, out);
            }
        }
    }
    let mut out = vec![];
    walk(&menu_tree(contract, known), &mut out);
    out
}

fn level(contract: &Value, at: &[String], members: &[&Member]) -> Vec<(Option<f64>, usize, Value)> {
    let groups = contract.get("menu_groups");
    let mut out: Vec<(Option<f64>, usize, Value)> = vec![];
    let mut names: Vec<&String> = vec![];
    for m in members {
        if m.1.len() == at.len() {
            let title = contract.get("entities").and_then(|e| e.get(&m.0)).and_then(|d| d.get("title")).and_then(|t| t.as_str()).map(String::from).unwrap_or_else(|| humanise(&m.0));
            out.push((m.2, m.3, json!({"entity": m.0, "title": title})));
        } else if !names.contains(&&m.1[at.len()]) {
            names.push(&m.1[at.len()]);
        }
    }
    for g in names {
        let inside: Vec<&Member> = members.iter().copied().filter(|m| m.1.len() > at.len() && &m.1[at.len()] == g).collect();
        let mut path = at.to_vec();
        path.push(g.clone());
        let items = level(contract, &path, &inside);
        let own = groups.and_then(|gs| gs.get(g.as_str()));
        let order = own.and_then(|o| o.get("order")).and_then(|o| o.as_f64()).or_else(|| inside.iter().filter_map(|m| m.2).reduce(f64::min));
        let first = inside.iter().map(|m| m.3).min().unwrap_or(usize::MAX);
        let title = own.and_then(|o| o.get("title")).and_then(|t| t.as_str()).map(String::from).unwrap_or_else(|| g.clone());
        out.push((order, first, json!({"group": g, "title": title, "path": path, "items": items.into_iter().map(|x| x.2).collect::<Vec<_>>()})));
    }
    // lowest order first; without one, contract order, after those with one
    out.sort_by(|a, b| {
        let k = |o: Option<f64>| o.unwrap_or(f64::INFINITY);
        k(a.0).partial_cmp(&k(b.0)).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1))
    });
    out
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
        e["page_size"] = full.get("page_size").cloned().unwrap_or(Value::Null);
        let card = card_of(&full, &|c| crate::META.contains(&c) || crate::declared(e, c));
        e["card"] = card;
        // the form's fields, in order (a move's `inputs` are shown when the move is picked)
        let form = full.get("form").and_then(|l| l.as_array()).map(|cols| {
            cols.iter().filter_map(|c| c.as_str()).filter(|c| crate::declared(e, c)).map(|c| json!(c)).collect::<Vec<_>>()
        });
        e["form"] = json!(form);
        let sections = full.get("sections").and_then(|s| s.as_array()).map(|sections| {
            sections.iter().filter_map(|section| {
                let fields: Vec<_> = section["fields"].as_array()?.iter().filter_map(|c| c.as_str()).filter(|c| crate::declared(e, c)).map(|c| json!(c)).collect();
                if fields.is_empty() {
                    return None;
                }
                let mut section = section.clone();
                section["fields"] = json!(fields);
                Some(section)
            }).collect::<Vec<_>>()
        });
        e["sections"] = json!(sections);
        e["parts"] = parts.remove(&name).unwrap_or_else(|| json!([]));
        // each move's name for people: its own `title`, or its name (or where it goes) in words
        for t in e.pointer_mut("/lifecycle/transitions").and_then(|t| t.as_array_mut()).into_iter().flatten() {
            if !t.is_object() || t.get("title").and_then(|x| x.as_str()).is_some_and(|x| !x.trim().is_empty()) {
                continue;
            }
            let n = t.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).map(humanise).or_else(|| t.get("to").and_then(|x| x.as_str()).map(|to| format!("Move to {}", to)));
            t["title"] = json!(n);
        }
    }
    let known: Vec<String> = ents.keys().cloned().collect();
    meta["menu"] = menu_tree(contract, &known);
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
    fn sections_name_fields_once() {
        let c = |sections: Value| check(&json!({"entities": {"A": {"fields": {"name": {"type": "text"}}, "computed": {"n": {"type": "number", "expr": "1"}}, "sections": sections}}})).join("\n");
        assert_eq!(c(json!([{"title": "Details", "fields": ["name"]}, {"title": "Totals", "fields": ["n"], "folded": true}])), "");
        assert_eq!(c(json!([])), "");
        assert!(c(json!({})).contains("sections: must be a list"));
        assert!(c(json!(["Details"])).contains("each section must be an object"));
        assert!(c(json!([{"title": "Details", "fields": ["name"], "other": true}])).contains("unknown option `other`"));
        for title in [Value::Null, json!(""), json!("  "), json!(1)] {
            assert!(c(json!([{"title": title, "fields": ["name"]}])).contains("title must be non-blank text"));
        }
        assert!(c(json!([{"fields": ["name"]}])).contains("title must be non-blank text"));
        for fields in [Value::Null, json!([]), json!("name")] {
            assert!(c(json!([{"title": "Details", "fields": fields}])).contains("fields must be a non-empty list"));
        }
        assert!(c(json!([{"title": "Details"}])).contains("fields must be a non-empty list"));
        assert!(c(json!([{"title": "Details", "fields": [1]}])).contains("each entry is a field name"));
        assert!(c(json!([{"title": "Details", "fields": ["x"]}])).contains("`x` is not a field of A"));
        assert!(c(json!([{"title": "Details", "fields": ["name"], "folded": "yes"}])).contains("folded must be true or false"));
        assert!(c(json!([{"title": "Details", "fields": ["name"]}, {"title": "Other", "fields": ["name"]}])).contains("`name` is in two sections"));
        assert!(c(json!([{"title": "Details", "fields": ["name"]}, {"title": "Details", "fields": ["n"]}])).contains("titles must be unique"));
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
        assert_eq!(c(json!({"page_size": 50, "card": {"title": "name", "subtitle": ["name"], "amount": "n", "badge": "name"}})), "");
        assert!(c(json!({"page_size": 0})).contains("A.page_size: must be a whole number from 1 to 200"));
        assert!(c(json!({"page_size": "many"})).contains("A.page_size"));
        assert!(c(json!({"card": {"amount": "name"}})).contains("card.amount: `name` must be a money or number"));
        assert!(c(json!({"card": {"badge": "nme"}})).contains("card.badge: `nme` is not a field of A"));
        assert!(c(json!({"card": {"subtitle": ["name", "n", "id"]}})).contains("card.subtitle: one or two"));
        assert!(c(json!({"card": {"colour": "name"}})).contains("unknown option `colour`"));
        assert_eq!(c(json!({"card": {"meta": ["n", "name"]}})), "");
        assert!(c(json!({"card": {"meta": []}})).contains("card.meta: one or two"));
        assert!(c(json!({"card": {"meta": ["nme"]}})).contains("card.meta: `nme` is not a field of A"));
        assert!(c(json!({"card": "name"})).contains("A.card: must be"));
        let req = check(&json!({"entities": {"A": {"fields": {"name": {"type": "text", "required": true}, "note": {"type": "text"}}, "form": ["note"]}}})).join("\n");
        assert!(req.contains("A.form: `name` is required, so the form must show it"), "{}", req);
    }
}
