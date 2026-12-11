//! Record-backed layouts. Selection runs with engine rights. A preview
//! authorizes its explicitly requested record and source field before parsing the source.
use super::{check_layout, defs, not_found, order, readable};
use crate::auth::Actor;
use crate::db::OptionalExtension;
use crate::lookups::Loader;
use crate::{access, dberr, params, ApiErr, Connection};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

const SECTIONS: [&str; 3] = ["layout", "page", "style"];
pub(crate) const DRAW_ERROR: &str = "this document's template is not valid; ask someone who manages templates";
pub(crate) const WRITE_ERROR: &str = "this change would put an invalid document template in use; ask someone who manages templates";
pub(crate) const TEMPLATE_ERROR_CODE: &str = "invalid_document_template";

pub(super) enum Disclosure<'a> {
    Full,
    Draw(&'a Actor),
    Write(&'a Actor),
}

pub(super) struct Diagnostic {
    entity: String,
    id: String,
    source: String,
    error: ApiErr,
}

impl Diagnostic {
    fn allowed(&self, loader: &Loader, disclosure: &Disclosure) -> bool {
        let actor = match disclosure {
            Disclosure::Full => return true,
            Disclosure::Draw(actor) | Disclosure::Write(actor) => actor,
        };
        if actor.all_data {
            return true;
        }
        if let Disclosure::Write(_) = disclosure {
            if let Some(visible) = WRITE_ACCESS.with(|scope| scope.borrow().as_ref()?.readable(&self.entity, &self.id, &self.source)) {
                return visible;
            }
        }
        let edef = &loader.contract["entities"][&self.entity];
        if access::hidden(loader.contract, edef, actor).contains(&self.source) {
            return false;
        }
        let existing = crate::get_one(loader.db, &self.entity, &self.id).ok();
        let pending = loader.pending.as_ref().filter(|(entity, id, _)| *entity == self.entity && *id == self.id)
            .and_then(|(_, _, rec)| rec.as_ref());
        existing.as_ref().or(pending)
            .is_some_and(|rec| access::can(loader.db, loader.contract, edef, actor, "read", rec))
    }

    pub(super) fn answer(mut self, loader: &Loader, disclosure: &Disclosure) -> ApiErr {
        if matches!(disclosure, Disclosure::Write(_)) {
            self.error.1 = TEMPLATE_ERROR_CODE;
        }
        let message = match disclosure {
            Disclosure::Draw(_) => DRAW_ERROR,
            _ => WRITE_ERROR,
        };
        if case_error(message) {
            return self.error;
        }
        if !matches!(disclosure, Disclosure::Full) {
            log_diagnostic(&self.error.2);
        }
        if self.allowed(loader, disclosure) {
            return self.error;
        }
        (self.error.0, TEMPLATE_ERROR_CODE, message.into(), None)
    }
}

thread_local! {
    static LOGGER: std::cell::Cell<fn(&str)> = std::cell::Cell::new(|message| eprintln!("keelson: {message}"));
}

/// Install the host's log sink on this thread (the Worker uses console.error).
pub fn set_logger(log: fn(&str)) {
    LOGGER.with(|logger| logger.set(log));
}

pub(crate) fn log_diagnostic(message: &str) {
    LOGGER.with(|logger| logger.get()(message));
}

pub(super) enum SelectionError {
    Template(Diagnostic),
    Database(ApiErr),
}

impl SelectionError {
    fn answer(self, loader: &Loader, disclosure: &Disclosure) -> ApiErr {
        match self {
            Self::Template(error) => error.answer(loader, disclosure),
            Self::Database(error) => error,
        }
    }
}

// Cases use scratch databases. They need the diagnostic to check expectations,
// and record its kind so a proposal report can withhold it from a viewer.
thread_local! {
    static CASE_ERROR: std::cell::Cell<Option<Option<&'static str>>> = const { std::cell::Cell::new(None) };
}

fn case_error(message: &'static str) -> bool {
    CASE_ERROR.with(|state| {
        let Some(previous) = state.get() else { return false };
        state.set(Some(previous.or(Some(message))));
        true
    })
}

pub(crate) fn case_diagnostics<T>(run: impl FnOnce() -> T) -> (T, Option<&'static str>) {
    struct Restore(Option<Option<&'static str>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CASE_ERROR.with(|state| state.set(self.0));
        }
    }
    let _restore = Restore(CASE_ERROR.with(|state| state.replace(Some(None))));
    let result = run();
    (result, CASE_ERROR.with(|state| state.get().flatten()))
}

