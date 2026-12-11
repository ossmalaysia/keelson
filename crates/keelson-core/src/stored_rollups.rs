//! Kept totals: rollups the engine keeps as a running balance.
//!
//! ```yaml
//! BinStock:
//!   computed:
//!     on_hand: { type: number, rollup: { entity: StockMovement, via: bin_stock, op: sum, field: qty, store: true, min: 0, message: "Not enough stock in this bin" } }
//! ```
//!
//! An ordinary rollup is worked out from every child each time the parent is
//! read, so its cost grows with the number of children (a stock ledger with
//! tens of thousands of movements per bin). With `store: true` the total is
//! kept in `_rollup_values` and changed by the difference each child write
//! makes, in the same transaction as the write: reading it is one row,
//! whatever the number of children.
//!
//! - Only `op: sum` (of a stored `number` or `money` field of the child) and
//!   `op: count`, and a `where` that reads only the child's own stored fields,
//!   without `today()` or `now()`: everything a child contributes is then
//!   known from the child alone, so a difference is exact.
//! - **`min`**: a floor no write may take the total below, checked in the
//!   same statement that changes it (`... WHERE value + delta >= min`), so two
//!   writes at the same instant, even from two servers on one PostgreSQL
//!   database, can never both pass. A refusal is `422 invariant_failed` with
//!   `message`. It is checked per write, also inside a batch (put the write
//!   that adds before the one that takes away).
//! - Values are kept as integers scaled by 10^6, so adding and taking away the
//!   same amounts always comes back to exactly the same total.
//! - Built from the children when the contract loads, once per definition
//!   (remembered in `_rollup_defs`), and again for the children an import
//!   loads around the rules.
use crate::db::Db as Connection;
use crate::{params, ApiErr};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _rollup_values (entity TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL, value BIGINT NOT NULL, PRIMARY KEY (entity, id, name));\
CREATE TABLE IF NOT EXISTS _rollup_defs (entity TEXT NOT NULL, name TEXT NOT NULL, def TEXT NOT NULL, PRIMARY KEY (entity, name));";

/// Kept values are integers: the amount times `SCALE`.
pub const SCALE: f64 = 1_000_000.0;

/// One kept rollup of the contract.
#[derive(Clone)]
pub struct Def<'a> {
    pub parent: &'a str,
    pub name: &'a str,
    pub child: &'a str,
    pub via: &'a str,
    pub op: &'a str,
    pub field: &'a str,
    filter: Option<keelson_expr::Expr>,
    pub min: Option<f64>,
    pub message: Option<&'a str>,
    child_def: &'a Value,
    rollup: &'a Value,
}

/// Whether a computed field's definition is a kept rollup.
pub fn is_stored(cdef: &Value) -> bool {
    cdef.pointer("/rollup/store") == Some(&Value::Bool(true))
}

/// Every kept rollup in the contract.
pub fn defs(contract: &Value) -> Vec<Def<'_>> {
    let mut out = vec![];
    for (parent, pdef) in contract.get("entities").and_then(Value::as_object).into_iter().flatten() {
        for (name, cdef) in pdef.get("computed").and_then(Value::as_object).into_iter().flatten() {
            if !is_stored(cdef) {
                continue;
            }
            let r = &cdef["rollup"];
            let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("");
            let child = s("entity");
            let Some(child_def) = contract.get("entities").and_then(|e| e.get(child)) else { continue };
            out.push(Def {
                parent,
                name,
                child,
                via: s("via"),
                op: s("op"),
                field: s("field"),
                filter: r.get("where").and_then(Value::as_str).and_then(|w| keelson_expr::parse(w).ok()),
                min: r.get("min").and_then(Value::as_f64),
                message: r.get("message").and_then(Value::as_str),
                child_def,
                rollup: r,
            });
        }
    }
    out
}

/// The kept rollup `name` of entity `parent`, if it is one.
pub fn def<'a>(contract: &'a Value, parent: &str, name: &str) -> Option<Def<'a>> {
    defs(contract).into_iter().find(|d| d.parent == parent && d.name == name)
}

