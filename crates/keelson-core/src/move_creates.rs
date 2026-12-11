//! Records a lifecycle move makes, in the same save.
//!
//! ```yaml
//! - name: confirm
//!   from: [OPEN]
//!   to: PICKED
//!   inputs: [scanned_bin, scanned_item, picked_qty]
//!   creates:
//!     - entity: StockMovement
//!       data: { bin_stock: "bin_stock", qty: "-picked_qty", kind: "'PICK'", pick_task: "id", posted_at: "now()" }
//! ```
//!
//! A move that must leave a record behind (a pick posts a stock movement, an
//! approved count posts one movement per line with a variance) otherwise needs
//! a batch: the client creates the records and makes the move in one call.
//! The built-in screen and the approval inbox make a move as one save, so a
//! person there could not make such a move at all. With `creates:` the move
//! itself makes the records:
//!
//! - **One save.** They are made in the move's transaction, once the record
//!   is stored in its new state (so their rules see a confirmed pick as no
//!   longer reserving stock): the move and its records are kept together or
//!   not at all. Each is an ordinary create as the person making the move,
//!   through every check (access, defaults, invariants, numbering, its own
//!   parents' rules, kept totals and their floors, automations).
//! - **Values** are expressions worked out on the record as the move leaves
//!   it: its fields (the move's `inputs` and `set` included), computed values,
//!   totals and links. `id` is the record's own id. An expression that reads
//!   a value hidden from the person is refused (`403`), so a move never copies
//!   what its maker could not read.
//! - **`for_each: { entity, via, where }`** makes one record per linked
//!   record (the lines of the record moving), its values worked out on each
//!   line (`count.zone` reads back through the link). Every line must be
//!   readable before filtering, and `where` must read visible values. At most 200.
//! - **The record's own lock** does not stop the records its own move makes
//!   (a count `SUBMITTED` in `lock_states` can post its movements when it is
//!   approved); every other lock does.
//! - Moves from an existing record only (not a create), and not on the
//!   Cloudflare Worker, where a save cannot be undone part-way.
use crate::auth::Actor;
use crate::db::Db as Connection;
use crate::{access, lookups, work_out, ApiErr};
use serde_json::{Map, Value};

/// The most records one `creates` entry may make through `for_each`.
pub const MAX_ROWS: usize = 200;

/// Whether move `mv` makes records.
pub fn makes(mv: Option<&Value>) -> bool {
    mv.and_then(|m| m.get("creates")).and_then(Value::as_array).is_some_and(|a| !a.is_empty())
}

/// Makes the records move `mv` of record `id` (of `ent`, as `data` will be
/// stored) declares, as `actor`. Runs inside the move's transaction, after
/// the record itself is stored.
#[allow(clippy::too_many_arguments)]
pub fn run(db: &Connection, contract: &Value, ent: &str, edef: &Value, id: &str, data: &Map<String, Value>, mv: &Value, actor: &Actor) -> Result<(), ApiErr> {
    let mut rec = Value::Object(data.clone());
    rec["id"] = Value::String(id.to_string());
    work_out(&lookups::Loader::new(db, contract), ent, edef, Some(id), &mut rec);
    let move_name = mv.get("name").and_then(Value::as_str).unwrap_or("move");
    for c in mv.get("creates").and_then(Value::as_array).into_iter().flatten() {
        let target = c.get("entity").and_then(Value::as_str).unwrap_or("");
        let rows: Vec<(String, Value)> = match c.get("for_each") {
            None => vec![(ent.to_string(), rec.clone())],
            Some(fe) => lines(db, contract, id, fe, actor, move_name)?,
        };
        if rows.len() > MAX_ROWS {
            return Err((422, "too_many_records", format!("the move {} would make more than {} {} records", move_name, MAX_ROWS, target), None));
        }
        for (src_ent, row) in rows {
            let sdef = &contract["entities"][&src_ent];
            let mut body = Map::new();
            for (field, src) in c.get("data").and_then(Value::as_object).into_iter().flatten() {
                let src = src.as_str().unwrap_or("");
                if reveals(contract, sdef, actor, src) {
                    return Err((403, "not_allowed", format!("the move {} copies a value you may not read into a {}; ask someone who can read it", move_name, target), None));
                }
                body.insert(field.clone(), eval(db, contract, &src_ent, sdef, &row, src).map_err(|e| (422, "rule_error", format!("the move {}: {}", move_name, e), Some(field.clone())))?);
            }
            crate::parts::exempting(ent, id, || crate::handle(db, contract, actor, "POST", &format!("/api/v1/records/{}", target), &Value::Object(body).to_string()))
                .map_err(|e| {
                    if e.2.lines().any(|line| line == crate::documents::WRITE_ERROR) {
                        return e;
                    }
                    (e.0, e.1, format!("the move {} could not make its {}: {}", move_name, target, e.2), e.3)
                })?;
        }
    }
    Ok(())
}