pub(super) fn check(contract: &Value, at: &str, ddef: &Value, from: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    if ddef.get("layout").is_none() {
        errors.push(format!("{at}: layout_from needs a fallback layout"));
    }
    if ddef.get("template").is_some() {
        errors.push(format!("{at}: layout_from cannot be used with an HTML template"));
    }
    let at = format!("{at}.layout_from");
    let Some(options) = from.as_object() else {
        errors.push(format!("{at}: must be a map with entity, source, where and sort"));
        return errors;
    };
    for key in options
        .keys()
        .filter(|k| !["entity", "source", "where", "sort"].contains(&k.as_str()))
    {
        errors.push(format!("{at}: unknown option `{key}`"));
    }
    let ent = from["entity"].as_str().unwrap_or_default();
    let Some(edef) = contract["entities"].get(ent) else {
        errors.push(format!("{at}.entity: `{ent}` is not an entity"));
        return errors;
    };
    let source = from["source"].as_str().unwrap_or_default();
    if edef["fields"][source]["type"] != "text" {
        errors.push(format!("{at}.source: `{source}` must be a stored text field of {ent}"));
    }
    match from["where"].as_str() {
        Some(expr) => {
            let path = format!("{at}.where");
            errors.extend(crate::changes::expr_errors(contract, &path, ent, edef, expr, &crate::META));
            if keelson_expr::parse(expr).is_ok_and(|ast| keelson_expr::paths(&ast).iter().any(|p| p.len() > 1)) {
                errors.push(format!(
                    "{path}: use only {ent}'s own fields. Read linked values through a computed field."
                ));
            }
        }
        None => errors.push(format!("{at}.where: must be an expression over {ent}'s fields")),
    }
    let sort = from["sort"].as_str().unwrap_or_default();
    let field = sort.strip_prefix('-').unwrap_or(sort);
    if !crate::declared(edef, field) || crate::is_file_field(edef, field) {
        errors.push(format!("{at}.sort: `{sort}` must name a sortable field of {ent}"));
    }
    errors
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TemplateRef {
    pub entity: String,
    pub id: String,
    pub version: i64,
}

impl TemplateRef {
    pub fn to_json(&self) -> Value {
        json!({"entity": self.entity, "id": self.id, "version": self.version})
    }

    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let entity = value["entity"].as_str()?.to_string();
        let id = value["id"].as_str()?.to_string();
        let version = value["version"].as_i64()?;
        (value.as_object()?.len() == 3 && !entity.is_empty() && !id.is_empty() && version > 0).then_some(Self { entity, id, version })
    }
}

struct Selector<'a> {
    entity: &'a str,
    source: &'a str,
    condition: keelson_expr::Expr,
    sort: &'a str,
    descending: bool,
}

impl<'a> Selector<'a> {
    fn new(ddef: &'a Value) -> Result<Option<Self>, ApiErr> {
        let Some(from) = ddef.get("layout_from") else { return Ok(None) };
        let sort = from["sort"].as_str().unwrap_or_default();
        let condition = keelson_expr::parse(from["where"].as_str().unwrap_or_default())
            .map_err(|e| (422, "invalid_contract", format!("layout_from.where: {e}"), Some("contract".into())))?;
        Ok(Some(Self {
            entity: from["entity"].as_str().unwrap_or_default(),
            source: from["source"].as_str().unwrap_or_default(),
            condition,
            sort: sort.strip_prefix('-').unwrap_or(sort),
            descending: sort.starts_with('-'),
        }))
    }

