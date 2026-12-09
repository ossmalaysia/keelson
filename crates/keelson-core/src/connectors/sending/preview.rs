use super::{message::{reply_subject, Draft}, quote, text, to_fields, Settings};
use crate::auth::{Actor, Scope};
use crate::db::OptionalExtension;
use crate::{access, dberr, get_one, params, ApiErr, App, Connection};
use serde_json::{json, Value};

pub(crate) fn get(app: &App, actor: &Actor, entity: &str, id: &str) -> Result<Value, ApiErr> {
    crate::need(actor, Scope::Use)?;
    let missing = || (404, "not_found", "Email not found".into(), None);
    let edef = &app.contract["entities"][entity];
    super::connector_of(edef).ok_or_else(missing)?;
    app.db.read_snapshot(|| {
        let record = get_one(&app.db, entity, id).map_err(|e| if e.0 == 404 { missing() } else { e })?;
        if !access::can(&app.db, &app.contract, edef, actor, "read", &record) {
            return Err(missing());
        }
        let (stage, error, sent_at) = status(app, actor, entity, edef, &record)?;
        let failed = |_| (500, "server_error", "The email preview could not be built".into(), None);
        let draft = Draft::load(app, entity, edef, id, "", record, Some(actor)).map_err(failed)?;
        let mut problems = vec![];
        let settings = Settings { send_from: crate::connectors::service::send_from(entity), ..Settings::default() };
        if !settings.allows(&draft.message.from) {
            problems.push(super::MAILBOX_NOT_ALLOWED.into());
        }
        let msg = draft.preview(app, actor, &mut problems).map_err(failed)?;
        let attachments: Vec<_> = msg.attachments.iter().map(|a| json!({"name": a.name, "mime": a.mime, "size": a.bytes.len(), "url": a.url, "from": a.from})).collect();
        Ok(json!({"from": msg.from, "from_name": msg.from_name, "to": msg.recipients.to, "cc": msg.recipients.cc,
            "subject": msg.subject, "text": msg.text, "html": msg.html, "attachments": attachments, "reply": msg.reply_to.is_some(),
            "problems": problems, "stage": stage, "error": error, "sent_at": sent_at}))
    }).map_err(dberr)?
}

fn status(app: &App, actor: &Actor, entity: &str, edef: &Value, record: &Value) -> Result<(Value, Value, Value), ApiErr> {
    let hidden = access::hidden(&app.contract, edef, actor);
    let stage_field = text(&edef["lifecycle"], "field");
    if hidden.contains(stage_field) {
        return Ok((Value::Null, Value::Null, Value::Null));
    }
    let stage = record[stage_field].clone();
    let result = |fact| edef["fields"].as_object().into_iter().flatten()
        .find(|(_, d)| d["from"] == fact)
        .map(|(field, _)| if hidden.contains(field) { Value::Null } else { record[field].clone() });
    let (mut error, mut sent_at) = (result("error"), result("sent_at"));
    if error.is_none() || sent_at.is_none() {
        let attempt = app.db.query_row(
            "SELECT state, error, sent_at FROM _sends WHERE entity = ?1 AND record = ?2 ORDER BY record_version DESC, attempt DESC LIMIT 1",
            params![entity, text(record, "id")],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)),
        ).optional().map_err(dberr)?;
        if let Some((state, why, at)) = attempt.filter(|(state, ..)| super::STATES.contains(&state.as_str())) {
            if edef["send"]["results"][state] == stage {
                error.get_or_insert(json!(why));
                sent_at.get_or_insert(json!(at));
            }
        }
    }
    Ok((stage, error.unwrap_or(Value::Null), sent_at.unwrap_or(Value::Null)))
}

// The inbox has the worked-out, visible fields already. It only needs the subject.
pub(crate) fn subject(db: &Connection, contract: &Value, actor: &Actor, edef: &Value, record: &Value) -> Option<String> {
    let inputs = to_fields(edef);
    inputs.iter().filter(|(_, d)| d["to"] == "reply_to").filter_map(|(f, d)| {
        let id = text(record, f);
        if id.is_empty() { return None; }
        let entity = text(d, "entity");
        let answered = quote::readable_answer(db, contract, actor, entity, id).ok()?;
        Some(quote::subject(&contract["entities"][entity], &answered))
    }).last().flatten().map(|original| reply_subject(&original)).or_else(|| {
        inputs.iter().find_map(|(f, d)| {
            let subject = text(record, f);
            (d["to"] == "subject" && !subject.trim().is_empty()).then(|| subject.to_string())
        })
    })
}
