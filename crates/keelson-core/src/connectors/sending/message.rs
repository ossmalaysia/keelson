use super::{contract, quote, text, to_fields};
use crate::auth::Actor;
use crate::{access, connectors, documents, files, lookups, params, record, work_out, App};
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use serde_json::{json, Value};
use std::cell::RefCell;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recipients {
    pub to: Vec<String>,
    pub cc: Vec<String>,
}

impl Recipients {
    pub(super) fn log(&self) -> Value {
        json!({"to": self.to, "cc": self.cc})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    /// Where the person previewing the email opens this file: set only in a preview, and only
    /// after the file was read as that person (a file they may not read is a problem instead).
    pub url: Option<String>,
    /// The label of the field it comes from ("Attach quotation", "Other attachments").
    pub from: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub entity: String,
    pub record: String,
    pub connector: String,
    pub internet_message_id: Option<String>,
    pub provider_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub tag: String,
    pub from: String,
    pub from_name: Option<String>,
    pub recipients: Recipients,
    pub subject: String,
    pub text: String,
    pub html: String,
    pub reply_to: Option<Reply>,
    pub attachments: Vec<Attachment>,
}

impl Message {
    pub fn tag_header(&self) -> (&'static str, &str) {
        (super::TAG_HEADER, &self.tag)
    }
}

#[derive(Default)]
pub struct Delivery {
    pub production: bool,
    pub redirect: Option<String>,
}

const NOT_SET_UP: &str = "This server is not set up to send to customers";

impl Delivery {
    pub(super) fn target(&self) -> Result<Option<&str>, String> {
        if self.production {
            return Ok(None);
        }
        self.redirect.as_deref().map(str::trim).filter(|a| address_ok(a)).map(Some).ok_or_else(|| NOT_SET_UP.into())
    }
}

pub(super) fn address_ok(s: &str) -> bool {
    crate::is_email(s) && !s.chars().any(|c| c.is_control() || ",;<>".contains(c))
}

pub(super) struct Draft<'a> {
    pub message: Message,
    signature: String,
    inputs: Vec<(&'a String, &'a Value)>,
    pub(super) values: Value,
    pub(super) bad_recipient: bool,
}

impl<'a> Draft<'a> {
    pub fn load(app: &App, entity: &str, edef: &'a Value, id: &str, tag: &str, mut values: Value, reader: Option<&Actor>) -> Result<Self, String> {
        work_out(&lookups::Loader::new(&app.db, &app.contract), entity, edef, Some(id), &mut values);
        if let Some(reader) = reader {
            access::strip(&mut values, &access::hidden(&app.contract, edef, reader));
        }
        let inputs = to_fields(edef);
        let get = |fact| inputs.iter().filter(|(_, d)| d["to"] == fact).map(|(f, _)| text(&values, f)).find(|s| !s.trim().is_empty()).unwrap_or("").to_string();
        let (recipients, bad_recipient) = recipients(app, entity, id, &edef["send"], &values, reader)?;
        let message = Message {
            tag: tag.into(),
            from: get("from"),
            from_name: Some(get("from_name")).filter(|n| !n.is_empty()),
            recipients,
            subject: get("subject"),
            text: get("text"),
            html: String::new(),
            reply_to: None,
            attachments: vec![],
        };
        Ok(Self { message, signature: get("signature_html"), inputs, values, bad_recipient })
    }

    pub(super) fn content_hash(&self) -> String {
        let msg = &self.message;
        let content = json!([msg.from, msg.from_name, msg.subject, msg.text, self.signature]);
        documents::sha_hex(content.to_string().as_bytes())
    }

    pub fn finish(self, app: &App, connector: &str, redirect: Option<&str>, sent_by: Option<&str>) -> Result<(Message, Recipients), String> {
        // Older mail is read as the person who queued the send.
        let reader = sent_by.and_then(|name| crate::users::actor_for(&app.db, name));
        self.build(app, &connectors::actor(connector), reader.as_ref(), redirect, None)
    }