impl Def<'_> {
    /// What one child record adds: the parent it counts towards and the
    /// amount (scaled), or `None` when it counts towards none.
    pub fn contribution(&self, child: &Value) -> Option<(String, i64)> {
        let parent = child.get(self.via).and_then(Value::as_str).filter(|s| !s.is_empty())?;
        if let Some(f) = &self.filter {
            if keelson_expr::eval(f, &keelson_engine::bindings(self.child_def, child)) != Ok(Value::Bool(true)) {
                return None;
            }
        }
        let amount = match self.op {
            "count" => SCALE as i64,
            _ => (child.get(self.field).and_then(Value::as_f64)? * SCALE).round() as i64,
        };
        Some((parent.to_string(), amount))
    }

    /// How a write of a child (`old` → `new`, `None` when it does not exist on
    /// that side) changes each parent's total; parents whose total does not
    /// change are left out.
    pub fn deltas(&self, old: Option<&Value>, new: Option<&Value>) -> BTreeMap<String, i64> {
        let mut out: BTreeMap<String, i64> = BTreeMap::new();
        if let Some((p, a)) = old.and_then(|o| self.contribution(o)) {
            *out.entry(p).or_default() -= a;
        }
        if let Some((p, a)) = new.and_then(|n| self.contribution(n)) {
            *out.entry(p).or_default() += a;
        }
        out.retain(|_, d| *d != 0);
        out
    }

    /// The definition as remembered: what decides the values (not `min`).
    fn fingerprint(&self) -> String {
        json!({"entity": self.child, "via": self.via, "op": self.op, "field": self.field, "where": self.rollup.get("where")}).to_string()
    }

    pub(crate) fn is_built(&self, db: &Connection) -> Result<bool, crate::db::DbErr> {
        use crate::db::OptionalExtension;
        let built: Option<String> = db.query_row("SELECT def FROM _rollup_defs WHERE entity = ?1 AND name = ?2", params![self.parent, self.name], |r| r.get(0)).optional()?;
        Ok(built.as_deref() == Some(self.fingerprint().as_str()))
    }

    pub(crate) fn totals(&self, db: &Connection) -> Result<BTreeMap<String, i64>, crate::db::DbErr> {
        let mut totals = BTreeMap::new();
        let mut st = db.prepare(&format!("SELECT data FROM \"{}\"", self.child))?;
        for data in st.query_map(params![], |r| r.get::<_, String>(0))? {
            if let Some((parent, amount)) = serde_json::from_str::<Value>(&data?).ok().and_then(|child| self.contribution(&child)) {
                *totals.entry(parent).or_default() += amount;
            }
        }
        Ok(totals)
    }

    /// A kept value as the rollup shows it: a count as a whole number.
    pub fn shown(&self, scaled: i64) -> Value {
        match self.op {
            "count" => json!(scaled / SCALE as i64),
            _ => json!(scaled as f64 / SCALE),
        }
    }
}

/// The kept value of one rollup of one record (0 when nothing counts yet).
pub fn read(db: &Connection, parent: &str, id: &str, name: &str) -> i64 {
    db.query_row("SELECT value FROM _rollup_values WHERE entity = ?1 AND id = ?2 AND name = ?3", params![parent, id, name], |r| r.get::<_, i64>(0)).unwrap_or(0)
}

/// The kept values of one rollup for several records, by id (absent: 0).
pub fn read_many(db: &Connection, parent: &str, name: &str, ids: &[String]) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for chunk in ids.chunks(100) {
        let marks = (0..chunk.len()).map(|i| format!("?{}", i + 3)).collect::<Vec<_>>().join(",");
        let sql = format!("SELECT id, value FROM _rollup_values WHERE entity = ?1 AND name = ?2 AND id IN ({marks})");
        let mut args = params![parent, name];
        args.extend(chunk.iter().map(crate::db::ToParam::to_param));
        if let Ok(mut st) = db.prepare(&sql) {
            if let Ok(rows) = st.query_map(args, |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
                out.extend(rows.flatten());
            }
        }
    }
    out
}

/// Keeps the totals right for one write of a record of `ent` (`old` → `new`;
/// `None` on the side where it does not exist), inside the write's
/// transaction. Every floor is checked before anything changes, and again
/// in the statement that changes the total, which is what makes it hold
/// against a write at the same instant.
pub fn on_write(db: &Connection, contract: &Value, ent: &str, old: Option<&Value>, new: Option<&Value>) -> Result<(), ApiErr> {
    on_writes(db, contract, [(ent, old, new)])
}

