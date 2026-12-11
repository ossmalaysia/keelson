use super::{message::escape_lines, text, Reply};
use crate::auth::Actor;
use crate::db::OptionalExtension;
use crate::{access, connectors, dberr, get_one, params, timezone_offset, ApiErr, App, Connection};
use regex_lite::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::LazyLock;
use url::Url;

const MAX_MESSAGES: usize = 20;
const MAX_BODY_CHARS: usize = 8000;
const READ_ERROR: &str = "The original email's thread could not be read";
static QUOTE_MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(concat!(
    r"(?imR)^-{2,}\s*Original Message\s*-{2,}",
    r"|^_{5,}\s*$",
    r"|^From:.*\r?\n(?:Sent|Date):",
    r"|^On .* wrote:$",
)).unwrap());
static CID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\[cid:[^\]\r\n]*\](?:<[a-z][a-z0-9+.-]*:[^\s<>"]+>)?"#).unwrap()
});
static ALT_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\[(?:A picture containing|[^\]]*Description automatically generated)[^\]]*\]\s*$").unwrap()
});
static BLANK_RUN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?mR)^[^\S\r\n]*(\r?\n)(?:[^\S\r\n]*\r?\n){2,}").unwrap()
});
static HTTP_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bhttps?://[^\s<>"]+"#).unwrap()
});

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

    fn thread<'a>(&'a self, record: &'a Value) -> Option<(&'a str, &'a str, &'a str, &'a str)> {
        Some((nonempty(self.get(record, "thread"))?, self.field("thread")?, self.field("direction")?, self.field("at")?))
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
    let Some((thread, thread_field, direction, at)) = fields.thread(original) else { return Ok(vec![]) };
    let Some(through) = time_key(fields.get(original, "at")) else { return Ok(vec![]) };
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

/// Check the answered thread even for mail the original sender cannot read.
pub(super) fn reply_since(app: &App, entity: &str, id: &str, approved: &str) -> Result<(bool, String), ApiErr> {
    let original = get_one(&app.db, entity, id)?;
    let fields = MailFields(connectors::from_fields(&app.contract["entities"][entity]));
    let from = fields.get(&original, "from").trim().to_string();
    let Some((thread, thread_field, direction, at)) = fields.thread(&original) else { return Ok((false, from)) };
    let col = |f| app.db.data_field(f);
    let sql = format!("SELECT {} FROM \"{}\" WHERE {} = ?1 AND {} = 'OUT'", col(at), entity, col(thread_field), col(direction));
    let mut stmt = app.db.prepare(&sql).map_err(dberr)?;
    let approved = time_key(approved);
    for at in stmt.query_map(params![thread], |r| r.get::<_, Option<String>>(0)).map_err(dberr)? {
        if at.map_err(dberr)?.as_deref().and_then(time_key).is_some_and(|at| Some(at) > approved) {
            return Ok((true, from));
        }
    }
    Ok((false, from))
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
    let cleaned = tidy_quoted(kept);
    let kept = cleaned.trim();
    match kept.char_indices().nth(MAX_BODY_CHARS) {
        Some((end, _)) => format!("{}\n…[truncated]", &kept[..end]),
        None => kept.to_string(),
    }
}

fn tidy_quoted(body: &str) -> String {
    let mut cleaned = String::with_capacity(body.len());
    for raw in body.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let ending = &raw[line.len()..];
        let without_cid = CID.replace_all(line, "");
        if ALT_TEXT.is_match(&without_cid) {
            continue;
        }
        if !without_cid.trim().is_empty() || without_cid == line {
            cleaned.push_str(&without_cid);
        }
        cleaned.push_str(ending);
    }
    unwrap_links(&BLANK_RUN.replace_all(&cleaned, "$1"))
}

fn decoded_link(raw: &str) -> Option<(String, Url)> {
    let wrapper = Url::parse(raw).ok()?;
    let host = wrapper.host_str()?;
    let query = |name| wrapper.query_pairs().find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned());
    let destination = if (host.ends_with(".trendmicro.com") && wrapper.path().contains("/wis/clicktime/"))
        || host.ends_with(".safelinks.protection.outlook.com") {
        query("url")?
    } else if host == "urldefense.proofpoint.com" && wrapper.path() == "/v2/url" {
        let encoded = query("u")?;
        if encoded.starts_with("http-") || encoded.starts_with("https-") {
            let query = format!("u={}", encoded.replace('-', "%").replace('_', "/"));
            url::form_urlencoded::parse(query.as_bytes()).next()?.1.into_owned()
        } else {
            encoded
        }
    } else if host == "urldefense.com" {
        // Use the raw link because the embedded destination can have its own query or fragment.
        let tail = raw.split_once("://")?.1.split_once('/')?.1.strip_prefix("v3/__")?;
        let (destination, _) = tail.split_once("__;")?;
        if destination.contains('*') { return None; }
        destination.to_string()
    } else {
        return None;
    };
    let (scheme, _) = destination.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || destination.chars().any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '<' | '>' | '"' | '\u{fffd}')) {
        return None;
    }
    let parsed = Url::parse(&destination).ok()?;
    Some((destination, parsed))
}