    /// In sort order, with missing values last and ties ordered by id.
    fn rows(&self, loader: &Loader) -> Result<Vec<Value>, SelectionError> {
        let db = loader.db;
        let ent = self.entity;
        let mut statement = db
            .prepare(&format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\""))
            .map_err(|e| SelectionError::Database(dberr(e)))?;
        let mut rows = statement
            .query_map(params![], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(|e| SelectionError::Database(dberr(e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| SelectionError::Database(dberr(e)))?;
        let pending = loader.pending.as_ref().filter(|(entity, _, _)| entity == ent);
        if let Some((_, id, _)) = pending {
            rows.retain(|(rid, ..)| rid != id);
        }
        let mut records = Vec::with_capacity(rows.len());
        for (id, version, created, updated, source) in rows {
            let data = serde_json::from_str::<serde_json::Map<String, Value>>(&source)
                .map_err(|e| SelectionError::Template(self.error(&id, format!("could not read the record: {e}"))))?;
            let mut record = data;
            record.extend([
                ("id".into(), Value::from(id)),
                ("version".into(), Value::from(version)),
                ("created_at".into(), json!(created)),
                ("updated_at".into(), json!(updated)),
            ]);
            records.push(Value::Object(record));
        }
        if let Some(record) = pending.and_then(|(_, _, rec)| rec.as_ref()) {
            records.push(record.clone());
        }
        Ok(records)
    }

    fn matches(&self, loader: &Loader) -> Result<Vec<Value>, SelectionError> {
        let ent = self.entity;
        let edef = &loader.contract["entities"][ent];
        let mut matches = Vec::new();
        let records = self.rows(loader)?;
        for record in records {
            let record = crate::fresh_with(loader, ent, edef, record);
            let selected = self.selects(&keelson_engine::bindings(edef, &record))
                .map_err(|e| SelectionError::Template(self.error(record_id(&record), format!("layout_from.where: {e}"))))?;
            if selected {
                matches.push(record);
            }
        }
        matches.sort_by(|a, b| {
            let compare = |ord: Ordering| if self.descending { ord.reverse() } else { ord };
            let value = match (a.get(self.sort).filter(|v| !v.is_null()), b.get(self.sort).filter(|v| !v.is_null())) {
                (Some(a), Some(b)) => compare(order(a, b)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
            value.then_with(|| compare(record_id(a).cmp(record_id(b))))
        });
        Ok(matches)
    }

    fn selects(&self, bindings: &Value) -> Result<bool, keelson_expr::ExprError> {
        keelson_expr::eval(&self.condition, bindings).map(|value| value == Value::Bool(true))
    }

    fn error(&self, id: &str, reason: impl std::fmt::Display) -> Diagnostic {
        Diagnostic {
            entity: self.entity.into(),
            id: id.into(),
            source: self.source.into(),
            error: (422, TEMPLATE_ERROR_CODE, format!("template {} `{id}`: {reason}", self.entity), Some(self.source.into())),
        }
    }
}

fn record_id(rec: &Value) -> &str {
    rec["id"].as_str().unwrap_or_default()
}

fn table_exists(db: &Connection, ent: &str) -> Result<bool, ApiErr> {
    let sql = if db.is_postgres() {
        "SELECT 1 FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = ?1"
    } else {
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1"
    };
    db.query_row(sql, params![ent], |_| Ok(()))
        .optional()
        .map(|r| r.is_some())
        .map_err(dberr)
}

fn apply_layout(contract: &Value, ent: &str, name: &str, ddef: &Value, selector: &Selector, record: &Value) -> Result<Value, Diagnostic> {
    checked_layout(contract, ent, name, ddef, &record[selector.source])
        .map_err(|errors| selector.error(record_id(record), errors.join("\n")))
}

/// Keep every block diagnostic even when a top-level key is wrong.
fn checked_layout(contract: &Value, ent: &str, name: &str, ddef: &Value, source: &Value) -> Result<Value, Vec<String>> {
    let src = source
        .as_str()
        .ok_or_else(|| vec!["the source must contain a YAML layout".into()])?;
    let source: Value = serde_yaml::from_str(src).map_err(|e| vec![format!("YAML parse error: {e}")])?;
    let source = source
        .as_object()
        .ok_or_else(|| vec!["the source must be a YAML map with layout and optional page and style".into()])?;
    let mut errors: Vec<String> = source
        .keys()
        .filter(|k| !SECTIONS.contains(&k.as_str()))
        .map(|k| format!("`{k}` is not allowed in a template source. Use layout, page and style."))
        .collect();
    let mut layout = ddef.as_object().cloned().unwrap_or_default();
    for key in SECTIONS {
        layout.remove(key);
        if let Some(section) = source.get(key) {
            layout.insert(key.into(), section.clone());
        }
    }
    let layout = Value::Object(layout);
    errors.extend(check_layout(contract, ent, name, &layout));
    if errors.is_empty() {
        Ok(layout)
    } else {
        Err(errors)
    }
}

pub(super) struct Resolved<'a> {
    pub definition: Cow<'a, Value>,
    pub template: Option<TemplateRef>,
    pub suppress_assets: bool,
    source: Option<&'a str>,
}

impl Resolved<'_> {
    pub(super) fn source_readable(&self, loader: &Loader, actor: &Actor) -> bool {
        match (&self.template, self.source) {
            (Some(template), Some(source)) => readable(loader.contract, loader.db, actor, &template.entity, &template.id)
                .is_ok_and(|(def, _)| !access::hidden(loader.contract, def, actor).contains(source)),
            _ => true,
        }
    }

    pub fn render_error(&self, loader: &Loader, disclosure: &Disclosure, mut error: ApiErr) -> ApiErr {
        if let (Some(template), Some(source), "render_failed") = (&self.template, self.source, error.1) {
            error.2 = format!("template {} `{}`: {}", template.entity, template.id, error.2);
            return Diagnostic { entity: template.entity.clone(), id: template.id.clone(), source: source.into(), error }
                .answer(loader, disclosure);
        }
        error
    }
}

/// The definition used by every live document reader. A missing match
/// returns the literal fallback. A selected but invalid layout is an error.
pub(super) fn resolve_definition<'a>(
    loader: &Loader,
    ent: &str,
    name: &str,
    ddef: &'a Value,
    preview: Option<(&Actor, &str)>,
    disclosure: &Disclosure,
) -> Result<Resolved<'a>, ApiErr> {
    let fallback = || Resolved {
        definition: Cow::Borrowed(ddef),
        template: None,
        suppress_assets: false,
        source: None,
    };
    let Some(selector) = Selector::new(ddef)? else {
        return if preview.is_some() {
            Err((
                422,
                "invalid_document_template",
                format!("document `{name}` has no layout_from"),
                Some("template".into()),
            ))
        } else {
            Ok(fallback())
        };
    };
    let (record, suppress_assets) = if let Some((actor, id)) = preview {
        let (edef, record) = readable(loader.contract, loader.db, actor, selector.entity, id)?;
        if access::hidden(loader.contract, edef, actor).contains(selector.source) {
            return Err(not_found(format!("{} `{id}` not found", selector.entity)));
        }
        // An unfinished or broken winner still counts as the selected record.
        let winner = selector.matches(loader).map_err(|e| e.answer(loader, disclosure))?.into_iter().next();
        let suppress = winner.as_ref().is_none_or(|r| {
            record_id(r) != record_id(&record) || r["version"] != record["version"] || r[selector.source] != record[selector.source]
        });
        (record, suppress)
    } else {
        let Some(record) = selector.matches(loader).map_err(|e| e.answer(loader, disclosure))?.into_iter().next() else {
            return Ok(fallback());
        };
        (record, false)
    };
    let definition = apply_layout(loader.contract, ent, name, ddef, &selector, &record).map_err(|e| e.answer(loader, disclosure))?;
    let template = TemplateRef {
        entity: selector.entity.into(),
        id: record_id(&record).into(),
        version: record["version"].as_i64().unwrap_or(1),
    };
    Ok(Resolved {
        definition: Cow::Owned(definition),
        template: Some(template),
        suppress_assets,
        source: Some(selector.source),
    })
}