/// Apply the net change from a set of record edits, as in a merge.
pub(crate) fn on_writes<'a>(
    db: &Connection, contract: &Value, writes: impl IntoIterator<Item = (&'a str, Option<&'a Value>, Option<&'a Value>)>,
) -> Result<(), ApiErr> {
    let defs = defs(contract);
    let mut totals = BTreeMap::new();
    for (ent, old, new) in writes {
        for (idx, d) in defs.iter().enumerate().filter(|(_, d)| d.child == ent) {
            for (parent, delta) in d.deltas(old, new) {
                *totals.entry((idx, parent)).or_insert(0) += delta;
            }
        }
    }
    let changes = totals.into_iter().filter(|(_, delta)| *delta != 0)
        .map(|((idx, parent), delta)| (&defs[idx], parent, delta)).collect::<Vec<_>>();
    check_floors(db, &changes)?;
    for (d, parent, delta) in &changes {
        let floor = d.min.filter(|_| *delta < 0).map(|m| (m * SCALE).round() as i64).unwrap_or(i64::MIN);
        let n = db
            .execute(
                "INSERT INTO _rollup_values (entity, id, name, value) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (entity, id, name) DO UPDATE SET value = _rollup_values.value + excluded.value WHERE _rollup_values.value + excluded.value >= ?5",
                params![d.parent, parent, d.name, *delta, floor],
            )
            .map_err(crate::dberr)?;
        if n == 0 {
            return Err(below(d));
        }
    }
    Ok(())
}

/// Check floors before taking a number on a backend without rollback.
pub(crate) fn check_write(db: &Connection, contract: &Value, ent: &str, old: Option<&Value>, new: Option<&Value>) -> Result<(), ApiErr> {
    let defs = defs(contract);
    let changes = defs.iter().filter(|d| d.child == ent)
        .flat_map(|d| d.deltas(old, new).into_iter().map(move |(parent, delta)| (d, parent, delta)))
        .collect::<Vec<_>>();
    check_floors(db, &changes)
}

fn check_floors(db: &Connection, changes: &[(&Def, String, i64)]) -> Result<(), ApiErr> {
    for (d, parent, delta) in changes {
        if let Some(min) = d.min {
            if *delta < 0 && read(db, d.parent, parent, d.name) + delta < (min * SCALE).round() as i64 {
                return Err(below(d));
            }
        }
    }
    Ok(())
}

fn below(d: &Def) -> ApiErr {
    let msg = d.message.map(String::from).unwrap_or_else(|| format!("this change would take {} of the {} below {}", d.name, d.parent, d.min.unwrap_or(0.0)));
    (422, "invariant_failed", msg, Some(d.name.to_string()))
}

/// Recounts one parent's final children after a merge. Take the same row
/// lock as an ordinary delta first, so a concurrent write either contributes
/// to the recount or applies its delta to the recounted value.
pub(crate) fn recount(db: &Connection, d: &Def, id: &str) -> Result<(), ApiErr> {
    db.execute(
        "INSERT INTO _rollup_values (entity, id, name, value) VALUES (?1, ?2, ?3, 0) \
         ON CONFLICT (entity, id, name) DO UPDATE SET value = _rollup_values.value",
        params![d.parent, id, d.name],
    ).map_err(crate::dberr)?;
    let mut stmt = db.prepare(&format!("SELECT data FROM \"{}\" WHERE {} = ?1", d.child, db.data_field(d.via))).map_err(crate::dberr)?;
    let mut total = 0_i128;
    for row in stmt.query_map(params![id], |r| r.get::<_, String>(0)).map_err(crate::dberr)? {
        let row = row.map_err(crate::dberr)?;
        if let Some((_, amount)) = serde_json::from_str::<Value>(&row).ok().and_then(|r| d.contribution(&r)) {
            total += i128::from(amount);
        }
    }
    if d.min.is_some_and(|min| total < i128::from((min * SCALE).round() as i64)) {
        return Err(below(d));
    }
    let total = i64::try_from(total).map_err(|_| (422, "invariant_failed", "the merge would take a kept total outside its supported range".into(), None))?;
    db.execute("UPDATE _rollup_values SET value = ?4 WHERE entity = ?1 AND id = ?2 AND name = ?3", params![d.parent, id, d.name, total])
        .map_err(crate::dberr)?;
    Ok(())
}

/// Builds every kept rollup whose definition is new or changed since it was
/// last built, from the children as stored. Run when the contract loads.
pub fn refresh(db: &Connection, contract: &Value) {
    let _ = db.execute_batch(DDL);
    let defs = defs(contract);
    for d in &defs {
        let done: Option<String> = db.query_row("SELECT def FROM _rollup_defs WHERE entity = ?1 AND name = ?2", params![d.parent, d.name], |r| r.get(0)).ok();
        if done.as_deref() != Some(d.fingerprint().as_str()) {
            let _ = db.transaction(|| rebuild(db, d));
        }
    }
    // rollups no longer kept: their values go, so a later `store: true` builds afresh
    let kept: Vec<(String, String)> = match db.prepare("SELECT entity, name FROM _rollup_defs") {
        Ok(mut st) => st.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?))).map(|r| r.flatten().collect()).unwrap_or_default(),
        Err(_) => vec![],
    };
    for (ent, name) in kept {
        if !defs.iter().any(|d| d.parent == ent && d.name == name) {
            let _ = db.execute("DELETE FROM _rollup_values WHERE entity = ?1 AND name = ?2", params![ent, name]);
            let _ = db.execute("DELETE FROM _rollup_defs WHERE entity = ?1 AND name = ?2", params![ent, name]);
        }
    }
}

