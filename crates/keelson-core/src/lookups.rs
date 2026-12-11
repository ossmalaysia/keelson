//! Reading values through a link (lookups).
//!
//! ```yaml
//! OrderLine:
//!   fields:
//!     product: { type: ref, entity: Product, required: true }
//!     quantity: { type: number, required: true }
//!   computed:
//!     line_total: { type: money, expr: "quantity * product.price" }
//! ```
//!
//! An expression reads a field of the record a `ref` field points at with
//! `ref.field`, and can follow up to `MAX_HOPS` links (`customer.region.code`).
//! Computed fields, invariants, guards and a rollup's `where` may use lookups.
//! Access `where` rules may read stored fields through links too, but they
//! load linked records themselves (`access::Links`, as stored, no computed
//! values), never through a `Loader`.
//!
//! The engine has no I/O, so before rules run the host loads each linked record
//! (its own rollups and computed values too, down to `MAX_DEPTH`) and puts
//! it in the bindings under `keelson_expr::LINKS_KEY`, keyed by the path that
//! leads to it. A linked record's rollups and computed values are worked out
//! only when a path reads one of them: `quotation.tax_rate` reads the stored
//! field and never totals the quotation's lines. A `Loader` reads each record
//! and each list of children once and keeps them for as long as it lives (one
//! write, one read, one list; it never spans a write). A link that is empty,
//! or points at no record, reads as a record with no values: text fields `''`,
//! the rest `null`.
//!
//! What a person may learn through a lookup is decided in `access.rs`: a computed
//! field that reads a linked value the person cannot see is hidden from them.
use crate::db::Db as Connection;
use keelson_expr::{CLOCK_KEY, LINKS_KEY};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How many links one path may follow: `a.b.c.field` is three.
pub const MAX_HOPS: usize = 3;

/// How deep a linked record's own lookups are worked out: a linked record's
/// computed values that read through further links are worked out this many
/// levels down, and are null beyond (a chain of links that loops stops here).
pub const MAX_DEPTH: usize = 3;

fn entity<'a>(contract: &'a Value, name: &str) -> Option<&'a Value> {
    contract.get("entities").and_then(|e| e.get(name))
}

/// The entity a `ref` field points at, if `field` is one.
pub fn ref_target<'a>(edef: &'a Value, field: &str) -> Option<&'a str> {
    let f = edef.get("fields")?.get(field)?;
    if f.get("type").and_then(|t| t.as_str()) != Some("ref") {
        return None;
    }
    f.get("entity").and_then(|e| e.as_str())
}

/// What a lookup path ends on: the entity and the definition of the field read.
#[derive(Debug)]
pub struct Target<'a> {
    pub entity: &'a str,
    pub def: &'a Value,
    /// A computed field rather than a stored one.
    pub computed: bool,
}

/// Follows `path` (at least two parts) from `edef`. The error says what is
/// wrong in words a contract author can act on.
pub fn resolve<'a>(contract: &'a Value, edef: &'a Value, path: &[String]) -> Result<Target<'a>, String> {
    let shown = path.join(".");
    if path.len() < 2 {
        return Err(format!("`{}` is not a lookup", shown));
    }
    if path.len() - 1 > MAX_HOPS {
        return Err(format!("`{}`: a lookup can follow at most {} links", shown, MAX_HOPS));
    }
    let mut def = edef;
    let mut name = "";
    for (i, seg) in path.iter().enumerate() {
        let last = i == path.len() - 1;
        if last {
            if let Some(f) = def.get("fields").and_then(|f| f.get(seg)) {
                return Ok(Target { entity: name, def: f, computed: false });
            }
            if let Some(f) = def.get("computed").and_then(|f| f.get(seg)) {
                return Ok(Target { entity: name, def: f, computed: true });
            }
            return Err(format!("`{}`: `{}` is not a field of {}", shown, seg, name));
        }
        let Some(target) = ref_target(def, seg) else {
            let on = if i == 0 { String::new() } else { format!(" of {}", name) };
            return Err(format!("`{}`: `{}`{} is not a link (a `ref` field), so nothing can be read through it", shown, seg, on));
        };
        name = target;
        def = entity(contract, target).ok_or_else(|| format!("`{}`: `{}` points at `{}`, which is not an entity", shown, seg, target))?;
    }
    unreachable!()
}

/// Contract check for one path an expression of `edef` reads. `None` for a
/// path that is not a lookup, or whose first part is not a field at all (that
/// is reported where every field name is checked).
pub fn check_path(contract: &Value, edef: &Value, path: &[String]) -> Option<String> {
    if path.len() < 2 || edef.get("fields").and_then(|f| f.get(&path[0])).is_none() {
        return None;
    }
    resolve(contract, edef, path).err()
}