fn link_label(value: &str) -> &str {
    let rest = value.split_once("://").map_or(value, |(_, rest)| rest).trim_end_matches('/');
    if rest.get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("www.")) {
        &rest[4..]
    } else {
        rest
    }
}

fn without_url_punctuation(url: &str) -> &str {
    url.trim_end_matches([')', '.', ',', ';', ':', '!', '?'])
}

fn unwrap_links(body: &str) -> String {
    let mut cleaned = String::with_capacity(body.len());
    let mut end = 0;
    for matched in HTTP_URL.find_iter(body) {
        let angled = body[..matched.start()].ends_with('<') && body[matched.end()..].starts_with('>');
        let raw = if angled { matched.as_str() } else { without_url_punctuation(matched.as_str()) };
        let Some((destination, parsed)) = decoded_link(raw) else { continue };
        if angled {
            let start = matched.start() - 1;
            cleaned.push_str(&body[end..start]);
            let label = body[..start].rsplit(char::is_whitespace).next().unwrap_or_default()
                .trim_start_matches(['(', '[', '{', '>', '"', '\'']);
            let host = parsed.host_str().unwrap_or_default();
            if label.is_empty() {
                cleaned.push_str(&destination);
            } else {
                let label = link_label(label).to_ascii_lowercase();
                if !label.eq_ignore_ascii_case(link_label(&destination)) && label != host
                    && !host.strip_suffix(&label).is_some_and(|prefix| prefix.ends_with('.')) {
                    write!(cleaned, " <{}>", destination).unwrap();
                }
            }
            end = matched.end() + 1;
        } else {
            cleaned.push_str(&body[end..matched.start()]);
            cleaned.push_str(&destination);
            end = matched.start() + raw.len();
        }
    }
    cleaned.push_str(&body[end..]);
    cleaned
}