/// The records `for_each` reaches: those of `entity` whose `via` is `id`, that
/// `where` holds for, oldest first, each worked out for its rules.
fn lines(db: &Connection, contract: &Value, id: &str, fe: &Value, actor: &Actor, move_name: &str) -> Result<Vec<(String, Value)>, ApiErr> {
    let lent = fe.get("entity").and_then(Value::as_str).unwrap_or("");
    let via = fe.get("via").and_then(Value::as_str).unwrap_or("");
    let ldef = &contract["entities"][lent];
    let loader = lookups::Loader::new(db, contract);
    let rows: Vec<Value> = loader.children(lent, via, id).into_iter().map(|(lid, mut row)| {
        row["id"] = Value::String(lid);
        row
    }).collect();
    let count = rows.len();
    let rows = access::readable(&access::Links::new(db, contract), ldef, actor, rows);
    if rows.len() != count {
        return Err((403, "not_allowed", format!("the move {} would use records you may not read", move_name), None));
    }
    let filter = fe.get("where").and_then(Value::as_str);
    if filter.is_some_and(|w| reveals(contract, ldef, actor, w)) {
        return Err((403, "not_allowed", format!("the move {} filters on a value you may not read; ask someone who can read it", move_name), None));
    }
    let mut out = vec![];
    for mut l in rows {
        let lid = l["id"].as_str().unwrap_or("").to_string();
        work_out(&loader, lent, ldef, Some(&lid), &mut l);
        if let Some(w) = filter {
            if eval(db, contract, lent, ldef, &l, w).map_err(|e| (422, "rule_error", e, None))? != Value::Bool(true) {
                continue;
            }
        }
        out.push((lent.to_string(), l));
    }
    Ok(out)
}

/// Whether expression `src`, worked out on a record of `sdef`, reads a value
/// `actor` may not see there: a hidden field, or one read through a link they
/// could not follow. An expression that does not parse counts as revealing.
fn reveals(contract: &Value, sdef: &Value, actor: &Actor, src: &str) -> bool {
    let hidden = access::hidden_paths(contract, sdef, actor);
    match keelson_expr::parse(src) {
        Err(_) => true,
        Ok(x) => keelson_expr::paths(&x).iter().any(|p| {
            // a link's `id` is the link's own value
            let p = if p.len() > 1 && p.last().is_some_and(|s| s == "id") { &p[..p.len() - 1] } else { &p[..] };
            (1..=p.len()).any(|k| hidden.contains(&p[..k].join("."))) || (p.len() > 1 && access::lookup_hidden(contract, sdef, actor, p))
        }),
    }
}

fn eval(db: &Connection, contract: &Value, ent: &str, edef: &Value, rec: &Value, src: &str) -> Result<Value, String> {
    let mut r = rec.clone();
    lookups::Loader::new(db, contract).attach_for(ent, edef, &mut r, 0, Some(src));
    keelson_expr::parse(src).and_then(|e| keelson_expr::eval(&e, &keelson_engine::bindings(edef, &r))).map_err(|e| format!("`{}` could not be worked out: {}", src, e.0))
}

