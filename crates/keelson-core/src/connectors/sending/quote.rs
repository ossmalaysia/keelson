use super::{message::escape_lines, text, Reply};
use crate::auth::Actor;
use crate::db::OptionalExtension;
use crate::{access, connectors, get_one, params, timezone_offset, App, Connection};
use regex_lite::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::LazyLock;

const MAX_MESSAGES: usize = 20;
const MAX_BODY_CHARS: usize = 8000;
const READ_ERROR: &str = "The original email's thread could not be read";
static QUOTE_MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(concat!(
    r"(?imR)^-{2,}\s*Original Message\s*-{2,}",
    r"|^_{5,}\s*$",
    r"|^From:.*\r?\n(?:Sent|Date):",
    r"|^On .* wrote:$",
)).unwrap());

#[derive(Default)]
pub(super) struct Quote {
    pub reply: Option<Reply>,
    /// The answered mail's subject: a reply goes out as "RE: " and this, as every mail program does,
    /// so Outlook and Gmail keep it in the same conversation.
    pub subject: Option<String>,
    /// Who wrote the answered mail: a reply with no To goes back to them.
    pub sender: Option<String>,
    pub text: String,
    pub html: String,
}

struct MailFields<'a>(Vec<(&'a String, &'a Value, &'a str)>);

impl MailFields<'_> {
    fn field(&self, fact: &str) -> Option<&str> {
        self.0.iter().find(|(_, _, f)| *f == fact).map(|(name, _, _)| name.as_str())
    }

    fn get<'a>(&self, record: &'a Value, fact: &str) -> &'a str {
        self.field(fact).map_or("", |field| text(record, field))
    }

    fn subject(&self, record: &Value) -> Option<String> {
        nonempty(self.get(record, "subject")).map(|s| s.trim().to_string())
    }
}

pub(super) fn readable_answer(db: &Connection, contract: &Value, reader: &Actor, entity: &str, id: &str) -> Result<Value, String> {
    let def = &contract["entities"][entity];
    let refused = || format!("You cannot read the {} answered by this email", entity);
    let mut row = get_one(db, entity, id).map_err(|_| refused())?;
    if !access::can(db, contract, def, reader, "read", &row) {
        return Err(refused());
    }
    access::strip(&mut row, &access::hidden(contract, def, reader));
    Ok(row)
}

pub(super) fn subject(def: &Value, record: &Value) -> Option<String> {
    MailFields(connectors::from_fields(def)).subject(record)
}

pub(super) fn load(app: &App, reader: Option<&Actor>, entity: &str, id: &str, mailbox: &str, threaded: bool, preview: bool) -> Result<Quote, String> {
    let def = &app.contract["entities"][entity];
    let Some(source) = connectors::source_of(def) else { return Ok(Quote::default()) };
    let fields = MailFields(connectors::from_fields(def));
    let (reply, rows) = app.db.read_snapshot(|| {
        let original = match reader.filter(|_| preview) {
            Some(reader) => readable_answer(&app.db, &app.contract, reader, entity, id)?,
            None => get_one(&app.db, entity, id).map_err(|e| e.2)?,
        };
        let message_id = nonempty(fields.get(&original, "internet_message_id"));
        let reply = if threaded {
            let provider_id = if preview {
                None
            } else {
                app.db.query_row(
                    "SELECT provider_id FROM _connector_items WHERE entity = ?1 AND record_id = ?2 LIMIT 1",
                    params![entity, id], |row| row.get::<_, String>(0),
                ).optional().map_err(|_| "The original email's provider id could not be read".to_string())?
            };
            Some(Reply { entity: entity.into(), record: id.into(), connector: source.into(),
                internet_message_id: message_id.map(String::from), provider_id })
        } else { None };
        let ids = if reader.is_some() { older_ids(app, entity, &fields, &original)? } else { vec![] };
        let mut rows = vec![original];
        if !ids.is_empty() {
            let mut older: HashMap<_, _> = access::read_ids(&app.db, entity, &ids).map_err(|_| READ_ERROR)?
                .into_iter().map(|row| (text(&row, "id").to_string(), row)).collect();
            rows.extend(ids.iter().filter_map(|id| older.remove(id)));
        }
        // The send move already checked the person's access to the answered mail; the older ones
        // are kept only when that person may read them too.
        let (answered, older) = rows.split_at(1);
        let mut rows = answered.to_vec();
        if let Some(reader) = reader {
            let links = access::Links::new(&app.db, &app.contract);
            let mut older = access::readable(&links, def, reader, older.to_vec());
            if preview {
                let hidden = access::hidden(&app.contract, def, reader);
                for row in &mut older { access::strip(row, &hidden); }
            }
            rows.extend(older);
        }
        Ok::<_, String>((reply, rows))
    }).map_err(|_| READ_ERROR)??;
    let subject = rows.first().and_then(|r| fields.subject(r));
    let sender = rows.first().map(|r| fields.get(r, "from").trim().to_string()).filter(|s| !s.is_empty());
    let mut quote = Quote { reply, subject, sender, ..Quote::default() };
    let offset = timezone_offset(&app.contract).unwrap_or(0);
    for row in rows {
        quote.append(&fields, &row, mailbox, offset);
    }
    Ok(quote)
}

