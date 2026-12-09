//! A short code made from a name: the `code:` option of a unique text field.
//!
//! ```yaml
//! customer_code: { type: text, unique: true, code: { from: name, length: 3, drop: [SDN, BHD] } }
//! ```
//!
//! On create, a code left empty is filled with the first free code for the
//! `from` field (`keelson_expr::exact_code_candidates`: initials, then more
//! letters, exactly `length` long, the trailing `drop` words left off; a taken
//! one gets 2, 3, ...). A code a person typed is kept as typed; when it is
//! taken, the refusal names the next free one for the record's name. The
//! length and the words are the contract's, so each app sets its own.
use crate::db::Db as Connection;
use serde_json::{Map, Value};

/// The `code:` option of a field: (from, length, drop).
fn option(fdef: &Value) -> Option<(&str, usize, Vec<String>)> {
    let c = fdef.get("code")?;
    let from = c.get("from")?.as_str()?;
    let len = c.get("length")?.as_u64()? as usize;
    let drop = c.get("drop").and_then(|d| d.as_array()).map(|a| a.iter().filter_map(|w| w.as_str().map(String::from)).collect()).unwrap_or_default();
    Some((from, len, drop))
}

/// Contract checks for every `code:` option.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for (fname, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
            let Some(c) = fdef.get("code") else { continue };
            let at = format!("{}.fields.{}.code", ename, fname);
            if !c.is_object() {
                errs.push(format!("{}: must be a map, e.g. {{ from: name, length: 3, drop: [SDN, BHD] }}", at));
                continue;
            }
            if fdef.get("type").and_then(|t| t.as_str()).unwrap_or("text") != "text" {
                errs.push(format!("{}: only a `text` field can be made into a code", at));
            }
            if fdef.get("unique").and_then(|u| u.as_bool()) != Some(true) {
                errs.push(format!("{}: mark {}.{} `unique: true`, so two records made at once cannot keep the same code", at, ename, fname));
            }
            if fdef.get("default").is_some() || fdef.get("numbering").is_some() {
                errs.push(format!("{}: a code field cannot also have a `default` or `numbering`", at));
            }
            match c.get("from").and_then(|f| f.as_str()) {
                None => errs.push(format!("{}.from: name the text field the code is made from, e.g. `from: name`", at)),
                Some(f) if f == fname => errs.push(format!("{}.from: the code cannot be made from itself", at)),
                Some(f) => match edef.pointer(&format!("/fields/{}", f)) {
                    Some(d) if d.get("type").and_then(|t| t.as_str()).unwrap_or("text") == "text" => {}
                    _ => errs.push(format!("{}.from: `{}` is not a stored text field of {}", at, f, ename)),
                },
            }
            if !c.get("length").and_then(|l| l.as_u64()).is_some_and(|l| (2..=20).contains(&l)) {
                errs.push(format!("{}.length: a whole number from 2 to 20, the length of every code it makes", at));
            }
            if let Some(d) = c.get("drop") {
                if !d.as_array().is_some_and(|a| a.iter().all(|w| w.as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().all(|ch| ch.is_ascii_alphanumeric())))) {
                    errs.push(format!("{}.drop: a list of words (letters and digits) left off the end of the name, e.g. [SDN, BHD]", at));
                }
            }
            for k in c.as_object().into_iter().flatten().map(|(k, _)| k) {
                if !["from", "length", "drop"].contains(&k.as_str()) {
                    errs.push(format!("{}: `{}` is not an option; use from, length and drop", at, k));
                }
            }
        }
    }
    errs
}

/// The first free code for `name` under the field's option, or `None` when
/// the first tries are all taken.
fn first_free(db: &Connection, ent: &str, field: &str, name: &str, len: usize, drop: &[String]) -> Option<String> {
    let tries = keelson_expr::exact_code_candidates(name, len, drop);
    let col = db.data_field(field);
    let marks: Vec<String> = (1..=tries.len()).map(|i| format!("?{}", i)).collect();
    let sql = format!("SELECT DISTINCT {} FROM \"{}\" WHERE {} IN ({})", col, ent, col, marks.join(", "));
    let params: Vec<crate::db::Param> = tries.iter().cloned().map(crate::db::Param::Text).collect();
    let taken: Vec<String> = match db.prepare(&sql) {
        Ok(mut st) => st.query_map(crate::db::Params(params), |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect()).unwrap_or_default(),
        Err(_) => return None,
    };
    tries.into_iter().find(|c| !taken.contains(c))
}

fn empty(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    }
}

/// On create: fills each empty code field from its `from` field, before the
/// values are checked. Refused when every code tried for the name is taken.
pub fn fill(db: &Connection, ent: &str, edef: &Value, input: &mut Map<String, Value>) -> Result<(), crate::ApiErr> {
    for (fname, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        let Some((from, len, drop)) = option(fdef) else { continue };
        if !empty(input.get(fname)) {
            continue;
        }
        let Some(name) = input.get(from).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else { continue };
        match first_free(db, ent, fname, name, len, &drop) {
            Some(code) => {
                input.insert(fname.clone(), Value::String(code));
            }
            None => {
                return Err((422, "no_free_code", format!("{}: every code tried for {} is taken; type a free one", crate::label(fname, fdef), name.trim()), Some(fname.clone())));
            }
        }
    }
    Ok(())
}

/// For a refusal on a taken code: " The next free code for <name> is XYZ."
pub fn next_free_note(db: &Connection, ent: &str, fname: &str, fdef: &Value, data: &Map<String, Value>) -> String {
    let Some((from, len, drop)) = option(fdef) else { return String::new() };
    let Some(name) = data.get(from).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else { return String::new() };
    match first_free(db, ent, fname, name, len, &drop) {
        Some(c) => format!(". The next free code for {} is {}", name.trim(), c),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_contract_check_names_each_mistake() {
        let with = |f: Value| json!({"entities": {"Customer": {"fields": {"name": {"type": "text"}, "n": {"type": "number"}, "code": f}}}});
        assert!(check(&with(json!({"type": "text", "unique": true, "code": {"from": "name", "length": 3, "drop": ["SDN", "BHD"]}}))).is_empty());
        let errs = |f: Value| check(&with(f)).join("\n");
        assert!(errs(json!({"type": "text", "code": {"from": "name", "length": 3}})).contains("unique: true"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "n", "length": 3}})).contains("not a stored text field"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "name", "length": 1}})).contains("from 2 to 20"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "name", "length": 3, "drop": ["SDN BHD"]}})).contains("drop"));
        assert!(errs(json!({"type": "text", "unique": true, "code": {"from": "name", "length": 3, "max": 4}})).contains("`max` is not an option"));
        assert!(errs(json!({"type": "number", "unique": true, "code": {"from": "name", "length": 3}})).contains("only a `text` field"));
    }
}