fn documents(contract: &Value) -> impl Iterator<Item = (&str, String, Value)> {
    contract["entities"].as_object().into_iter().flatten().flat_map(|(ent, edef)| {
        defs(edef)
            .into_iter()
            .filter(|(_, d)| d.get("layout_from").is_some())
            .map(move |(name, def)| (ent.as_str(), name, def))
    })
}

pub(super) fn uses_of(loader: &Loader, actor: &Actor, entity: &str, id: &str) -> Result<Value, ApiErr> {
    let (template_def, record) = readable(loader.contract, loader.db, actor, entity, id)?;
    let hidden = access::hidden(loader.contract, template_def, actor);
    let mut bindings = documents(loader.contract).filter(|(_, _, def)| {
        let from = &def["layout_from"];
        from["entity"].as_str() == Some(entity)
            && from["source"].as_str().is_some_and(|source| !hidden.contains(source))
    }).peekable();
    if bindings.peek().is_none() {
        return Err(not_found(format!("template {entity} `{id}` not found")));
    }

    let bindings: Vec<_> = bindings.filter(|(ent, _, _)| {
        access::may_ever(loader.contract, &loader.contract["entities"][*ent], actor, "read")
    }).collect();
    let bindings = bindings.iter().map(|(ent, doc, def)| Ok((*ent, doc, def, Selector::new(def)?.expect("template binding"))))
        .collect::<Result<Vec<_>, ApiErr>>()?;
    let hidden_selection = bindings.iter().any(|(_, _, _, selector)| {
        hidden.contains(selector.sort) || keelson_expr::paths(&selector.condition).iter().any(|path| hidden.contains(&path[0]))
    });
    let item = |ent: &str, doc: &str, def: &Value, in_use: Option<bool>, valid: Option<bool>, errors: Vec<String>, current: Option<Value>| {
        let edef = &loader.contract["entities"][ent];
        let title = edef["title"].as_str().map(String::from).unwrap_or_else(|| crate::display::humanise(ent));
        json!({
            "entity": ent, "doc": doc, "title": title,
            "document_title": def["title"].as_str().unwrap_or(doc),
            "in_use": in_use, "valid": valid, "errors": errors, "current": current,
        })
    };
    if hidden_selection {
        let items: Vec<_> = bindings.iter().map(|(ent, doc, def, _)| item(ent, doc, def, None, None, vec![], None)).collect();
        return Ok(json!({"items": items}));
    }
    let bindings_for = |rec| {
        let rec = crate::fresh_with(loader, entity, template_def, rec);
        keelson_engine::bindings(template_def, &rec)
    };
    let mut candidates = vec![bindings_for(record.clone())];
    let lifecycle = &template_def["lifecycle"];
    if let Some(field) = lifecycle["field"].as_str() {
        let states = lifecycle["states"].as_array().or_else(|| template_def["fields"][field]["values"].as_array());
        for state in states.into_iter().flatten().filter(|state| **state != record[field]) {
            let mut candidate = record.clone();
            candidate[field] = state.clone();
            candidates.push(bindings_for(candidate));
        }
    }
    let (mut applicable, mut remaining) = (Vec::new(), Vec::new());
    for (ent, doc, def, selector) in bindings {
        let rows = if candidates.iter().any(|candidate| selector.selects(candidate).is_ok_and(|selected| selected)) {
            &mut applicable
        } else {
            &mut remaining
        };
        rows.push((ent, doc, def, selector));
    }

    let mut items = Vec::new();
    for (ent, doc, def, selector) in if applicable.is_empty() { remaining } else { applicable } {
        let mut errors = checked_layout(loader.contract, ent, doc, def, &record[selector.source])
            .err().unwrap_or_default();
        let winner = match selector.matches(loader) {
            Ok(rows) => rows.into_iter().next(),
            Err(SelectionError::Template(error)) => {
                errors.push(error.answer(loader, &Disclosure::Draw(actor)).2);
                None
            }
            Err(SelectionError::Database(error)) => return Err(error),
        };
        let in_use = winner.as_ref().is_some_and(|r| record_id(r) == id);
        let current = winner.filter(|r| readable(loader.contract, loader.db, actor, entity, record_id(r)).is_ok())
            .map(|r| json!({"id": r["id"], "version": r["version"]}));
        items.push(item(ent, doc, def, Some(in_use), Some(errors.is_empty()), errors, current));
    }
    Ok(json!({"items": items}))
}