fn older_ids(app: &App, entity: &str, fields: &MailFields<'_>, original: &Value) -> Result<Vec<String>, String> {
    let thread = fields.get(original, "thread");
    let (Some(thread_field), Some(direction), Some(at)) = (fields.field("thread"), fields.field("direction"), fields.field("at"))
        else { return Ok(vec![]) };
    let Some(through) = time_key(fields.get(original, "at")) else { return Ok(vec![]) };
    if thread.trim().is_empty() { return Ok(vec![]); }
    let column = |name| app.db.data_field(name);
    let message_id = fields.field("internet_message_id").map(column).unwrap_or_else(|| "NULL".into());
    // Read only the keys until we know which bodies to load.
    let sql = format!("SELECT id, {}, {} FROM \"{}\" WHERE {} = ?1 AND {} = 'IN' AND id <> ?2",
        column(at), message_id, entity, column(thread_field), column(direction));
    let rows = app.db.prepare(&sql).map_err(|_| READ_ERROR)?
        .query_map(params![thread, text(original, "id")], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))
        }).map_err(|_| READ_ERROR)?;
    let mut older = vec![];
    for row in rows {
        let (id, at, message_id) = row.map_err(|_| READ_ERROR)?;
        if let Some(at) = at.as_deref().and_then(time_key).filter(|at| at <= &through) {
            older.push((at, id, message_id));
        }
    }
    older.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen: HashSet<_> = nonempty(fields.get(original, "internet_message_id")).map(String::from).into_iter().collect();
    Ok(older.into_iter()
        .filter(|(_, _, message_id)| message_id.as_deref().and_then(nonempty).is_none_or(|key| seen.insert(key.into())))
        .take(MAX_MESSAGES - 1).map(|(_, id, _)| id).collect())
}

fn time_key(at: &str) -> Option<(String, String)> {
    // A datetime fact can also be mapped to text and keep its fractional seconds.
    let utc = keelson_expr::normalize_datetime(at)?;
    let fraction = at.trim().split_once('.').map_or("", |(_, rest)| rest
        .split(['Z', 'z', '+', '-']).next().unwrap_or("").trim_end_matches('0'));
    Some((utc, fraction.into()))
}

fn nonempty(s: &str) -> Option<&str> {
    (!s.trim().is_empty()).then_some(s)
}

fn trimmed_body(body: &str) -> String {
    let kept = QUOTE_MARKER.find(body).filter(|m| m.start() > 0)
        .and_then(|m| nonempty(body[..m.start()].trim())).unwrap_or_else(|| body.trim());
    match kept.char_indices().nth(MAX_BODY_CHARS) {
        Some((end, _)) => format!("{}\n…[truncated]", &kept[..end]),
        None => kept.to_string(),
    }
}

impl Quote {
    fn append(&mut self, fields: &MailFields<'_>, row: &Value, mailbox: &str, offset: i32) {
        let get = |fact| fields.get(row, fact);
        let from = match nonempty(get("from_name")) {
            Some(name) => format!("{} <{}>", name, get("from")),
            None => get("from").to_string(),
        };
        let sent = keelson_expr::time::format_datetime(get("at"), offset, "dddd, D MMMM YYYY HH:mm")
            .unwrap_or_else(|| get("at").to_string());
        if !self.text.is_empty() { self.text.push_str("\n\n"); }
        self.text.push_str("________________________________\n");
        self.html.push_str("<div><hr>");
        for (label, value) in [("From", from.as_str()), ("Sent", &sent),
            ("To", nonempty(get("to")).unwrap_or(mailbox)), ("Subject", get("subject"))] {
            writeln!(self.text, "{}: {}", label, value).unwrap();
            write!(self.html, "<b>{}:</b> {}<br>", label, escape_lines(value)).unwrap();
        }
        let body = trimmed_body(get("text"));
        self.text.push('\n');
        self.text.push_str(&body);
        write!(self.html, "<br>{}</div>", escape_lines(&body)).unwrap();
    }
}