/// The expressions of an entity that run on its own records, with whether each
/// is a guard (a guard also sees `user`).
fn expressions(edef: &Value) -> Vec<(&str, bool)> {
    let mut out = vec![];
    for c in edef.get("computed").and_then(|c| c.as_object()).into_iter().flat_map(|c| c.values()) {
        if let Some(e) = c.get("expr").and_then(|e| e.as_str()) {
            out.push((e, false));
        }
    }
    for i in edef.get("invariants").and_then(|i| i.as_array()).into_iter().flatten() {
        if let Some(e) = i.get("expr").and_then(|e| e.as_str()) {
            out.push((e, false));
        }
    }
    for t in edef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).into_iter().flatten() {
        if let Some(e) = t.get("guard").and_then(|e| e.as_str()) {
            out.push((e, true));
        }
    }
    out
}

/// Every lookup path the rules of an entity read: paths of two or more parts
/// that start with one of its `ref` fields. `user.name` in a guard is the
/// person acting, not a lookup.
pub fn paths(edef: &Value) -> Vec<Vec<String>> {
    paths_of(edef, expressions(edef))
}

fn paths_of(edef: &Value, exprs: Vec<(&str, bool)>) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![];
    for (src, guard) in exprs {
        let Ok(ast) = keelson_expr::parse(src) else { continue };
        for p in keelson_expr::paths(&ast) {
            if p.len() < 2 || (guard && p[0] == "user") || ref_target(edef, &p[0]).is_none() || out.contains(&p) {
                continue;
            }
            out.push(p);
        }
    }
    out
}

/// The linked records `paths` need, shortest first: each as the path that
/// leads to it, the entity it is, and whether a path reads one of its computed
/// values (rollups included), so that they must be worked out.
fn prefixes(contract: &Value, edef: &Value, paths: &[Vec<String>]) -> Needed {
    let mut out: Needed = vec![];
    for p in paths {
        let mut def = edef;
        for k in 1..p.len().min(MAX_HOPS + 1) {
            let Some(target) = ref_target(def, &p[k - 1]) else { break };
            let Some(tdef) = entity(contract, target) else { break };
            let pre = p[..k].to_vec();
            let computed = k + 1 == p.len() && tdef.get("computed").and_then(|c| c.get(&p[k])).is_some();
            match out.iter_mut().find(|(x, _, _)| *x == pre) {
                Some(n) => n.2 |= computed,
                None => out.push((pre, target.to_string(), computed)),
            }
            def = tdef;
        }
    }
    out.sort_by_key(|(p, _, _)| p.len());
    out
}

/// Removes the linked records from a record once its rules have run.
pub fn detach(rec: &mut Value) {
    if let Some(o) = rec.as_object_mut() {
        o.remove(LINKS_KEY);
    }
}

/// The linked records an entity's rules need: the path to each, its entity,
/// and whether its computed values are read.
type Needed = Vec<(Vec<String>, String, bool)>;

/// Records of one entity linked from a parent, as `(id, data)`.
type Children = Vec<(String, Value)>;

/// A linked record worked out for rules: entity, id, and the depth its
/// computed values were worked out at (`None`: stored values only).
type Key = (String, String, Option<usize>);

pub(crate) type RollupTotals = BTreeMap<(String, String), BTreeMap<String, i64>>;

/// Reads linked records for the rules of one operation, each once. It must
/// not outlive a write: what it read is kept, not read again.
pub struct Loader<'a> {
    pub db: &'a Connection,
    pub contract: &'a Value,
    /// Linked records as rules see them.
    cache: RefCell<HashMap<Key, Value>>,
    /// Records as stored (`None`: no such record), before `pending`.
    stored: RefCell<HashMap<(String, String), Option<Value>>>,
    /// Lists of children as stored, by entity, `via` field and parent id.
    kids: RefCell<HashMap<(String, String, String), Children>>,
    needed: RefCell<HashMap<String, Needed>>,
    #[allow(clippy::type_complexity)]
    pub(crate) worked: RefCell<HashMap<(String, String, usize, usize, String), Value>>,
    /// A write not stored yet, seen as if it were: (entity, id, the record's
    /// data, or `None` for a delete). Used to check a parent's rules against
    /// a change to one of its parts before that change is stored.
    pub pending: Option<(String, String, Option<Value>)>,
    /// Kept totals (`store: true` rollups) read so far, by entity, id and name, as stored.
    kept: RefCell<HashMap<(String, String, String), i64>>,
    /// Totals calculated against contract definitions that are not built yet.
    unbuilt_rollups: RollupTotals,
}