/// Builds again the kept rollups over the given child entities (records an
/// import loaded around the rules).
pub fn rebuild_over(db: &Connection, contract: &Value, children: &[&str]) -> Result<(), crate::db::DbErr> {
    for d in defs(contract).iter().filter(|d| children.contains(&d.child)) {
        rebuild(db, d)?;
    }
    Ok(())
}

/// Rebuild all kept totals in a restored database, including older backups
/// that have no rollup tables yet.
pub fn rebuild_all(db: &Connection, contract: &Value) -> Result<(), crate::db::DbErr> {
    let defs = defs(contract);
    if !defs.is_empty() {
        db.execute_batch(DDL)?;
        for d in &defs {
            rebuild(db, d)?;
        }
    }
    Ok(())
}

fn rebuild(db: &Connection, d: &Def) -> Result<(), crate::db::DbErr> {
    let totals = d.totals(db)?;
    db.execute("DELETE FROM _rollup_values WHERE entity = ?1 AND name = ?2", params![d.parent, d.name])?;
    for (p, v) in totals {
        db.execute("INSERT INTO _rollup_values (entity, id, name, value) VALUES (?1, ?2, ?3, ?4)", params![d.parent, p, d.name, v])?;
    }
    db.execute("DELETE FROM _rollup_defs WHERE entity = ?1 AND name = ?2", params![d.parent, d.name])?;
    db.execute("INSERT INTO _rollup_defs (entity, name, def) VALUES (?1, ?2, ?3)", params![d.parent, d.name, d.fingerprint()])?;
    Ok(())
}

/// Contract errors for `store`, `min` and `message` on one rollup (`at` is
/// where it is, `cd` the child entity's definition).
pub fn check(at: &str, r: &Value, child: &str, cd: &Value) -> Vec<String> {
    let mut errs = vec![];
    let store = match r.get("store") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return vec![format!("{}.store: must be true or false", at)],
    };
    if !store {
        for k in ["min", "message"] {
            if r.get(k).is_some() {
                errs.push(format!("{}.{}: only a kept rollup (`store: true`) has a `{}`", at, k, k));
            }
        }
        return errs;
    }
    let op = r.get("op").and_then(Value::as_str).unwrap_or("");
    if !matches!(op, "sum" | "count") {
        errs.push(format!("{}.store: only `op: sum` and `op: count` can be kept; a {} cannot be kept up to date by the difference a write makes", at, op));
    }
    if op == "sum" {
        let field = r.get("field").and_then(Value::as_str).unwrap_or("");
        let ty = cd.pointer(&format!("/fields/{}/type", field)).and_then(Value::as_str);
        if !matches!(ty, Some("number" | "money")) {
            errs.push(format!("{}.store: a kept sum adds up a stored number or money field of {}; `{}` is not one (a computed value can change without {} being written)", at, child, field, child));
        }
    }
    if let Some(src) = r.get("where").and_then(Value::as_str) {
        if let Ok(ast) = keelson_expr::parse(src) {
            for p in keelson_expr::paths(&ast) {
                if p.len() > 1 || (cd.pointer(&format!("/fields/{}", p[0])).is_none() && !matches!(p[0].as_str(), "null" | "true" | "false")) {
                    errs.push(format!("{}.where: `{}` is not a stored field of {}; a kept rollup's `where` reads only the child's own stored fields, so whether a child counts changes only when it is written", at, p.join("."), child));
                }
            }
            let (_, calls) = keelson_expr::references(&ast);
            for c in calls.iter().filter(|c| matches!(c.as_str(), "today" | "now")) {
                errs.push(format!("{}.where: it uses {}(); whether a child counts would change with time, without a write", at, c));
            }
        }
    }
    match r.get("min") {
        None => {
            if r.get("message").is_some() {
                errs.push(format!("{}.message: is the refusal for `min`; give a `min` too", at));
            }
        }
        Some(m) if m.is_number() => {}
        Some(_) => errs.push(format!("{}.min: must be a number", at)),
    }
    if r.get("message").is_some_and(|m| !m.is_string()) {
        errs.push(format!("{}.message: must be text", at));
    }
    errs
}
