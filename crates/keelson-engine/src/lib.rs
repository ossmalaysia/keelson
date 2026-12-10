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

pub use keelson_expr::Clock;

thread_local! {
    static CLOCK: std::cell::Cell<Option<Clock>> = const { std::cell::Cell::new(None) };
}

/// The time and time zone that `today()`, `now()` and the other date functions
/// see on this thread, until set again. The platform layer sets it once per
/// request, so every rule in one request sees the same instant; tests set a
/// fixed one. With none set, `today()` and `now()` are errors.
pub fn set_clock(clock: Option<Clock>) {
    CLOCK.with(|c| c.set(clock));
}

/// The clock `set_clock` last set on this thread.
pub fn clock() -> Option<Clock> {
    CLOCK.with(std::cell::Cell::get)
}

/// What expressions see. Every declared field is present: a text field with no
/// value reads as "" (so `note != ''` means what it says), any other field
/// with no value reads as null, which propagates as "no value yet".
pub fn bindings(entity_def: &Value, record: &Value) -> Value {
    let mut b = record.clone();
    if let (Some(o), Some(fields)) = (b.as_object_mut(), entity_def.get("fields").and_then(|f| f.as_object())) {
        for (name, def) in fields {
            if o.get(name).map(|v| v.is_null()).unwrap_or(true) {
                let text = matches!(def.get("type").and_then(|t| t.as_str()), Some("text" | "email" | "phone" | "url"));
                o.insert(name.clone(), if text { json!("") } else { Value::Null });
            }
        }
    }
    // the clock goes under a name no expression can write, so it never clashes with a field
    if let Some(c) = clock() {
        c.bind(&mut b);
    }
    b
}

/// Sets every computed field. One that cannot be worked out is set to null
/// rather than left holding a stale value.
pub fn apply_computed(entity_def: &Value, record: &mut Value) {
    Computed::compile(entity_def).apply(entity_def, record);
}

/// An entity's computed fields, parsed once so a list of many records does
/// not parse every expression again for each record.
pub struct Computed(Vec<(String, Option<keelson_expr::Expr>)>);

impl Computed {
    pub fn compile(entity_def: &Value) -> Computed {
        Computed(computed_iter(entity_def).into_iter().map(|(name, src)| (name.clone(), parse(src).ok())).collect())
    }

    pub fn compile_only(entity_def: &Value, only: &std::collections::BTreeSet<String>) -> Computed {
        Computed(computed_iter(entity_def).into_iter().filter(|(name, _)| only.contains(*name)).map(|(name, src)| (name.clone(), parse(src).ok())).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Same result as working each field out from the record in turn: a later
    /// computed field sees the ones before it.
    pub fn apply(&self, entity_def: &Value, record: &mut Value) {
        if self.0.is_empty() {
            return;
        }
        let mut b = bindings(entity_def, record);
        for (name, expr) in &self.0 {
            let v = expr.as_ref().and_then(|e| eval(e, &b).ok()).unwrap_or(Value::Null);
            if let Some(o) = b.as_object_mut() {
                o.insert(name.clone(), v.clone());
            }
            if let Some(o) = record.as_object_mut() {
                o.insert(name.clone(), v);
            }
        }
    }
}

/// A rule passes when it is true, or when it cannot be decided because a value
/// it needs is not filled in yet (null), as with a SQL CHECK. It fails when it
/// is false, and it also fails when it cannot be evaluated at all: a rule that
/// errors must never let a write through.
fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
        _ => "something else",
    }
}

pub fn check_invariants(entity_def: &Value, record: &Value) -> Vec<Violation> {
    invariant_failures(entity_def, record).map(|(_, v)| v).collect()
}