impl<'a> Loader<'a> {
    pub fn new(db: &'a Connection, contract: &'a Value) -> Loader<'a> {
        Loader {
            db,
            contract,
            cache: RefCell::new(HashMap::new()),
            stored: RefCell::new(HashMap::new()),
            kids: RefCell::new(HashMap::new()),
            needed: RefCell::new(HashMap::new()),
            worked: RefCell::new(HashMap::new()),
            pending: None,
            kept: RefCell::new(HashMap::new()),
            unbuilt_rollups: BTreeMap::new(),
        }
    }

    #[cfg(feature = "test-hooks")]
    pub fn stored_len(&self) -> usize { self.stored.borrow().len() }

    /// A loader that sees the database as it would be after one more write:
    /// record `id` of `ent` holding `data`, or gone when `data` is `None`.
    pub fn with_pending(db: &'a Connection, contract: &'a Value, ent: &str, id: &str, data: Option<Value>) -> Loader<'a> {
        let mut l = Loader::new(db, contract);
        l.pending = Some((ent.to_string(), id.to_string(), data));
        l
    }

    pub(crate) fn with_rollup_totals(mut self, totals: RollupTotals) -> Self {
        self.unbuilt_rollups = totals;
        self
    }

    /// Cache only the server's raw database record, never a caller's projection.
    pub fn know_stored(&self, ent: &str, rec: &Value) {
        if let Some(id) = rec.get("id").and_then(Value::as_str) {
            self.stored.borrow_mut().insert((ent.into(), id.into()), Some(rec.clone()));
        }
    }

    pub fn prefetch_children(&self, ent: &str, via: &str, parents: &[String]) {
        let missing: BTreeSet<String> = parents.iter().filter(|p| !self.kids.borrow().contains_key(&(ent.into(), via.into(), (*p).clone()))).cloned().collect();
        let missing: Vec<String> = missing.into_iter().collect();
        for chunk in missing.chunks(100) {
            let marks = (1..=chunk.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",");
            let sql = format!("SELECT id, data, {} FROM \"{}\" WHERE {} IN ({}) ORDER BY {}", self.db.data_field(via), ent, self.db.data_field(via), marks, if self.db.is_postgres() { "created_at, id" } else { "rowid" });
            let mut grouped: HashMap<String, Children> = chunk.iter().map(|p| (p.clone(), vec![])).collect();
            if let Ok(mut st) = self.db.prepare(&sql) {
                let params = chunk.iter().map(crate::db::ToParam::to_param).collect::<Vec<_>>();
                if let Ok(rows) = st.query_map(params, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
                    for (id, data, parent) in rows.flatten() {
                        if let (Some(kids), Ok(data)) = (grouped.get_mut(&parent), serde_json::from_str(&data)) { kids.push((id, data)); }
                    }
                }
            }
            for (parent, kids) in grouped { self.kids.borrow_mut().insert((ent.into(), via.into(), parent), kids); }
        }
    }

    pub fn prefetch_rollups(&self, ent: &str, edef: &Value, ids: &[String], only: Option<&BTreeSet<String>>, depth: usize) {
        let mut groups = BTreeSet::new();
        for (name, c) in edef.get("computed").and_then(Value::as_object).into_iter().flatten() {
            if only.is_some_and(|s| !s.contains(name)) { continue; }
            // a kept total is one row per record, read for the whole page at once; its children are not needed
            if crate::stored_rollups::is_stored(c) {
                let found = crate::stored_rollups::read_many(self.db, ent, name, ids);
                let mut kept = self.kept.borrow_mut();
                for id in ids { kept.insert((ent.to_string(), id.clone(), name.clone()), found.get(id).copied().unwrap_or(0)); }
                continue;
            }
            if let (Some(child), Some(via)) = (c.pointer("/rollup/entity").and_then(Value::as_str), c.pointer("/rollup/via").and_then(Value::as_str)) { groups.insert((child, via)); }
        }
        for (child, via) in groups {
            let Some(cdef) = entity(self.contract, child) else { continue };
            self.prefetch_children(child, via, ids);
            let children: Vec<(String, Value)> = ids.iter().flat_map(|id| self.children(child, via, id)).collect();
            if depth + 1 < crate::ROLLUP_DEPTH {
                self.prefetch_rollups(child, cdef, &children.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(), None, depth + 1);
            }
            self.prefetch_links(child, cdef, &children.into_iter().map(|(_, r)| r).collect::<Vec<_>>());
        }
    }

    pub fn prefetch_links(&self, _ent: &str, edef: &Value, recs: &[Value]) {
        let needed = prefixes(self.contract, edef, &paths(edef));
        let mut owners: HashMap<Vec<String>, Vec<Value>> = HashMap::new();
        owners.insert(vec![], recs.to_vec());
        for (pre, target, _) in needed {
            let ids: BTreeSet<String> = owners.get(&pre[..pre.len()-1]).into_iter().flatten().filter_map(|r| r.get(&pre[pre.len()-1]).and_then(Value::as_str)).filter(|s| !s.is_empty()).map(String::from).collect();
            let missing: Vec<String> = ids.iter().filter(|id| !self.stored.borrow().contains_key(&(target.clone(), (*id).clone()))).cloned().collect();
            for chunk in missing.chunks(100) {
                let marks = (1..=chunk.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",");
                let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{target}\" WHERE id IN ({marks})");
                for id in chunk { self.stored.borrow_mut().insert((target.clone(), id.clone()), None); }
                if let Ok(mut st) = self.db.prepare(&sql) {
                    if let Ok(rows) = st.query_map(chunk.iter().map(crate::db::ToParam::to_param).collect::<Vec<_>>(), |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))) {
                        for r in rows.flatten() { self.know_stored(&target, &r); }
                    }
                }
            }
            let rows = ids.iter().filter_map(|id| self.stored.borrow().get(&(target.clone(), id.clone())).cloned().flatten()).collect();
            owners.insert(pre, rows);
        }
    }

    /// The children of `ent` whose `via` is `parent`, as `(id, data)`, with the
    /// pending write (if any) applied.
    pub fn children(&self, ent: &str, via: &str, parent: &str) -> Vec<(String, Value)> {
        let key = (ent.to_string(), via.to_string(), parent.to_string());
        let cached = self.kids.borrow().get(&key).cloned();
        let mut out = match cached {
            Some(v) => v,
            None => {
                let sql = format!("SELECT id, data FROM \"{}\" WHERE {} = ?1 ORDER BY {}", ent, self.db.data_field(via), if self.db.is_postgres() { "created_at, id" } else { "rowid" });
                let mut out: Vec<(String, Value)> = vec![];
                if let Ok(mut st) = self.db.prepare(&sql) {
                    if let Ok(rows) = st.query_map(crate::params![parent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                        for (cid, data) in rows.flatten() {
                            if let Ok(v) = serde_json::from_str::<Value>(&data) {
                                out.push((cid, v));
                            }
                        }
                    }
                }
                self.kids.borrow_mut().insert(key, out.clone());
                out
            }
        };
        if let Some((pent, pid, pdata)) = &self.pending {
            if pent == ent {
                out.retain(|(cid, _)| cid != pid);
                if let Some(d) = pdata {
                    if d.get(via).and_then(|v| v.as_str()) == Some(parent) {
                        out.push((pid.clone(), d.clone()));
                    }
                }
            }
        }
        out
    }

    /// Puts into `rec` every linked record the rules of `ent` read. `depth` is
    /// how many links away from the record being worked on `rec` itself is.
    pub fn attach(&self, ent: &str, edef: &Value, rec: &mut Value, depth: usize) {
        self.attach_for(ent, edef, rec, depth, None);
    }

    /// `attach`, plus the linked records a rollup's `where` (`filter`) reads
    /// on this record, which its own rules may not read at all.
    pub fn attach_for(&self, ent: &str, edef: &Value, rec: &mut Value, depth: usize, filter: Option<&str>) {
        self.attach_for_all(ent, edef, rec, depth, &filter.into_iter().collect::<Vec<_>>());
    }

    pub fn attach_for_all(&self, ent: &str, edef: &Value, rec: &mut Value, depth: usize, filters: &[&str]) {
        let key = format!("{}\n{}", ent, filters.join("\n"));
        let cached = self.needed.borrow().get(&key).cloned();
        let needed = match cached {
            Some(n) => n,
            None => {
                let mut exprs = expressions(edef);
                exprs.extend(filters.iter().map(|f| (*f, false)));
                let n = prefixes(self.contract, edef, &paths_of(edef, exprs));
                self.needed.borrow_mut().insert(key, n.clone());
                n
            }
        };
        if needed.is_empty() {
            return;
        }
        let links = self.links(rec, &needed, depth);
        if let Some(o) = rec.as_object_mut() {
            o.insert(LINKS_KEY.into(), Value::Object(links));
        }
    }

    fn links(&self, rec: &Value, needed: &[(Vec<String>, String, bool)], depth: usize) -> Map<String, Value> {
        let mut links = Map::new();
        for (pre, target, computed) in needed {
            let owner = if pre.len() == 1 { Some(rec) } else { links.get(&pre[..pre.len() - 1].join(".")) };
            let id = owner.and_then(|o| o.get(&pre[pre.len() - 1])).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from);
            let v = match id {
                Some(id) => self.load(target, &id, depth, *computed),
                None => self.empty(target),
            };
            links.insert(pre.join("."), v);
        }
        links
    }

    /// The value `path` reads from `rec` now, e.g. for a move's `set` or a
    /// document number. `Null` when the path cannot be followed.
    pub fn value(&self, edef: &Value, rec: &Value, path: &[String]) -> Value {
        if path.len() < 2 {
            return rec.get(&path[0]).cloned().unwrap_or(Value::Null);
        }
        let needed = prefixes(self.contract, edef, &[path.to_vec()]);
        if needed.len() != path.len() - 1 {
            return Value::Null;
        }
        let links = self.links(rec, &needed, 0);
        links.get(&path[..path.len() - 1].join(".")).and_then(|r| r.get(&path[path.len() - 1])).cloned().unwrap_or(Value::Null)
    }

    /// A linked record as rules see it: every declared field present (text
    /// `''`, others `null`). With `computed`, its rollups and computed values
    /// are worked out; without, they read `null` (no path reads them, and a
    /// copy stored with the record is never handed out).
    fn load(&self, ent: &str, id: &str, depth: usize, computed: bool) -> Value {
        // keyed by depth too: a copy worked out deep has its own links cut
        // off, so it must not be handed to a shallower reader
        let key = (ent.to_string(), id.to_string(), computed.then_some(depth));
        if let Some(v) = self.cache.borrow().get(&key) {
            return v.clone();
        }
        let Some(tdef) = entity(self.contract, ent) else { return Value::Null };
        let stored = match &self.pending {
            Some((pent, pid, pdata)) if pent == ent && pid == id => pdata.as_ref().map(|d| {
                let mut d = d.clone();
                if let Some(o) = d.as_object_mut() {
                    o.insert("id".into(), Value::String(id.to_string()));
                }
                d
            }),
            _ => self.stored(ent, id),
        };
        let Some(mut rec) = stored else { return self.empty(ent) };
        let names: Vec<String> = tdef.get("computed").and_then(|c| c.as_object()).into_iter().flat_map(|c| c.keys().cloned()).collect();
        if computed && !names.is_empty() {
            crate::rollups_with(self, ent, tdef, Some(id), &mut rec, depth + 1);
            if depth + 1 < MAX_DEPTH {
                self.attach(ent, tdef, &mut rec, depth + 1);
            }
            keelson_engine::apply_computed(tdef, &mut rec);
        } else if let Some(o) = rec.as_object_mut() {
            for n in names {
                o.insert(n, Value::Null);
            }
        }
        let v = bound(tdef, rec);
        self.cache.borrow_mut().insert(key, v.clone());
        v
    }

    /// The value of the kept total `name` of record `id` of `ent` (a rollup
    /// with `store: true`): one row, read once, plus what the pending write
    /// (if it is one of the rollup's children) would change. A record not
    /// stored yet (`id` is `None`) has nothing counted towards it.
    pub fn kept_rollup(&self, ent: &str, name: &str, id: Option<&str>) -> Value {
        let Some(d) = crate::stored_rollups::def(self.contract, ent, name) else { return Value::Null };
        let Some(id) = id else { return d.shown(0) };
        if let Some(totals) = self.unbuilt_rollups.get(&(ent.to_string(), name.to_string())) {
            return d.shown(totals.get(id).copied().unwrap_or(0));
        }
        let key = (ent.to_string(), id.to_string(), name.to_string());
        let cached = self.kept.borrow().get(&key).copied();
        let mut v = cached.unwrap_or_else(|| {
            let v = crate::stored_rollups::read(self.db, ent, id, name);
            self.kept.borrow_mut().insert(key, v);
            v
        });
        if let Some((pent, pid, pdata)) = &self.pending {
            if pent == d.child {
                let old = self.stored(pent, pid);
                v += d.deltas(old.as_ref(), pdata.as_ref()).get(id).copied().unwrap_or(0);
            }
        }
        d.shown(v)
    }

    /// Record `id` of `ent` as stored, read once.
    pub(crate) fn stored(&self, ent: &str, id: &str) -> Option<Value> {
        let key = (ent.to_string(), id.to_string());
        if let Some(v) = self.stored.borrow().get(&key) {
            return v.clone();
        }
        let v = crate::get_one(self.db, ent, id).ok();
        self.stored.borrow_mut().insert(key, v.clone());
        v
    }

    fn empty(&self, ent: &str) -> Value {
        entity(self.contract, ent).map(|d| bound(d, Value::Object(Map::new()))).unwrap_or(Value::Null)
    }
}