    pub fn preview(self, app: &App, reader: &Actor, problems: &mut Vec<String>) -> Result<Message, String> {
        self.build(app, reader, Some(reader), None, Some(problems)).map(|(message, _)| message)
    }

    fn build(mut self, app: &App, file_reader: &Actor, quote_reader: Option<&Actor>, redirect: Option<&str>, mut problems: Option<&mut Vec<String>>) -> Result<(Message, Recipients), String> {
        let preview = problems.is_some();
        let mut problem = |error: String| {
            if let Some(problems) = problems.as_deref_mut() {
                if !problems.contains(&error) { problems.push(error); }
                Ok(())
            } else {
                Err(error)
            }
        };
        let msg = &mut self.message;
        if self.bad_recipient {
            problem("Each recipient needs an email address and a kind of TO or CC".into())?;
        }
        if msg.recipients.to.is_empty() && !self.inputs.iter().any(|(f, d)| d["to"] == "reply_to" && !text(&self.values, f).is_empty()) {
            problem("At least one TO recipient is required".into())?;
        }
        if msg.subject.trim().is_empty() || msg.text.trim().is_empty() {
            problem("The email needs a subject and text".into())?;
        }
        let mut history = quote::Quote::default();
        for (f, def) in self.inputs {
            let target = text(def, "entity");
            match text(def, "to") {
                "attachments" => for fid in files::ids_in(self.values.get(f)) {
                    match files::download(app, file_reader, &fid) {
                        Ok((file, Some(bytes))) => msg.attachments.push(Attachment {
                            url: preview.then(|| format!("/api/v1/files/{}", file.id)), name: file.name, mime: file.mime, bytes, from: label(def, f) }),
                        _ if preview => problem("An attachment is missing or cannot be read".into())?,
                        _ => problem(format!("Attachment `{}` is missing or cannot be read", fid))?,
                    }
                },
                "attach_document" if !text(&self.values, f).is_empty() => {
                    match documents::newest_kept(app, target, text(&self.values, f), preview.then_some(file_reader)) {
                        Ok((name, mime, bytes, url)) => msg.attachments.push(Attachment {
                            name, mime: mime.into(), bytes, url: preview.then_some(url), from: label(def, f) }),
                        Err(error) => problem(error)?,
                    }
                }
                "reply_to" if !text(&self.values, f).is_empty() => {
                    match quote::load(app, quote_reader, target, text(&self.values, f), &msg.from, redirect.is_none(), preview) {
                        Ok(quote) => history = quote,
                        Err(error) => problem(error)?,
                    }
                }
                _ => {}
            }
        }
        if let Some(original) = &history.subject {
            msg.subject = reply_subject(original);
        }
        // a reply with no To goes to whoever wrote the mail it answers, as Reply does in a mail program
        if msg.recipients.to.is_empty() {
            match history.sender.as_deref().filter(|a| address_ok(a)) {
                Some(sender) => msg.recipients.to.push(sender.into()),
                None => problem("At least one TO recipient is required".into())?,
            }
        }
        let intended = msg.recipients.clone();
        if let Some(address) = redirect {
            msg.subject = format!("[TEST] {}", msg.subject);
            msg.text = format!("To: {}; Cc: {}\n\n{}", msg.recipients.to.join(", "), msg.recipients.cc.join(", "), msg.text);
            msg.recipients = Recipients { to: vec![address.into()], cc: vec![] };
        }
        let signature = clean_signature(&self.signature);
        // the text in an Outlook-like body font, so a styled signature does not look pasted on
        msg.html = format!("<div style=\"{}\">{}</div>", BODY_STYLE, escape_lines(&msg.text));
        msg.html.push_str(&signature);
        msg.html.push_str(&history.html);
        if !history.text.is_empty() {
            msg.text.truncate(msg.text.trim_end().len());
            let signature = signature_text(&signature);
            if !signature.trim().is_empty() {
                msg.text.push_str("\n\n");
                msg.text.push_str(signature.trim());
            }
            msg.text.push_str("\n\n");
            msg.text.push_str(&history.text);
        }
        msg.reply_to = history.reply;
        Ok((self.message, intended))
    }
}