pub fn enabled(contract: &Value) -> bool {
    contract["entities"].as_object().into_iter().flatten().any(|(_, e)| {
        e["documents"]
            .as_object()
            .is_some_and(|docs| docs.values().any(|d| d.get("layout_from").is_some()))
    })
}

/// Serialize template-sensitive record writes with contract approval on
/// Postgres. SQLite's write transaction already serializes writers.
pub(crate) fn lock_writes(db: &Connection, contract: &Value) -> Result<(), ApiErr> {
    if db.is_postgres() && enabled(contract) {
        db.query_row("SELECT pg_advisory_xact_lock(1262830924, 1)", params![], |_| Ok(()))
            .map_err(dberr)?;
    }
    Ok(())
}

type Matching = (Option<String>, BTreeSet<String>);

/// A refused write must never grant itself permission to disclose a template,
/// including through a change to a record that its access rule follows.
#[derive(Default)]
struct WriteAccess {
    sources: BTreeMap<(String, String), Option<BTreeMap<String, bool>>>,
}

impl WriteAccess {
    fn capture(loader: &Loader, actor: &Actor) -> Result<Self, ApiErr> {
        let mut access = Self::default();
        let links = access::Links::new(loader.db, loader.contract);
        for (_, _, def) in documents(loader.contract) {
            let Some(selector) = Selector::new(&def)? else { continue };
            let key = (selector.entity.into(), selector.source.into());
            if access.sources.contains_key(&key) {
                continue;
            }
            let edef = &loader.contract["entities"][selector.entity];
            let records = if access::hidden(loader.contract, edef, actor).contains(selector.source) {
                None
            } else {
                let rows = match selector.rows(loader) {
                    Ok(rows) => rows,
                    // Selection will report the corrupt row with the other
                    // checks. It cannot grant access through this snapshot.
                    Err(SelectionError::Template(_)) => {
                        access.sources.insert(key, None);
                        continue;
                    }
                    Err(SelectionError::Database(error)) => return Err(error),
                };
                Some(rows.into_iter().map(|record| {
                    let may_read = access::can_with(&links, edef, actor, "read", &record);
                    (record_id(&record).into(), may_read)
                }).collect())
            };
            access.sources.insert(key, records);
        }
        Ok(access)
    }