pub(crate) fn bound(tdef: &Value, rec: Value) -> Value {
    let mut b = keelson_engine::bindings(tdef, &rec);
    if let Some(o) = b.as_object_mut() {
        o.remove(CLOCK_KEY);
        o.remove(LINKS_KEY);
        for name in tdef.get("computed").and_then(|c| c.as_object()).into_iter().flat_map(|c| c.keys()) {
            o.entry(name.clone()).or_insert(Value::Null);
        }
    }
    b
}

// ---- finding records by a value: `find` and `count`, in automations
//
// A lookup above follows a link the record holds; `find(Contact, email,
// sender)` instead looks for the records whose field equals a value. Only an
// automation run provides it (`keelson_expr::eval_with`), as its role, and
// within bounds: an indexed field, a few hundred records read, a few dozen
// lookups per run.

/// The most `find` and `count` one automation run may make.
pub const MAX_FINDS: usize = 20;

/// The most records one `find` or `count` reads; past that it gives nothing.
pub const MAX_MATCHES: usize = 200;

/// The most values one `find` or `count` matches at once (a list of
/// addresses); past that it gives nothing.
pub const MAX_VALUES: usize = 50;

/// Is `field` of `edef` an email field, matched ignoring case and the spaces around it?
pub fn email_field(edef: &Value, field: &str) -> bool {
    let t = edef.pointer(&format!("/fields/{}/type", field)).or_else(|| edef.pointer(&format!("/computed/{}/type", field)));
    t.and_then(|t| t.as_str()) == Some("email")
}