fn label(def: &Value, field: &str) -> String {
    def["label"].as_str().or(def["title"].as_str()).unwrap_or(field).to_string()
}

fn recipients(app: &App, entity: &str, id: &str, send: &Value, values: &Value, reader: Option<&Actor>) -> Result<(Recipients, bool), String> {
    let opts = &send["recipients"];
    let lines = text(opts, "entity");
    let def = &app.contract["entities"][lines];
    let fields: Vec<_> = contract::parent_refs(def, entity).collect();
    let filters = fields.iter().map(|f| format!("{} = ?1", app.db.data_field(f))).collect::<Vec<_>>().join(" OR ");
    let mut st = app.db.prepare(&format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE {} ORDER BY created_at, id", lines, filters)).map_err(|e| e.to_string())?;
    let rows = st.query_map(params![id], |r| Ok(record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))).map_err(|e| e.to_string())?;
    let mut out = Recipients::default();
    let mut invalid = false;
    let add = |list: &mut Vec<String>, address: &str| {
        if !list.iter().any(|a| a.eq_ignore_ascii_case(address)) {
            list.push(address.into());
        }
    };
    let (address_field, kind_field) = (text(opts, "address"), text(opts, "kind"));
    let mut rows = rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    if let Some(reader) = reader {
        let hidden = access::hidden(&app.contract, def, reader);
        if hidden.contains(address_field) || hidden.contains(kind_field) {
            rows.clear();
        } else {
            rows = access::readable(&access::Links::new(&app.db, &app.contract), def, reader, rows);
        }
    }
    for row in rows {
        let address = text(&row, address_field);
        match (address_ok(address), text(&row, kind_field)) {
            (true, "TO") => add(&mut out.to, address),
            (true, "CC") => add(&mut out.cc, address),
            _ => invalid = true,
        }
    }
    for (option, to) in [("to_fields", true), ("cc_fields", false)] {
        for name in send[option].as_array().into_iter().flatten().filter_map(Value::as_str) {
            match values.get(name) {
                None | Some(Value::Null) => {}
                Some(Value::String(address)) if address.trim().is_empty() => {}
                Some(Value::String(address)) if address_ok(address.trim()) => add(if to { &mut out.to } else { &mut out.cc }, address.trim()),
                _ => invalid = true,
            }
        }
    }
    Ok((out, invalid))
}

/// The body font of an outgoing mail.
const BODY_STYLE: &str = "font-family:Arial,Helvetica,sans-serif;font-size:14px;line-height:20px;color:#222222";

pub(super) fn escape_lines(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        .replace('"', "&quot;").replace('\'', "&#39;").replace("\r\n", "\n").replace(['\r', '\n'], "<br>")
}