fn quoted_html(body: &str) -> String {
    let mut html = String::new();
    let mut end = 0;
    // Find links in the plain text so each slice is escaped exactly once.
    for matched in HTTP_URL.find_iter(body) {
        let url = without_url_punctuation(matched.as_str());
        if Url::parse(url).is_err() { continue; }
        html.push_str(&escape_lines(&body[end..matched.start()]));
        let escaped = escape_lines(url);
        write!(html, "<a href=\"{0}\">{0}</a>", escaped).unwrap();
        end = matched.start() + url.len();
    }
    html.push_str(&escape_lines(&body[end..]));
    html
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
        write!(self.html, "<br>{}</div>", quoted_html(&body)).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidies_outlook_signature() {
        let body = "Thanks, we will review and revert.

Best regards,
Lee Example
IT Procurement
Northwind Gloves Sdn Bhd
www.northwind.example<https://example.trendmicro.com:443/wis/clicktime/v1/query?url=http%3a%2f%2fwww.northwind.example&umid=00000000-0000-4000-8000-000000000001&auth=deadbeefdeadbeefdeadbeefdeadbeefdeadbeef-feedfacefeedfacefeedfacefeedfacefeedface>
[cid:image001.png@00000000.00000000]


[cid:image002.png@00000000.00000000]<https://example.trendmicro.com:443/wis/clicktime/v1/query?url=https%3a%2f%2fwww.facebook.com%2fNorthwindExample&umid=00000000-0000-4000-8000-000000000001&auth=deadbeefdeadbeef>  [cid:image003.png@00000000.00000000]<https://example.trendmicro.com:443/wis/clicktime/v1/query?url=https%3a%2f%2fwww.linkedin.com%2fcompany%2fnorthwindexample&umid=00000000&auth=0000>
[Text Description automatically generated]



Please see our privacy notice<https://example.trendmicro.com:443/wis/clicktime/v1/query?url=https%3a%2f%2fwww.northwind.example%2fprivacy&umid=1&auth=2> for details.
https://nam00.safelinks.protection.outlook.com/?url=https%3A%2F%2Fexample.com%2Fdoc%3Fa%3D1&data=00%7C00&reserved=0";
        assert_eq!(tidy_quoted(body), "Thanks, we will review and revert.

Best regards,
Lee Example
IT Procurement
Northwind Gloves Sdn Bhd
www.northwind.example

Please see our privacy notice <https://www.northwind.example/privacy> for details.
https://example.com/doc?a=1");
    }

    #[test]
    fn preserves_ordinary_text_and_unrecognized_links() {
        let body = "Hi Lee,\r\n\r\n\r\n \t\r\nPlease review label<https://x.test/>.\r\n\r\nThanks!";
        assert_eq!(tidy_quoted(body), "Hi Lee,\r\n\r\nPlease review label<https://x.test/>.\r\n\r\nThanks!");
        let body = "Send it to Lee at <https://x.test/>.\n\nThanks!";
        assert_eq!(tidy_quoted(body), body);
        let body = "label<https://a.safelinks.protection.outlook.com/?url=not-a-url>\n\
                    https://a.trendmicro.com/other?url=https%3A%2F%2Fx.test\n\
                    https://a.trendmicro.com.example.test/wis/clicktime/?url=https%3A%2F%2Fx.test";
        assert_eq!(tidy_quoted(body), body);
    }

    #[test]
    fn drops_only_outlook_alt_text_lines_and_detaches_cid_links() {
        let body = "A\n \t[cid:image001.png]<https://x.test/>  \n\
                    [Logo Description automatically generated]\n\
                    [Icon Description automatically generated]\n\
                    [Text Description automatically generated with medium confidence]\n\
                    [A picture containing text, a logo]\n\
                    See [A picture containing text] here.\n\
                    [Ordinary bracketed note]";
        assert_eq!(tidy_quoted(body), "A\n\nSee [A picture containing text] here.\n[Ordinary bracketed note]");
    }

    #[test]
    fn unwraps_bare_links_and_keeps_matching_labels() {
        let wrapped = "https://a.safelinks.protection.outlook.com/?url=https%3A%2F%2Fwww.docs.example.com%2Fpath";
        let body = format!("<{wrapped}>\n({wrapped}).\nEXAMPLE.COM<{wrapped}>\nhttp://DOCS.example.com/path/<{wrapped}>\nple.com<{wrapped}>");
        assert_eq!(tidy_quoted(&body), "https://www.docs.example.com/path\n(https://www.docs.example.com/path).\nEXAMPLE.COM\nhttp://DOCS.example.com/path/\nple.com <https://www.docs.example.com/path>");
    }

    #[test]
    fn unwraps_proofpoint_v2_and_direct_v3_destinations() {
        let body = "https://urldefense.proofpoint.com/v2/url?u=https-3A__example.com_docs-3Fa-3D1-26b-3D2&d=test\n\
                    <https://urldefense.com/v3/__https://example.com/docs?a=1&b=2#ref__;!!test$>";
        assert_eq!(tidy_quoted(body), "https://example.com/docs?a=1&b=2\nhttps://example.com/docs?a=1&b=2#ref");
    }

    #[test]
    fn cleans_before_truncating_and_keeps_the_original_message_cutoff() {
        let wrapper = format!("https://x.trendmicro.com/wis/clicktime/?url=https%3A%2F%2Fx.test&auth={}", "x".repeat(MAX_BODY_CHARS));
        assert_eq!(trimmed_body(&format!("{wrapper}\nKept\n-----Original Message-----\nOlder")), "https://x.test\nKept");
        let kept = "é".repeat(MAX_BODY_CHARS);
        assert_eq!(trimmed_body(&format!("{kept}x")), format!("{kept}\n…[truncated]"));
    }

    #[test]
    fn links_urls_and_escapes_quoted_html_once() {
        assert_eq!(
            quoted_html("<one> & \"two\"\n(https://x.test/user's)."),
            "&lt;one&gt; &amp; &quot;two&quot;<br>(<a href=\"https://x.test/user&#39;s\">https://x.test/user&#39;s</a>)."
        );
        let body = tidy_quoted("Details<https://a.safelinks.protection.outlook.com/?url=https%3A%2F%2Fx.test%2F%3Fa%3D1%26b%3D2>.");
        assert_eq!(quoted_html(&body),
            "Details &lt;<a href=\"https://x.test/?a=1&amp;b=2\">https://x.test/?a=1&amp;b=2</a>&gt;.");
    }
}
