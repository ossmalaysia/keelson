//! Keelson contract model (spec §4).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FIELD_TYPES: &[&str] = &[
    "text", "long_text", "number", "int", "decimal", "money", "percent", "bool", "date",
    "datetime", "enum", "email", "phone", "url", "ref", "json", "file", "state",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Contract {
    #[serde(default)]
    pub keelson: u32,
    #[serde(default)]
    pub app: App,
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
    #[serde(default)]
    pub entities: BTreeMap<String, Entity>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct App {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Entity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, Field>,
    #[serde(default)]
    pub computed: BTreeMap<String, Computed>,
    #[serde(default)]
    pub invariants: Vec<Invariant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<Lifecycle>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Field {
    #[serde(rename = "type", default)]
    pub ty: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Computed {
    #[serde(rename = "type", default)]
    pub ty: String,
    #[serde(default)]
    pub expr: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Invariant {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub expr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Lifecycle {
    #[serde(default)]
    pub field: String,
    #[serde(default)]
    pub initial: String,
    #[serde(default)]
    pub states: Vec<String>,
    #[serde(default)]
    pub terminal: Vec<String>,
    #[serde(default)]
    pub transitions: Vec<Transition>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Transition {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub from: Vec<String>,
    #[serde(default)]
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Parse(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::Parse(e) => write!(f, "contract parse error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// Stable machine code, e.g. `unknown_field_type`.
    pub code: &'static str,
    /// Dotted path to the offending element, e.g. `entities.Deal.fields.stage`.
    pub path: String,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}: {}", self.code, self.path, self.message)
    }
}

/// Parse a contract from YAML (JSON is a YAML subset, so it loads too).
pub fn load_str(src: &str) -> Result<Contract, Error> {
    serde_yaml::from_str(src).map_err(|e| Error::Parse(e.to_string()))
}

pub fn load_path(path: impl AsRef<Path>) -> Result<Contract, Error> {
    let src = std::fs::read_to_string(path).map_err(Error::Io)?;
    load_str(&src)
}

/// Structural validation. An empty result means the contract is clean.
pub fn validate(c: &Contract) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut d = |code: &'static str, path: String, message: String| {
        out.push(Diagnostic { code, path, message })
    };

    if c.entities.is_empty() {
        d("no_entities", "entities".into(), "contract declares no entities".into());
    }
    for (ename, e) in &c.entities {
        let ep = format!("entities.{ename}");
        if e.fields.is_empty() {
            d("empty_entity", ep.clone(), format!("entity {ename} has no fields"));
        }
        for (fname, f) in &e.fields {
            let fp = format!("{ep}.fields.{fname}");
            if !FIELD_TYPES.contains(&f.ty.as_str()) {
                d("unknown_field_type", fp.clone(), format!("unknown field type '{}'", f.ty));
            }
            match f.ty.as_str() {
                "enum" => {
                    if f.values.is_empty() {
                        d("enum_without_values", fp.clone(), "enum field has no values".into());
                    } else if let Some(Value::String(dv)) = &f.default {
                        if !f.values.contains(dv) {
                            d("enum_default_invalid", fp.clone(), format!("default '{dv}' is not one of the enum values"));
                        }
                    }
                }
                "ref" => match &f.entity {
                    None => d("ref_without_entity", fp.clone(), "ref field has no target entity".into()),
                    Some(t) if !c.entities.contains_key(t) => {
                        d("ref_missing_entity", fp.clone(), format!("ref targets unknown entity '{t}'"))
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        for (cname, comp) in &e.computed {
            let cp = format!("{ep}.computed.{cname}");
            if comp.expr.trim().is_empty() {
                d("computed_without_expr", cp.clone(), "computed field has no expression".into());
            }
            if e.fields.contains_key(cname) {
                d("computed_name_clash", cp, "computed field has the same name as a stored field".into());
            }
        }
        for (i, inv) in e.invariants.iter().enumerate() {
            if inv.expr.trim().is_empty() {
                d("invariant_without_expr", format!("{ep}.invariants[{i}]"), "invariant has no expression".into());
            }
        }
        if let Some(lc) = &e.lifecycle {
            let lp = format!("{ep}.lifecycle");
            if lc.states.is_empty() {
                d("lifecycle_no_states", lp.clone(), "lifecycle has no states".into());
            }
            match e.fields.get(&lc.field) {
                None => d("lifecycle_field_missing", lp.clone(), format!("lifecycle field '{}' is not a field of {ename}", lc.field)),
                Some(f) if f.ty == "enum" => {
                    for s in &lc.states {
                        if !f.values.contains(s) {
                            d("lifecycle_state_mismatch", lp.clone(), format!("state '{s}' is not a value of field '{}'", lc.field));
                        }
                    }
                    for v in &f.values {
                        if !lc.states.contains(v) {
                            d("lifecycle_state_mismatch", lp.clone(), format!("field value '{v}' is not a lifecycle state"));
                        }
                    }
                }
                Some(f) if f.ty == "state" => {}
                Some(f) => d("lifecycle_field_type", lp.clone(), format!("lifecycle field '{}' must be enum or state, found '{}'", lc.field, f.ty)),
            }
            let known = |s: &String| lc.states.contains(s);
            if !known(&lc.initial) {
                d("lifecycle_unknown_state", lp.clone(), format!("initial state '{}' is not declared", lc.initial));
            }
            for s in lc.terminal.iter().filter(|s| !known(s)) {
                d("lifecycle_unknown_state", lp.clone(), format!("terminal state '{s}' is not declared"));
            }
            for (i, t) in lc.transitions.iter().enumerate() {
                let tp = format!("{lp}.transitions[{i}]");
                for s in t.from.iter().chain(std::iter::once(&t.to)).filter(|s| !known(s)) {
                    d("lifecycle_unknown_state", tp.clone(), format!("transition references undeclared state '{s}'"));
                }
                if t.from.is_empty() {
                    d("lifecycle_transition_no_from", tp, "transition has no source states".into());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRM: &str = include_str!("../../../templates/crm/contract.yaml");

    #[test]
    fn crm_template_loads_and_validates_clean() {
        let c = load_str(CRM).expect("crm contract parses");
        assert_eq!(c.keelson, 1);
        assert_eq!(c.app.name, "crm");
        for e in ["Company", "Contact", "Deal", "Task"] {
            assert!(c.entities.contains_key(e), "missing entity {e}");
        }
        let deal = &c.entities["Deal"];
        assert_eq!(deal.fields["company"].entity.as_deref(), Some("Company"));
        assert!(deal.lifecycle.is_some());
        assert_eq!(deal.computed.len(), 1);
        let diags = validate(&c);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:#?}");
    }

    #[test]
    fn validate_reports_problems() {
        let src = r#"
keelson: 1
app: { name: x, title: X }
entities:
  Empty: {}
  A:
    fields:
      a: { type: wibble }
      b: { type: ref, entity: Nope }
      c: { type: enum }
      s: { type: enum, values: [One, Two] }
    lifecycle:
      field: s
      initial: One
      states: [One, Three]
      transitions:
        - { name: go, from: [One], to: Four }
"#;
        let codes: Vec<_> = validate(&load_str(src).unwrap()).into_iter().map(|d| d.code).collect();
        for want in [
            "empty_entity",
            "unknown_field_type",
            "ref_missing_entity",
            "enum_without_values",
            "lifecycle_state_mismatch",
            "lifecycle_unknown_state",
        ] {
            assert!(codes.contains(&want), "missing {want} in {codes:?}");
        }
    }

    #[test]
    fn bad_yaml_is_an_error() {
        assert!(load_str("entities: [1, 2").is_err());
    }
}