/// The signature's allow-list, taken from a house HTML signature in real use: the tags and attributes a mail signature needs (tables, links, images, inline
/// styles) and nothing that can fetch, run or escape. Images and styles load only over https.
fn clean_signature(signature: &str) -> String {
    let attrs = |names: &[&'static str]| names.iter().copied().collect::<std::collections::HashSet<_>>();
    ammonia::Builder::default()
        .tags(attrs(&["table", "tbody", "tr", "td", "div", "span", "p", "br", "b", "strong", "i", "em", "a", "img", "hr"]))
        .clean_content_tags(attrs(&["script", "style", "iframe", "object", "embed", "form", "svg", "math", "noscript", "template", "textarea", "title", "head", "frameset", "applet", "select", "button"]))
        .generic_attributes(attrs(&["style", "title"]))
        .tag_attributes([
            ("a", attrs(&["href"])),
            ("img", attrs(&["src", "alt", "width", "height"])),
            ("table", attrs(&["width", "cellpadding", "cellspacing", "border", "align"])),
            ("td", attrs(&["width", "height", "align", "valign", "colspan", "rowspan"])),
            ("tr", attrs(&["align", "valign"])),
            ("div", attrs(&["align"])),
            ("p", attrs(&["align"])),
        ].into())
        .url_schemes(attrs(&["https", "mailto", "tel"]))
        .url_relative(ammonia::UrlRelative::Deny)
        .link_rel(None)
        .attribute_filter(|tag, attr, value| match (tag, attr) {
            ("img", "src") => https_only(value).map(Into::into),
            (_, "style") => Some(safe_style(value).into()).filter(|s: &std::borrow::Cow<str>| !s.is_empty()),
            (_, "width" | "height" | "cellpadding" | "cellspacing" | "border" | "colspan" | "rowspan") => {
                Some(value.into()).filter(|v: &std::borrow::Cow<str>| !v.is_empty() && v.len() <= 6 && v.chars().all(|c| c.is_ascii_digit() || c == '%'))
            }
            (_, "align" | "valign") => {
                Some(value.into()).filter(|v: &std::borrow::Cow<str>| ["left", "right", "center", "top", "middle", "bottom", "justify"].contains(&v.to_ascii_lowercase().as_str()))
            }
            _ => Some(value.into()),
        })
        .clean(signature).to_string()
}

fn https_only(value: &str) -> Option<&str> {
    let v = value.trim();
    (v.len() <= 2000 && v.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) && !v.chars().any(|c| c.is_whitespace() || "\"'<>".contains(c))).then_some(v)
}

/// Inline CSS kept one declaration at a time, and only one that cannot fetch, run or escape:
/// no escapes, comments, braces or angle brackets, no `expression(`, `javascript:`, `@import`,
/// `behavior`, `-moz-binding`, `image-set(` or `attr(`, no `position` or `z-index`, and every
/// `url(` a complete https one.
fn safe_style(css: &str) -> String {
    let mut kept = vec![];
    let (mut depth, mut quote, mut current) = (0u32, None::<char>, String::new());
    let mut parts = vec![];
    for ch in css.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '(' => depth += 1,
            None if ch == ')' => depth = depth.saturating_sub(1),
            None if ch == ';' && depth == 0 => { parts.push(std::mem::take(&mut current)); continue; }
            None => {}
        }
        current.push(ch);
    }
    parts.push(current);
    for part in parts {
        let Some((name, value)) = part.split_once(':') else { continue };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c == '-') || !name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            || matches!(name.as_str(), "position" | "behavior" | "z-index") || name.starts_with("-moz-") || name.starts_with("-ms-") {
            continue;
        }
        if value.is_empty() || value.len() > 300 || value.chars().any(|c| c.is_control() || "\\{}<>".contains(c)) || value.contains("/*") || value.contains("*/") {
            continue;
        }
        let lower = value.to_ascii_lowercase();
        let compact: String = lower.split_whitespace().collect();
        if ["expression(", "javascript:", "vbscript:", "@import", "behavior:", "-moz-binding", "image-set(", "attr("].iter().any(|bad| compact.contains(bad)) {
            continue;
        }
        let opened = compact.matches("url(").count();
        let mut urls_ok = true;
        let mut closed = 0;
        let mut rest = lower.as_str();
        while let Some(i) = rest.find("url(") {
            let after = &rest[i + 4..];
            let Some(end) = after.find(')') else { urls_ok = false; break };
            let inner = after[..end].trim().trim_matches(|c| c == '"' || c == '\'');
            if https_only(inner).is_none() { urls_ok = false; break; }
            closed += 1;
            rest = &after[end + 1..];
        }
        if !urls_ok || closed != opened { continue; }
        kept.push(format!("{}:{}", name, value));
    }
    kept.join(";")
}

