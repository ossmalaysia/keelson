use keelson_expr::{eval, eval_traced, parse};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    pub code: String,
    pub field: Option<String>,
    pub message: String,
}

fn viol(code: &str, field: Option<&str>, message: String) -> Violation {
    Violation { code: code.into(), field: field.map(String::from), message }
}

fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k).and_then(|x| x.as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

fn computed_iter(def: &Value) -> Vec<(&String, &str)> {
    match def.get("computed").and_then(|c| c.as_object()) {
        Some(m) => m
            .iter()
            .filter_map(|(k, v)| v.get("expr").and_then(|e| e.as_str()).map(|e| (k, e)))
            .collect(),
        None => vec![],
    }
}

pub fn apply_computed(entity_def: &Value, record: &mut Value) {
    for (name, src) in computed_iter(entity_def) {
        if let Ok(expr) = parse(src) {
            if let Ok(v) = eval(&expr, record) {
                if let Some(o) = record.as_object_mut() {
                    o.insert(name.clone(), v);
                }
            }
        }
    }
}

pub fn check_invariants(entity_def: &Value, record: &Value) -> Vec<Violation> {
    let mut out = vec![];
    for inv in arr(entity_def, "invariants") {
        let Some(src) = inv.get("expr").and_then(|e| e.as_str()) else { continue };
        let Ok(expr) = parse(src) else { continue };
        if let Ok(v) = eval(&expr, record) {
            if v == Value::Bool(false) {
                let msg = inv
                    .get("message")
                    .and_then(|m| m.as_str())
                    .or_else(|| inv.get("id").and_then(|m| m.as_str()))
                    .unwrap_or("invariant failed");
                out.push(viol("invariant_failed", None, msg.to_string()));
            }
        }
    }
    out
}

pub fn check_transition(entity_def: &Value, old: Option<&Value>, new: &Value) -> Vec<Violation> {
    let Some(lc) = entity_def.get("lifecycle") else { return vec![] };
    let Some(field) = lc.get("field").and_then(|f| f.as_str()) else { return vec![] };
    let new_state = new.get(field).cloned().unwrap_or(Value::Null);
    let Some(old) = old else {
        let initial = lc.get("initial").cloned().unwrap_or(Value::Null);
        if new_state != initial {
            return vec![viol(
                "transition_not_allowed",
                Some(field),
                format!("{} must start as {}", field, initial),
            )];
        }
        return vec![];
    };
    let old_state = old.get(field).cloned().unwrap_or(Value::Null);
    if old_state == new_state {
        return vec![];
    }
    let os = old_state.as_str().unwrap_or("");
    if arr(lc, "terminal").iter().any(|t| *t == old_state) {
        return vec![viol(
            "transition_not_allowed",
            Some(field),
            format!("{} is terminal; cannot change {}", os, field),
        )];
    }
    let from_ok = |t: &Value| arr(t, "from").iter().any(|s| *s == old_state);
    let allowed: Vec<&Value> = arr(lc, "transitions").iter().filter(|t| from_ok(t)).collect();
    let Some(t) = allowed.iter().find(|t| t.get("to") == Some(&new_state)) else {
        let targets: Vec<String> = allowed
            .iter()
            .filter_map(|t| t.get("to").and_then(|x| x.as_str()).map(String::from))
            .collect();
        return vec![viol(
            "transition_not_allowed",
            Some(field),
            format!("cannot move {} from {} to {}; allowed: [{}]", field, os, new_state, targets.join(", ")),
        )];
    };
    if let Some(g) = t.get("guard").and_then(|g| g.as_str()) {
        if let Ok(expr) = parse(g) {
            if eval(&expr, new).map(|v| v != Value::Bool(true)).unwrap_or(true) {
                let name = t.get("name").and_then(|n| n.as_str()).unwrap_or("");
                return vec![viol(
                    "guard_failed",
                    Some(field),
                    format!("guard failed for transition {}: {}", name, g),
                )];
            }
        }
    }
    vec![]
}

fn trace(src: &str, record: &Value) -> Value {
    match parse(src) {
        Err(e) => json!({"expr": src, "error": e.0, "trace": []}),
        Ok(expr) => {
            let (r, steps) = eval_traced(&expr, record);
            let steps: Vec<Value> =
                steps.into_iter().map(|s| json!({"source": s.source, "value": s.value})).collect();
            match r {
                Ok(v) => json!({"expr": src, "result": v, "trace": steps}),
                Err(e) => json!({"expr": src, "error": e.0, "trace": steps}),
            }
        }
    }
}

pub fn explain(entity_def: &Value, record: &Value) -> Value {
    let mut comp = Map::new();
    for (name, src) in computed_iter(entity_def) {
        comp.insert(name.clone(), trace(src, record));
    }
    let mut invs = vec![];
    for inv in arr(entity_def, "invariants") {
        if let Some(src) = inv.get("expr").and_then(|e| e.as_str()) {
            let mut t = trace(src, record);
            if let Some(o) = t.as_object_mut() {
                o.insert("id".into(), inv.get("id").cloned().unwrap_or(Value::Null));
                o.insert("message".into(), inv.get("message").cloned().unwrap_or(Value::Null));
            }
            invs.push(t);
        }
    }
    json!({"computed": comp, "invariants": invs})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deal() -> Value {
        json!({
          "fields": {"amount": {"type": "money"}},
          "computed": {"weighted_amount": {"type": "money", "expr": "amount * probability / 100"}},
          "invariants": [{"id": "amount_non_negative", "expr": "amount >= 0", "message": "Deal amount cannot be negative"}],
          "lifecycle": {"field": "stage", "initial": "Lead", "terminal": ["Won", "Lost"],
            "transitions": [
              {"name": "qualify", "from": ["Lead"], "to": "Qualified"},
              {"name": "lose", "from": ["Lead", "Qualified"], "to": "Lost", "guard": "lost_reason != ''"}
            ]}
        })
    }

    #[test]
    fn computed() {
        let mut r = json!({"amount": 1000, "probability": 25});
        apply_computed(&deal(), &mut r);
        assert_eq!(r["weighted_amount"].as_f64(), Some(250.0));
    }

    #[test]
    fn invariants() {
        let v = check_invariants(&deal(), &json!({"amount": -5}));
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].code, "invariant_failed");
        assert!(check_invariants(&deal(), &json!({"amount": 5})).is_empty());
    }

    #[test]
    fn transitions() {
        let d = deal();
        assert!(check_transition(&d, None, &json!({"stage": "Lead"})).is_empty());
        assert_eq!(check_transition(&d, None, &json!({"stage": "Won"})).len(), 1);
        let lead = json!({"stage": "Lead"});
        assert!(check_transition(&d, Some(&lead), &json!({"stage": "Qualified"})).is_empty());
        assert_eq!(check_transition(&d, Some(&lead), &json!({"stage": "Won"}))[0].code, "transition_not_allowed");
        assert_eq!(
            check_transition(&d, Some(&lead), &json!({"stage": "Lost", "lost_reason": ""}))[0].code,
            "guard_failed"
        );
        assert!(check_transition(&d, Some(&lead), &json!({"stage": "Lost", "lost_reason": "x"})).is_empty());
        let won = json!({"stage": "Won"});
        assert_eq!(check_transition(&d, Some(&won), &json!({"stage": "Lead"})).len(), 1);
    }

    #[test]
    fn explain_shape() {
        let e = explain(&deal(), &json!({"amount": 10, "probability": 50}));
        assert_eq!(e["computed"]["weighted_amount"]["result"].as_f64(), Some(5.0));
        assert!(e["invariants"][0]["trace"].is_array());
    }
}
