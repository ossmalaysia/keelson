use super::{connector_of, result_fact, text, to_fields, STATES};
use crate::{connectors, documents, parts};
use serde_json::Value;

pub(super) fn moves(edef: &Value) -> impl Iterator<Item = &Value> {
    edef.pointer("/lifecycle/transitions").and_then(Value::as_array).into_iter().flatten()
}

pub(super) fn from(mv: &Value, state: &str) -> bool {
    mv.get("from").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v.as_str() == Some(state)))
}

pub(super) fn allows_connector(mv: &Value) -> bool {
    mv.get("roles").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v == "connector"))
}

pub(super) fn on_move(edef: &Value) -> Option<&Value> {
    let on = edef.pointer("/send/on")?.as_str()?;
    moves(edef).find(|m| m["name"] == on)
}

pub(super) fn parent_refs<'a>(edef: &Value, parent: &'a str) -> impl Iterator<Item = String> + 'a {
    parts::part_refs(edef).into_iter().filter(move |(_, e)| e == parent).map(|(f, _)| f)
}

pub(crate) fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    let Some(entities) = contract["entities"].as_object() else { return errs };
    for (ent, edef) in entities {
        let Some(send) = edef.get("send") else {
            for (field, _) in to_fields(edef) {
                errs.push(format!("{}.{}.to: {} has no `send`", ent, field, ent));
            }
            continue;
        };
        let spot = format!("{}.send", ent);
        let Some(name) = connector_of(edef) else {
            errs.push(format!("{}: must be a map naming its connector", spot));
            continue;
        };
        let Some(connector) = connectors::find(name) else {
            errs.push(format!("{}.connector: `{}` is not a connector this build has", spot, name));
            continue;
        };
        if !connector.can_send() {
            errs.push(format!("{}.connector: `{}` cannot send", spot, name));
            continue;
        }
        let on = on_move(edef);
        if on.is_none() {
            errs.push(format!("{}.on: `{}` is not a move of {}", spot, text(send, "on"), ent));
        }
        let field = text(&edef["lifecycle"], "field");
        let states = edef["lifecycle"]["states"].as_array().or_else(|| edef["fields"][field]["values"].as_array());
        let results = &send["results"];
        let mut used = Vec::new();
        for key in STATES {
            let target = text(results, key);
            if !states.is_some_and(|a| a.iter().any(|v| v == target)) {
                errs.push(format!("{}.results.{}: `{}` is not a state of {}", spot, key, target, ent));
                continue;
            }
            if used.contains(&target) {
                errs.push(format!("{}.results.{}: each result needs a different state", spot, key));
            }
            used.push(target);
            if let Some(on) = on {
                let sending = text(on, "to");
                if sending == target {
                    errs.push(format!("{}.results.{}: the result must leave {}", spot, key, sending));
                    continue;
                }
                let result = moves(edef).find(|m| from(m, sending) && m["to"] == target);
                match result {
                    None => errs.push(format!("{}.results.{}: {} has no move from {} to {}", spot, key, ent, sending, target)),
                    Some(m) if !allows_connector(m) => errs.push(format!("{}.results.{}: the move from {} to {} must allow the `connector` role", spot, key, sending, target)),
                    _ => {}
                }
            }
        }
        let unknown = text(results, "unknown");
        for (key, reason) in [
            ("sent", "a send found in Sent Items can be recorded"),
            ("failed", "a send that did not leave can be recorded"),
        ] {
            let target = text(results, key);
            if unknown != target && used.contains(&unknown) && used.contains(&target)
                && !moves(edef).find(|m| from(m, unknown) && m["to"] == target).is_some_and(allows_connector)
            {
                errs.push(format!("{}.results: {} needs a move to {} that allows the `connector` role, so {}", spot, unknown, target, reason));
            }
        }
        let recipients = &send["recipients"];
        let lines = text(recipients, "entity");
        if let Some(ldef) = entities.get(lines).filter(|d| parent_refs(d, ent).next().is_some()) {
            let address = text(recipients, "address");
            let kind = text(recipients, "kind");
            if ldef["fields"][address]["type"] != "email" {
                errs.push(format!("{}.recipients.address: {} needs an email field named `{}`", spot, lines, address));
            }
            let field = &ldef["fields"][kind];
            if field["type"] != "enum" || !field["values"].as_array().is_some_and(|a| a.contains(&Value::from("TO")) && a.contains(&Value::from("CC"))) {
                errs.push(format!("{}.recipients.kind: {} needs an enum field named `{}` with TO and CC values", spot, lines, kind));
            }
        } else {
            errs.push(format!("{}.recipients.entity: `{}` must be a part of {} (`part_of`)", spot, lines, ent));
        }
        for option in ["to_fields", "cc_fields"] {
            let Some(list) = send.get(option) else { continue };
            if let Some(fields) = list.as_array() {
                for field in fields {
                    let name = field.as_str().unwrap_or("");
                    let def = edef["fields"].get(name).or_else(|| edef["computed"].get(name));
                    if !def.is_some_and(|d| d["type"] == "email") {
                        errs.push(format!("{}.{}: `{}` is not an email field of {}", spot, option, name, ent));
                    }
                }
            } else {
                errs.push(format!("{}.{}: must be a list of email fields", spot, option));
            }
        }
        let inputs = to_fields(edef);
        for required in ["from", "subject", "text"] {
            if !inputs.iter().any(|(_, d)| d["to"] == required) {
                errs.push(format!("{}: needs a field with `to: {}`", spot, required));
            }
        }
        for (name, field) in inputs {
            let at = format!("{}.{}.to", ent, name);
            let to = text(field, "to");
            let Some(fact) = connector.send_facts().iter().find(|f| f.name == to) else {
                errs.push(format!("{}: `{}` is not a send fact of `{}`", at, to, connector.name()));
                continue;
            };
            let expected = fact.kind.field_types()[0];
            if field["type"] != expected {
                let article = if expected == "email" { "an" } else { "a" };
                errs.push(format!("{}: fact `{}` needs {} `{}` field", at, to, article, expected));
            } else if to == "attachments" && field["multiple"] != true {
                errs.push(format!("{}: fact `attachments` needs `multiple: true`", at));
            } else if to == "reply_to" && !connectors::source_of(entities.get(text(field, "entity")).unwrap_or(&Value::Null)).and_then(connectors::find).is_some_and(|c| c.is_mail()) {
                errs.push(format!("{}: `reply_to` must refer to an entity filled by a mail connector", at));
            } else if to == "attach_document" && documents::defs(entities.get(text(field, "entity")).unwrap_or(&Value::Null)).is_empty() {
                errs.push(format!("{}: `attach_document` must refer to an entity with a document", at));
            }
        }
        for (name, _) in edef["computed"].as_object().into_iter().flatten().filter(|(_, d)| d.get("from").is_some()) {
            errs.push(format!("{}.{}.from: a send result needs a stored field", ent, name));
        }
        for (name, field) in edef["fields"].as_object().into_iter().flatten().filter(|(_, d)| d.get("from").is_some()) {
            let from = text(field, "from");
            let at = format!("{}.{}.from", ent, name);
            match result_fact(edef, from) {
                Some(fact) if field["type"] != fact.kind.field_types()[0] => errs.push(format!("{}: fact `{}` needs a `{}` field", at, from, fact.kind.field_types()[0])),
                Some(_) if field["required"] == true && edef.get("source").is_none() => errs.push(format!("{}: a send result field must be optional", at)),
                None if edef.get("source").is_none() => errs.push(format!("{}: `{}` is not a send result fact of `{}`", at, from, connector.name())),
                _ => {}
            }
        }
    }
    errs
}