fn signature_text(html: &str) -> String {
    #[derive(Default)]
    struct Text(RefCell<String>);

    impl TokenSink for Text {
        type Handle = ();

        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            let mut text = self.0.borrow_mut();
            match token {
                Token::CharacterTokens(chars) => text.push_str(&chars),
                Token::TagToken(tag) => match (tag.kind, tag.name.as_ref()) {
                    (TagKind::StartTag, "br") => text.push('\n'),
                    (TagKind::StartTag | TagKind::EndTag, "p" | "div" | "tr") if !text.ends_with('\n') => text.push('\n'),
                    (TagKind::EndTag, "td") => text.push('\t'),
                    _ => {}
                },
                _ => {}
            }
            TokenSinkResult::Continue
        }
    }

    let input = BufferQueue::default();
    input.push_back(html.into());
    let parser = Tokenizer::new(Text::default(), Default::default());
    let _ = parser.feed(&input);
    parser.end();
    parser.sink.0.into_inner()
}

/// "RE: " and the answered mail's subject, without stacking prefixes: "RE: Fwd: Quote" becomes
/// "RE: Quote", the way mail programs keep one conversation.
pub(super) fn reply_subject(original: &str) -> String {
    let mut rest = original.trim();
    loop {
        let lower = rest.to_ascii_lowercase();
        let cut = ["re:", "fw:", "fwd:", "aw:", "sv:"].iter().find(|p| lower.starts_with(*p)).map(|p| p.len());
        match cut {
            Some(n) => rest = rest[n..].trim_start(),
            None => break,
        }
    }
    format!("RE: {}", rest)
}

#[cfg(test)]
mod reply_subject_tests {
    use super::reply_subject;
    #[test]
    fn a_reply_takes_the_answered_subject_once() {
        assert_eq!(reply_subject("Quote for 20 licences"), "RE: Quote for 20 licences");
        assert_eq!(reply_subject("RE: Fwd: re: Quote"), "RE: Quote");
        assert_eq!(reply_subject("  FW: [TEST] Keelson send test 1 "), "RE: [TEST] Keelson send test 1");
    }
}

#[cfg(test)]
mod signature_tests {
    use super::{clean_signature, safe_style};

    #[test]
    fn a_house_signature_keeps_its_layout_images_and_styles() {
        let sig = r#"<table cellspacing="0" cellpadding="0" border="0" style="width:600px;color:rgb(24,33,46);font-family:Arial,Helvetica,sans-serif"><tbody><tr><td style="border-right:3px solid rgb(59,77,134);padding-right:14px" align="right"><a href="https://www.example.com/"><img src="https://x.example/logo.png" alt="Logo" width="84" height="50" style="width:84px;display:block"></a></td></tr></tbody></table>"#;
        let out = clean_signature(sig);
        for kept in ["cellspacing=\"0\"", "width:600px", "border-right:3px solid rgb(59,77,134)", "<tbody>", "src=\"https://x.example/logo.png\"", "alt=\"Logo\"", "width=\"84\"", "align=\"right\"", "href=\"https://www.example.com/\""] {
            assert!(out.contains(kept), "{} missing in {}", kept, out);
        }
    }

    #[test]
    fn nothing_that_fetches_runs_or_escapes_survives() {
        let sig = r#"<p onclick="x()" style="color:red;background:url(http://evil/x.png);width:expression(alert(1));position:fixed;font-size:13px">Hi</p><img src="http://evil/x.png"><img src="javascript:alert(1)"><a href="javascript:alert(1)">x</a><script>alert(1)</script><style>p{}</style><iframe src="https://e"></iframe>"#;
        let out = clean_signature(sig);
        for gone in ["onclick", "http://evil", "expression", "position", "javascript", "<script", "alert", "<style", "<iframe"] {
            assert!(!out.contains(gone), "{} survived in {}", gone, out);
        }
        assert!(out.contains("color:red") && out.contains("font-size:13px"), "{}", out);
        assert_eq!(safe_style("background:url(https://ok.example/a.png) no-repeat"), "background:url(https://ok.example/a.png) no-repeat");
        assert_eq!(safe_style("background:url(https://ok.example/a.png"), "");
        assert_eq!(safe_style("color:\\72 ed"), "");
    }
}