    fn readable(&self, entity: &str, id: &str, source: &str) -> Option<bool> {
        match self.sources.get(&(entity.into(), source.into()))? {
            Some(records) => records.get(id).copied(),
            None => Some(false),
        }
    }
}

thread_local! {
    static WRITE_ACCESS: std::cell::RefCell<Option<WriteAccess>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct WriteAccessGuard;

impl Drop for WriteAccessGuard {
    fn drop(&mut self) {
        WRITE_ACCESS.with(|scope| *scope.borrow_mut() = None);
    }
}

/// Capture permissions once, at the start of an atomic write. Nested writes
/// by the same actor (batch, move creates and automation actions) share them.
pub(crate) fn scope_write_access(loader: &Loader, actor: &Actor) -> Result<Option<WriteAccessGuard>, ApiErr> {
    if actor.all_data || !enabled(loader.contract) || WRITE_ACCESS.with(|scope| scope.borrow().is_some()) {
        return Ok(None);
    }
    let access = WriteAccess::capture(loader, actor)?;
    WRITE_ACCESS.with(|scope| *scope.borrow_mut() = Some(access));
    Ok(Some(WriteAccessGuard))
}

pub(crate) type Before = BTreeMap<(String, String), Matching>;

pub(crate) fn before_write(loader: &Loader, actor: Option<&Actor>) -> Result<Before, ApiErr> {
    let mut before = Before::new();
    let disclosure = actor.map_or(Disclosure::Full, Disclosure::Write);
    let mut errors = Vec::new();
    for (ent, name, def) in documents(loader.contract) {
        let Some(selector) = Selector::new(&def)? else { continue };
        let matches = match selector.matches(loader) {
            Ok(matches) => matches,
            Err(SelectionError::Template(error)) => {
                errors.push(error);
                continue;
            }
            Err(SelectionError::Database(error)) => return Err(error),
        };
        before.insert(
            (ent.into(), name),
            (
                matches.first().map(|r| record_id(r).into()),
                matches.iter().map(|r| record_id(r).into()).collect(),
            ),
        );
    }
    answer_write(loader, &disclosure, errors)?;
    Ok(before)
}

/// All record writers use this gate. Check the source of every written
/// matching template, every record that newly matches through a computed
/// field, and a winner exposed by retiring or deleting the previous one.
pub(crate) fn check_write(loader: &Loader, before: &Before, actor: Option<&Actor>, written: impl Fn(&str, &str) -> bool) -> Result<(), ApiErr> {
    let mut errors = Vec::new();
    for (ent, name, def) in documents(loader.contract) {
        let Some(selector) = Selector::new(&def)? else { continue };
        let previous = before.get(&(ent.into(), name.clone()));
        let matches = match selector.matches(loader) {
            Ok(matches) => matches,
            Err(SelectionError::Template(error)) => {
                errors.push(error);
                continue;
            }
            Err(SelectionError::Database(error)) => return Err(error),
        };
        for (i, record) in matches.into_iter().enumerate() {
            let id = record_id(&record);
            if written(selector.entity, id)
                || previous.is_none_or(|(_, ids)| !ids.contains(id))
                || (i == 0 && previous.and_then(|(winner, _)| winner.as_deref()) != Some(id))
            {
                if let Err(error) = apply_layout(loader.contract, ent, &name, &def, &selector, &record) {
                    errors.push(error);
                }
            }
        }
    }
    answer_write(loader, &actor.map_or(Disclosure::Full, Disclosure::Write), errors)
}

fn answer_write(loader: &Loader, disclosure: &Disclosure, errors: Vec<Diagnostic>) -> Result<(), ApiErr> {
    combine_write_errors(errors.into_iter().map(|error| error.answer(loader, disclosure)))
}

pub(super) fn combine_write_errors(errors: impl IntoIterator<Item = ApiErr>) -> Result<(), ApiErr> {
    let mut first = None;
    let mut lines = Vec::new();
    let mut hidden = false;
    for (status, code, message, field) in errors {
        first.get_or_insert((status, code, field));
        if message == WRITE_ERROR {
            if hidden {
                continue;
            }
            hidden = true;
        }
        lines.push(message);
    }
    match first {
        Some((status, code, field)) => Err((status, code, lines.join("\n"), if hidden { None } else { field })),
        None => Ok(()),
    }
}

/// A single insert, update or delete, checked before the record is stored.
pub(crate) fn check_pending_write(db: &Connection, contract: &Value, ent: &str, id: &str, rec: Option<Value>, actor: &Actor) -> Result<(), ApiErr> {
    let before = before_write(&Loader::new(db, contract), Some(actor))?;
    let loader = Loader::with_pending(db, contract, ent, id, rec);
    check_write(&loader, &before, Some(actor), |entity, record| entity == ent && record == id)
}

/// Check the templates the proposed contract would select and the live
/// winners of bindings it keeps. The live database supplies all records.
pub(crate) fn check_contract_change(db: &Connection, current: Option<&Value>, proposed: &Value) -> Result<Vec<String>, ApiErr> {
    let loader = contract_loader(db, proposed)?;
    let live = current.filter(|c| enabled(c)).map(|c| contract_loader(db, c)).transpose()?;
    let mut errors = Vec::new();
    for (ent, name, def) in documents(proposed) {
        let Some(selector) = Selector::new(&def)? else { continue };
        // A newly declared entity may not have a table until apply.
        if !table_exists(db, selector.entity)? {
            continue;
        }
        let mut checked = BTreeSet::new();
        let selected = match winner_for_change(&loader, &selector) {
            Err(error) if error.0 == 422 => {
                errors.push(error.2);
                continue;
            }
            other => other?,
        };
        let previous = if let Some(live) = &live {
            let old = &live.contract["entities"][ent]["documents"][&name];
            match Selector::new(old)? {
                Some(previous) if previous.entity == selector.entity && previous.source == selector.source => {
                    match winner_for_change(live, &previous) {
                        Err(error) if error.0 == 422 => {
                            errors.push(error.2);
                            None
                        }
                        other => other?,
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        for record in selected.into_iter().chain(previous) {
            if checked.insert(record_id(&record).to_string()) {
                if let Err(error) = apply_layout(proposed, ent, &name, &def, &selector, &record) {
                    errors.push(error.error.2);
                }
            }
        }
    }
    Ok(errors)
}

/// Read and select only under the live contract. The proposed definition is
/// used solely to check the source of the live winner for that document.
pub(crate) fn check_live_templates(db: &Connection, live: &Value, proposed: &Value, actor: Option<&Actor>) -> Result<Vec<String>, ApiErr> {
    let loader = Loader::new(db, live);
    let disclosure = actor.map_or(Disclosure::Full, Disclosure::Draw);
    let mut errors = Vec::new();
    for (ent, name, def) in documents(proposed) {
        let old = &live["entities"][ent]["documents"][&name];
        let Some(selector) = Selector::new(old)? else { continue };
        match select_for_change(&loader, &selector) {
            Ok(Some(record)) => {
                let source = selector.error(record_id(&record), String::new());
                if source.allowed(&loader, &disclosure) {
                    if let Err(error) = apply_layout(proposed, ent, &name, &def, &selector, &record) {
                        errors.push(error.error.2);
                    }
                }
            }
            Ok(None) => {}
            Err(SelectionError::Template(error)) if error.allowed(&loader, &disclosure) => errors.push(error.error.2),
            Err(SelectionError::Template(_)) => {}
            Err(SelectionError::Database(error)) => return Err(error),
        }
    }
    Ok(errors)
}

/// Preview new or changed kept definitions using exactly the same totals
/// as a rebuild, without changing the live workspace.
fn contract_loader<'a>(db: &'a Connection, contract: &'a Value) -> Result<Loader<'a>, ApiErr> {
    let mut totals = crate::lookups::RollupTotals::new();
    let defs = crate::stored_rollups::defs(contract);
    if !defs.is_empty() {
        let have_defs = table_exists(db, "_rollup_defs")?;
        for def in defs {
            if have_defs && def.is_built(db).map_err(dberr)? {
                continue;
            }
            let values = if table_exists(db, def.child)? { def.totals(db).map_err(dberr)? } else { Default::default() };
            totals.insert((def.parent.into(), def.name.into()), values);
        }
    }
    Ok(Loader::new(db, contract).with_rollup_totals(totals))
}

fn winner_for_change(loader: &Loader, selector: &Selector) -> Result<Option<Value>, ApiErr> {
    select_for_change(loader, selector).map_err(|e| e.answer(loader, &Disclosure::Full))
}

fn select_for_change(loader: &Loader, selector: &Selector) -> Result<Option<Value>, SelectionError> {
    let clock = keelson_engine::clock();
    crate::set_clock(loader.contract);
    let winner = selector.matches(loader).map(|rows| rows.into_iter().next());
    keelson_engine::set_clock(clock);
    winner
}

/// Restoring a workspace introduces every matching template at once.
pub fn check_restore(db: &Connection, contract: &Value) -> Result<(), ApiErr> {
    check_write(&Loader::new(db, contract), &Before::default(), None, |_, _| true)
}