/// Can records of `ename` be found by `field`? A stored field, or a computed
/// one kept with the record (`index: true`), with an index. The error is for
/// the contract check.
pub fn findable(contract: &Value, ename: &str, field: &str) -> Result<(), String> {
    let Some(edef) = entity(contract, ename) else { return Err(format!("`{}` is not an entity", ename)) };
    if field == "id" {
        return Ok(());
    }
    let stored = edef.pointer(&format!("/fields/{}", field)).is_some();
    let computed = edef.pointer(&format!("/computed/{}", field)).is_some();
    if !stored && !computed {
        return Err(format!("`{}` is not a field of {}", field, ename));
    }
    if !crate::indexed_fields(edef).iter().any(|f| f == field) {
        let how = if computed { "mark the computed field `index: true` (it is then kept with each record)" } else { "mark it `index: true`" };
        return Err(format!("{}.{} has no index, so finding by it would read every {}; {}", ename, field, ename, how));
    }
    Ok(())
}

/// The SQL that reads `field` for matching: an email field lower-cased and
/// trimmed (it has an index on exactly that, `ensure_indexes`).
pub fn match_sql(db: &Connection, edef: &Value, field: &str) -> String {
    if field == "id" {
        return "id".into();
    }
    if email_field(edef, field) {
        format!("lower(trim({}))", db.data_field(field))
    } else {
        db.data_field(field)
    }
}