/// Each failed invariant alongside its definition, in contract order.
pub fn invariant_failures<'a>(entity_def: &'a Value, record: &Value) -> impl Iterator<Item = (&'a Value, Violation)> + 'a {
    let b = bindings(entity_def, record);
    arr(entity_def, "invariants").iter().filter_map(move |inv| {
        let id = inv.get("id").and_then(|m| m.as_str()).unwrap_or("rule");
        let msg = inv.get("message").and_then(|m| m.as_str()).unwrap_or(id);
        let result = inv.get("expr").and_then(|e| e.as_str()).ok_or_else(|| "has no expression".to_string()).and_then(|src| parse(src).and_then(|e| eval(&e, &b)).map_err(|e| e.0));
        let failure = match result {
            Ok(Value::Bool(true)) | Ok(Value::Null) => return None,
            Ok(Value::Bool(false)) => viol("invariant_failed", None, msg.to_string()),
            // name the kind of value, never the value: it may come from a field the reader cannot see
            Ok(other) => viol("rule_error", None, format!("rule `{}` must give true or false, but gave {}", id, kind_of(&other))),
            Err(e) => viol("rule_error", None, format!("rule `{}` could not be checked ({}), so the change is refused", id, e)),
        };
        Some((inv, failure))
    })
}

pub fn check_transition(entity_def: &Value, old: Option<&Value>, new: &Value) -> Vec<Violation> {
    check_transition_as(entity_def, old, new, None)
}

/// The transition a write makes: the record existed, its lifecycle field
/// changed, the old state is not terminal and a transition leads from the old
/// state to the new one. `None` for anything else, including a move that
/// `check_transition` will refuse.
pub fn find_move<'a>(entity_def: &'a Value, old: Option<&Value>, new: &Value) -> Option<&'a Value> {
    let lc = entity_def.get("lifecycle")?;
    let field = lc.get("field")?.as_str()?;
    let old_state = old?.get(field).cloned().unwrap_or(Value::Null);
    let new_state = new.get(field).cloned().unwrap_or(Value::Null);
    if old_state == new_state || arr(lc, "terminal").contains(&old_state) {
        return None;
    }
    arr(lc, "transitions").iter().find(|t| arr(t, "from").contains(&old_state) && t.get("to") == Some(&new_state))
}