/// Contract errors for the `creates` of one transition (`at` names it) of
/// entity `ename`.
pub fn check(c: &Value, at: &str, ename: &str, edef: &Value, t: &Value) -> Vec<String> {
    let Some(cr) = t.get("creates") else { return vec![] };
    let Some(list) = cr.as_array() else { return vec![format!("{}.creates: must be a list of {{ entity, data }}", at)] };
    let mut errs = vec![];
    for (i, item) in list.iter().enumerate() {
        let at = format!("{}.creates.{}", at, i);
        let target = item.get("entity").and_then(Value::as_str).unwrap_or("");
        let Some(tdef) = c.pointer(&format!("/entities/{}", target)) else {
            errs.push(format!("{}.entity: `{}` is not an entity", at, target));
            continue;
        };
        // where the values are worked out: the record moving, or each line of `for_each`
        let (src_ent, sdef) = match item.get("for_each") {
            None => (ename.to_string(), edef),
            Some(fe) => {
                let lent = fe.get("entity").and_then(Value::as_str).unwrap_or("");
                let via = fe.get("via").and_then(Value::as_str).unwrap_or("");
                let Some(ldef) = c.pointer(&format!("/entities/{}", lent)) else {
                    errs.push(format!("{}.for_each.entity: `{}` is not an entity", at, lent));
                    continue;
                };
                if lookups::ref_target(ldef, via) != Some(ename) {
                    errs.push(format!("{}.for_each.via: must be a ref field of {} that points to {}", at, lent, ename));
                }
                if let Some(w) = fe.get("where") {
                    match w.as_str() {
                        Some(w) => {
                            let at = format!("{}.for_each.where", at);
                            let mut found = crate::changes::expr_errors(c, &at, lent, ldef, w, &["id"]);
                            if found.is_empty() {
                                found.extend(copy_errors(c, &at, lent, ldef, target, tdef, "id", w, None, None));
                            }
                            errs.extend(found);
                        }
                        None => errs.push(format!("{}.for_each.where: must be an expression", at)),
                    }
                }
                (lent.to_string(), ldef)
            }
        };
        match item.get("data").and_then(Value::as_object) {
            None => errs.push(format!("{}.data: give the values of the new {} as {{ field: expression }}", at, target)),
            Some(data) => {
                let state = if item.get("for_each").is_none() {
                    edef.pointer("/lifecycle/field").and_then(Value::as_str).zip(t.get("to"))
                } else {
                    None
                };
                let link = data.iter().find(|(f, expr)| {
                    lookups::ref_target(tdef, f) == Some(src_ent.as_str())
                        && expr.as_str().is_some_and(|s| s.trim() == "id")
                }).map(|(f, _)| f.as_str());
                for (f, src) in data {
                    if tdef.pointer(&format!("/fields/{}", f)).is_none() {
                        errs.push(format!("{}.data.{}: not a field of {}", at, f, target));
                    }
                    match src.as_str() {
                        Some(s) => {
                            let at = format!("{}.data.{}", at, f);
                            let mut found = crate::changes::expr_errors(c, &at, &src_ent, sdef, s, &["id"]);
                            if found.is_empty() {
                                found.extend(copy_errors(c, &at, &src_ent, sdef, target, tdef, f, s, state, link));
                            }
                            errs.extend(found);
                        }
                        None => errs.push(format!("{}.data.{}: must be an expression in quotes, e.g. \"'PICK'\" or \"qty * -1\"", at, f)),
                    }
                }
            }
        }
    }
    errs
}

#[allow(clippy::too_many_arguments)]
fn copy_errors(c: &Value, at: &str, source: &str, sdef: &Value, target: &str, tdef: &Value, field: &str, src: &str, state: Option<(&str, &Value)>, link: Option<&str>) -> Vec<String> {
    let Ok(expr) = keelson_expr::parse(src) else { return vec![] };
    keelson_expr::paths(&expr).into_iter().filter_map(|p| {
        // As in automation creates, the source id is a link, not a copied field.
        if p.as_slice() == ["id"] {
            return None;
        }
        let path = if p.last().is_some_and(|s| s == "id") { &p[..p.len() - 1] } else { &p };
        let role = match (state, link) {
            (Some(state), link) => access::move_copy_leak(c, tdef, field, sdef, path, state, link),
            (None, Some(l)) => access::linked_copy_leak(c, tdef, field, sdef, path, l, false),
            (None, None) => access::copy_leak(c, tdef, field, sdef, path),
        }?;
        Some(access::copy_leak_message(at, &p.join("."), source, target, field, &role, "move"))
    }).collect()
}