/// Answers `find` and `count` for an automation run: as `actor` (the
/// automation's role), counting each against the run's `used`.
pub struct Finding<'a> {
    pub db: &'a Connection,
    pub contract: &'a Value,
    pub actor: &'a crate::auth::Actor,
    pub used: &'a std::cell::Cell<usize>,
}

impl Finding<'_> {
    /// `first(...)`: the records found with their computed values worked out,
    /// those the condition holds for, ordered by `by` (empty values last, then
    /// by id): the first one's id, or its `pick`.
    fn first(&self, q: &keelson_expr::Find, edef: &Value, by: &str, found: Vec<Value>) -> Value {
        let (field, desc) = match by.strip_prefix('-') {
            Some(f) => (f, true),
            None => (by, false),
        };
        let filter = q.filter.and_then(|w| keelson_expr::parse(w).ok());
        let loader = Loader::new(self.db, self.contract);
        let mut rows: Vec<Value> = found
            .into_iter()
            .map(|r| crate::fresh_with(&loader, q.entity, edef, r))
            .filter(|r| match &filter {
                Some(w) => keelson_expr::eval(w, &bound(edef, r.clone())).ok() == Some(Value::Bool(true)),
                None => true,
            })
            .collect();
        let key = |r: &Value| r.get(field).cloned().filter(|v| !v.is_null() && v.as_str() != Some(""));
        rows.sort_by(|a, b| {
            let o = match (key(a), key(b)) {
                (Some(x), Some(y)) => {
                    let o = match (x.as_f64(), y.as_f64()) {
                        (Some(m), Some(n)) => m.partial_cmp(&n).unwrap_or(std::cmp::Ordering::Equal),
                        _ => x.to_string().cmp(&y.to_string()),
                    };
                    if desc { o.reverse() } else { o }
                }
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            };
            o.then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        let out = rows.first().map(|r| r.get(q.pick.unwrap_or("id")).cloned().unwrap_or(Value::Null)).unwrap_or(Value::Null);
        crate::automations::run::trace(serde_json::json!({"kind": "lookup", "function": "first", "entity": q.entity, "field": q.field, "value": q.value, "by": by, "where": q.filter, "pick": q.pick,
            "matched": rows.iter().filter_map(|r| r.get("id").cloned()).collect::<Vec<_>>(), "found": out}));
        out
    }
}

impl keelson_expr::Finder for Finding<'_> {
    fn find(&self, q: &keelson_expr::Find) -> Result<Value, keelson_expr::ExprError> {
        let fail = |m: String| Err(keelson_expr::ExprError(m));
        let what = if q.count { "count" } else if q.by.is_some() { "first" } else { "find" };
        // past a bound there is no single answer: nothing, never part of one
        let nothing = Value::Null;
        self.used.set(self.used.get() + 1);
        if self.used.get() > MAX_FINDS {
            return fail(format!("{}(): one run may make at most {} lookups (find, count and unique_code)", what, MAX_FINDS));
        }
        let Some(edef) = entity(self.contract, q.entity) else { return fail(format!("{}(): `{}` is not an entity", what, q.entity)) };
        let field_type = edef["fields"].get(q.field).or_else(|| edef["computed"].get(q.field)).and_then(|f| f["type"].as_str());
        let numeric = matches!(field_type, Some("number" | "money"));
        let email = email_field(edef, q.field);
        let norm = |s: &str| if email { s.trim().to_ascii_lowercase() } else { s.to_string() };
        let mut values: Vec<String> = vec![];
        let list = q.value.as_array();
        for v in list.map_or(std::slice::from_ref(q.value), Vec::as_slice) {
            match (v, numeric) {
                (Value::Null, _) | (Value::String(_), true) => {}
                (Value::String(s), false) => values.push(norm(s)),
                (Value::Number(n), true) => {
                    // Use the same numeric precision as the SQL sort key when deduping.
                    let n = n.as_f64().unwrap();
                    values.push(if n == 0.0 { "0".into() } else { n.to_string() });
                }
                (Value::Number(_), false) => return fail(format!("{}(): {}.{} holds text. The value to match must be text, not a number", what, q.entity, q.field)),
                (v, _) => {
                    let expected = match (numeric, list.is_some()) {
                        (true, true) => "the values to match must be numbers",
                        (true, false) => "the value to match must be a number or a list of numbers",
                        (false, true) => "the values to match must be text",
                        (false, false) => "the value to match must be text or a list of text",
                    };
                    return fail(format!("{}(): {}, not {}", what, expected, keelson_expr::kind_of(v)));
                }
            }
        }
        values.retain(|v| !v.is_empty());
        values.sort();
        values.dedup();
        if values.is_empty() {
            return Ok(if q.count { Value::from(0) } else { Value::Null });
        }
        if values.len() > MAX_VALUES {
            return Ok(nothing);
        }
        // as the role: a record, or a field, it may not read is not found
        let a = crate::access::hidden(self.contract, edef, self.actor);
        let hidden = |f: &str| f != "id" && a.contains(f);
        let first_reads: Vec<String> = match q.by {
            Some(by) => {
                let mut v = vec![by.trim_start_matches('-').to_string()];
                if let Some(w) = q.filter.and_then(|w| keelson_expr::parse(w).ok()) {
                    v.extend(keelson_expr::references(&w).0);
                }
                v
            }
            None => vec![],
        };
        if !crate::access::may_ever(self.contract, edef, self.actor, "read") || hidden(q.field) || q.pick.is_some_and(hidden) || first_reads.iter().any(|f| hidden(f)) {
            return Ok(if q.count { Value::from(0) } else { Value::Null });
        }
        let col = if numeric { self.db.sort_key(q.field, crate::db::SortKind::Number) } else { match_sql(self.db, edef, q.field) };
        let marks: Vec<String> = (1..=values.len()).map(|i| match (numeric, self.db.is_postgres()) {
            // Keep the PostgreSQL parameter typed as text for Param::Text.
            (true, true) => format!("CAST(?{i}::text AS DOUBLE PRECISION)"),
            (true, false) => format!("CAST(?{i} AS REAL)"),
            (false, _) => format!("?{i}"),
        }).collect();
        let sql = format!(
            "SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE {} IN ({}) ORDER BY id LIMIT {}",
            q.entity,
            col,
            marks.join(", "),
            MAX_MATCHES + 1
        );
        let params: Vec<crate::db::Param> = values.into_iter().map(crate::db::Param::Text).collect();
        let rows: Vec<Value> = {
            let mut st = self.db.prepare(&sql).map_err(|e| keelson_expr::ExprError(format!("{}(): {}", what, e.message)))?;
            st.query_map(crate::db::Params(params), |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?)))
                .map_err(|e| keelson_expr::ExprError(format!("{}(): {}", what, e.message)))?
                .flatten()
                .collect()
        };
        if rows.len() > MAX_MATCHES {
            return Ok(nothing);
        }
        let found = crate::access::readable(&crate::access::Links::new(self.db, self.contract), edef, self.actor, rows);
        if q.count {
            crate::automations::run::trace(serde_json::json!({"kind": "lookup", "function": what, "entity": q.entity, "field": q.field, "value": q.value,
                "matched": found.iter().filter_map(|r| r.get("id").cloned()).collect::<Vec<_>>(), "found": found.len()}));
            return Ok(Value::from(found.len()));
        }
        if let Some(by) = q.by {
            return Ok(self.first(q, edef, by, found));
        }
        let mut answers: Vec<Value> = vec![];
        for r in &found {
            let v = match q.pick {
                None => r.get("id").cloned().unwrap_or(Value::Null),
                Some(p) => r.get(p).cloned().unwrap_or(Value::Null),
            };
            // `find(...).field`: the records that have no value for it say nothing
            if v.is_null() || v.as_str() == Some("") {
                continue;
            }
            if !answers.contains(&v) {
                answers.push(v);
            }
        }
        let out = if answers.len() == 1 { answers.remove(0) } else { Value::Null };
        crate::automations::run::trace(serde_json::json!({"kind": "lookup", "function": what, "entity": q.entity, "field": q.field, "value": q.value, "pick": q.pick,
            "matched": found.iter().filter_map(|r| r.get("id").cloned()).collect::<Vec<_>>(), "found": out}));
        Ok(out)
    }

    /// For `unique_code`: which of `values` are taken, among all the records
    /// (not only those the role may read: a code must not repeat, and the
    /// answer says only that a code is in use). One lookup.
    fn taken(&self, entity: &str, field: &str, values: &[String]) -> Result<Vec<String>, keelson_expr::ExprError> {
        let fail = |m: String| Err(keelson_expr::ExprError(m));
        self.used.set(self.used.get() + 1);
        if self.used.get() > MAX_FINDS {
            return fail(format!("unique_code(): one run may make at most {} lookups (find, count and unique_code)", MAX_FINDS));
        }
        let Some(edef) = crate::lookups::entity(self.contract, entity) else { return fail(format!("unique_code(): `{}` is not an entity", entity)) };
        if values.is_empty() {
            return Ok(vec![]);
        }
        let col = match_sql(self.db, edef, field);
        let marks: Vec<String> = (1..=values.len()).map(|i| format!("?{}", i)).collect();
        let sql = format!("SELECT DISTINCT {} FROM \"{}\" WHERE {} IN ({})", col, entity, col, marks.join(", "));
        let params: Vec<crate::db::Param> = values.iter().cloned().map(crate::db::Param::Text).collect();
        let mut st = self.db.prepare(&sql).map_err(|e| keelson_expr::ExprError(format!("unique_code(): {}", e.message)))?;
        let rows = st.query_map(crate::db::Params(params), |r| r.get::<_, String>(0)).map_err(|e| keelson_expr::ExprError(format!("unique_code(): {}", e.message)))?;
        Ok(rows.flatten().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn contract() -> Value {
        json!({"entities": {
            "Region": {"fields": {"code": {"type": "text"}}},
            "Customer": {"fields": {"name": {"type": "text"}, "region": {"type": "ref", "entity": "Region"}, "credit_limit": {"type": "money"}},
                "computed": {"double": {"type": "money", "expr": "credit_limit * 2"}}},
            "Order": {"fields": {"customer": {"type": "ref", "entity": "Customer"}, "amount": {"type": "money"}, "note": {"type": "text"}},
                "computed": {"region_code": {"type": "text", "expr": "customer.region.code"}},
                "invariants": [{"id": "limit", "expr": "amount <= customer.credit_limit"}],
                "lifecycle": {"field": "status", "transitions": [{"name": "go", "from": ["A"], "to": "B", "guard": "user.name != '' && customer.double > 0"}]}}
        }})
    }

    fn p(s: &str) -> Vec<String> {
        s.split('.').map(String::from).collect()
    }

    #[test]
    fn paths_are_followed_and_mistakes_named() {
        let c = contract();
        let order = &c["entities"]["Order"];
        let t = resolve(&c, order, &p("customer.region.code")).unwrap();
        assert_eq!((t.entity, t.computed), ("Region", false));
        assert!(resolve(&c, order, &p("customer.double")).unwrap().computed);
        assert_eq!(check_path(&c, order, &p("customer.credt_limit")).unwrap(), "`customer.credt_limit`: `credt_limit` is not a field of Customer");
        assert!(check_path(&c, order, &p("amount.x")).unwrap().contains("`amount` is not a link"));
        assert!(check_path(&c, order, &p("customer.name.x")).unwrap().contains("`name` of Customer is not a link"));
        assert!(check_path(&c, order, &p("nope.x")).is_none(), "reported as an unknown field elsewhere");
        assert!(check_path(&c, order, &p("amount")).is_none());
        assert_eq!(paths(order), vec![p("customer.region.code"), p("customer.credit_limit"), p("customer.double")]);
        let pre: Vec<String> = prefixes(&c, order, &paths(order)).into_iter().map(|(p, e, x)| format!("{}:{}:{}", p.join("."), e, x)).collect();
        assert_eq!(pre, ["customer:Customer:true", "customer.region:Region:false"], "Customer's computed `double` is read");
        let only_stored: Vec<bool> = prefixes(&c, order, &[p("customer.credit_limit")]).into_iter().map(|n| n.2).collect();
        assert_eq!(only_stored, [false], "a stored field needs no computed values");
    }

    #[test]
    fn a_path_longer_than_the_limit_is_refused() {
        let c = json!({"entities": {"N": {"fields": {"next": {"type": "ref", "entity": "N"}, "v": {"type": "number"}}}}});
        let n = &c["entities"]["N"];
        assert!(resolve(&c, n, &p("next.next.next.v")).is_ok());
        assert!(resolve(&c, n, &p("next.next.next.next.v")).unwrap_err().contains("at most 3 links"));
    }
}