/// Like `check_transition`, with `user` (`{"name", "roles"}`, as access rules
/// see it) bound for guards. Without a user, a guard that names `user` sees
/// null and so refuses.
pub fn check_transition_as(entity_def: &Value, old: Option<&Value>, new: &Value, user: Option<&Value>) -> Vec<Violation> {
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
    if arr(lc, "terminal").contains(&old_state) {
        return vec![viol(
            "transition_not_allowed",
            Some(field),
            format!("{} is terminal; cannot change {}", os, field),
        )];
    }
    let from_ok = |t: &Value| arr(t, "from").contains(&old_state);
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
        // only an explicit `true` lets the move through
        let mut b = bindings(entity_def, new);
        if let (Some(u), Some(o)) = (user, b.as_object_mut()) {
            o.insert("user".into(), u.clone());
        }
        let ok = parse(g).and_then(|expr| eval(&expr, &b)).map(|v| v == Value::Bool(true)).unwrap_or(false);
        if !ok {
            let name = t.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let message = match t.get("message").and_then(|m| m.as_str()) {
                Some(m) => m.to_string(),
                None => format!("cannot {} yet: this must hold first: {}", if name.is_empty() { "make this move" } else { name }, g),
            };
            return vec![viol("guard_failed", Some(field), message)];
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
    let record = &bindings(entity_def, record);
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
    fn compiled_once_gives_the_same_values_and_later_fields_see_earlier_ones() {
        let def = json!({"fields": {"qty": {"type": "number"}, "price": {"type": "money"}, "note": {"type": "text"}},
            "computed": {"line": {"type": "money", "expr": "qty * price"}, "with_tax": {"type": "money", "expr": "line * 1.08"}, "bad": {"type": "money", "expr": "nosuchfn(qty)"}}});
        let c = Computed::compile(&def);
        for (qty, price) in [(2, 50), (0, 10), (7, 3)] {
            let mut a = json!({"qty": qty, "price": price, "line": 999, "bad": 1});
            let mut b = a.clone();
            c.apply(&def, &mut a);
            apply_computed(&def, &mut b);
            assert_eq!(a, b);
            assert_eq!(a["line"].as_f64(), Some((qty * price) as f64), "a stale stored value is replaced");
            assert_eq!(a["with_tax"].as_f64().map(|v| (v * 100.0).round() / 100.0), Some(((qty * price) as f64 * 1.08 * 100.0).round() / 100.0));
            assert_eq!(a["bad"], Value::Null, "one that cannot be worked out is null, not stale");
        }
        assert!(Computed::compile(&json!({"fields": {}})).is_empty());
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
    fn find_move_names_the_transition_a_write_makes() {
        let d = deal();
        let lead = json!({"stage": "Lead"});
        assert_eq!(find_move(&d, Some(&lead), &json!({"stage": "Qualified"})).unwrap()["name"], "qualify");
        assert!(find_move(&d, Some(&lead), &json!({"stage": "Lead"})).is_none(), "no change, no move");
        assert!(find_move(&d, Some(&lead), &json!({"stage": "Won"})).is_none(), "not a transition");
        assert!(find_move(&d, None, &lead).is_none(), "creating is not a move");
        assert!(find_move(&d, Some(&json!({"stage": "Won"})), &lead).is_none(), "out of a terminal state");
    }

    #[test]
    fn guards_see_the_user_when_given_one() {
        let d = json!({"fields": {"requested_by": {"type": "user"}, "status": {"type": "enum"}},
            "lifecycle": {"field": "status", "initial": "Open", "transitions": [
                {"name": "approve", "from": ["Open"], "to": "Done", "guard": "requested_by != user.name && 'boss' in user.roles", "message": "no"}]}});
        let (old, new) = (json!({"status": "Open", "requested_by": "sam"}), json!({"status": "Done", "requested_by": "sam"}));
        let as_user = |name: &str, roles: &[&str]| check_transition_as(&d, Some(&old), &new, Some(&json!({"name": name, "roles": roles})));
        assert!(as_user("mei", &["boss"]).is_empty());
        assert_eq!(as_user("sam", &["boss"])[0].code, "guard_failed", "not your own");
        assert_eq!(as_user("mei", &[])[0].code, "guard_failed", "needs the role");
        assert_eq!(check_transition(&d, Some(&old), &new)[0].code, "guard_failed", "no user: refused");
    }

    #[test]
    fn explain_shape() {
        let e = explain(&deal(), &json!({"amount": 10, "probability": 50}));
        assert_eq!(e["computed"]["weighted_amount"]["result"].as_f64(), Some(5.0));
        assert!(e["invariants"][0]["trace"].is_array());
    }

    fn work_order() -> Value {
        json!({
            "fields": {"status": {"type": "enum"}, "note": {"type": "text"}, "hours": {"type": "number"}, "rate": {"type": "money"}},
            "computed": {"cost": {"type": "money", "expr": "hours * rate"}},
            "invariants": [
                {"id": "done_needs_note", "expr": "status != 'Done' || note != ''", "message": "note required"},
                {"id": "hours_positive", "expr": "hours > 0", "message": "hours must be positive"}
            ],
            "lifecycle": {"field": "status", "initial": "Open", "states": ["Open", "Done"],
                "transitions": [{"name": "complete", "from": ["Open"], "to": "Done", "guard": "note != ''", "message": "Add a completion note first"}]}
        })
    }

    #[test]
    fn missing_optional_text_does_not_let_a_rule_pass() {
        // `note` was never set: the rule must still refuse Done
        let v = check_invariants(&work_order(), &json!({"status": "Done", "hours": 2}));
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].message, "note required");
    }

    #[test]
    fn missing_number_leaves_a_rule_undecided_not_failed() {
        assert!(check_invariants(&work_order(), &json!({"status": "Open"})).is_empty());
        let mut r = json!({"status": "Open", "rate": 80});
        apply_computed(&work_order(), &mut r);
        assert_eq!(r["cost"], Value::Null);
    }

    #[test]
    fn a_rule_that_cannot_be_evaluated_refuses_the_write() {
        let def = json!({"fields": {"note": {"type": "text"}}, "invariants": [{"id": "bad", "expr": "nosuchfn(note) != ''"}]});
        let v = check_invariants(&def, &json!({"note": "x"}));
        assert_eq!(v[0].code, "rule_error");
    }

    #[test]
    fn guard_uses_its_message_and_sees_missing_text_as_empty() {
        let v = check_transition(&work_order(), Some(&json!({"status": "Open"})), &json!({"status": "Done"}));
        assert_eq!(v[0].code, "guard_failed");
        assert_eq!(v[0].message, "Add a completion note first");
        assert!(check_transition(&work_order(), Some(&json!({"status": "Open"})), &json!({"status": "Done", "note": "fixed"})).is_empty());
    }

    fn ticket() -> Value {
        json!({
            "fields": {"status": {"type": "enum"}, "due": {"type": "date"}, "opened_at": {"type": "datetime"}, "amount": {"type": "money"}},
            "computed": {
                "overdue": {"type": "bool", "expr": "status != 'Done' && due < today()"},
                "age_hours": {"type": "number", "expr": "hours_between(opened_at, now())"},
                "tax": {"type": "money", "expr": "amount * if(amount > 10000, 0.08, 0.06)"},
                "due_label": {"type": "text", "expr": "date(due, 'D MMM YYYY')"}
            },
            "invariants": [{"id": "due_not_past", "expr": "status == 'Done' || due >= add_days(today(), -30)", "message": "due date is too far back"}],
            "lifecycle": {"field": "status", "initial": "Open", "states": ["Open", "Done"],
                "transitions": [{"name": "close", "from": ["Open"], "to": "Done", "guard": "hours_between(opened_at, now()) >= 1"}]}
        })
    }

    #[test]
    fn rules_see_the_clock_and_the_zone() {
        // 2026-11-29T16:30:00Z, which is 2026-11-30 00:30 in +08:00
        set_clock(Some(Clock { now_ms: 1_795_969_800_000, offset_min: 480 }));
        let d = ticket();
        let mut r = json!({"status": "Open", "due": "2026-11-29", "opened_at": "2026-11-29T08:30:00Z", "amount": 20000});
        apply_computed(&d, &mut r);
        assert_eq!(r["overdue"], json!(true), "the 29th is past once it is the 30th in +08:00");
        assert_eq!(r["age_hours"], json!(8));
        assert_eq!(r["tax"].as_f64(), Some(1600.0));
        assert_eq!(r["due_label"], json!("29 Nov 2026"));
        assert!(!r.as_object().unwrap().contains_key(keelson_expr::CLOCK_KEY), "the clock is never stored");

        set_clock(Some(Clock { now_ms: 1_795_969_800_000, offset_min: 0 }));
        apply_computed(&d, &mut r);
        assert_eq!(r["overdue"], json!(false), "still the 29th in UTC");

        let mut empty = json!({"status": "Open", "amount": 100});
        apply_computed(&d, &mut empty);
        assert_eq!(empty["overdue"], Value::Null, "an empty date reads as null");
        assert_eq!(empty["age_hours"], Value::Null, "an empty datetime reads as null");
        assert_eq!(empty["tax"].as_f64(), Some(6.0));

        assert!(check_invariants(&d, &json!({"status": "Open", "due": "2026-11-01"})).is_empty());
        assert_eq!(check_invariants(&d, &json!({"status": "Open", "due": "2026-10-01"}))[0].code, "invariant_failed");

        let open = json!({"status": "Open", "opened_at": "2026-11-29T16:00:00Z"});
        assert_eq!(check_transition(&d, Some(&open), &json!({"status": "Done", "opened_at": "2026-11-29T16:00:00Z"}))[0].code, "guard_failed");
        assert!(check_transition(&d, Some(&open), &json!({"status": "Done", "opened_at": "2026-11-29T15:00:00Z"})).is_empty());

        let e = explain(&d, &json!({"status": "Open", "due": "2026-11-29", "amount": 1}));
        let steps = e["computed"]["overdue"]["trace"].as_array().unwrap();
        assert!(steps.iter().any(|s| s["source"] == "today()" && s["value"] == "2026-11-29"));
        set_clock(None);
    }

    #[test]
    fn with_no_clock_a_rule_using_today_refuses_rather_than_passes() {
        set_clock(None);
        let v = check_invariants(&ticket(), &json!({"status": "Open", "due": "2026-11-01"}));
        assert_eq!(v[0].code, "rule_error");
    }
}
