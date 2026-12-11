//! Block layouts: a document described as a short list of blocks in the
//! contract, drawn by Keelson as HTML (screen, viewer) and as a PDF of its
//! own making (`pdf.rs`, no browser). The default way to write a document;
//! a free HTML `template` stays as the advanced option.
//!
//! ```yaml
//! documents:
//!   quotation:
//!     title: Quotation
//!     audience: customer
//!     lines: { entity: QuotationLine, via: quotation, sort: position }
//!     page: { size: A4, margin: 14mm, footer: "Page {page} of {pages}" }
//!     style: { color: "#1d3557" }
//!     layout:
//!       - header: { logo: logo, title: QUOTATION, text: ["**{company_name}**", "{company_address}"] }
//!       - table:
//!           rows: lines
//!           columns:
//!             - { title: DESCRIPTION, text: ["**{title}**", "{detail}"], bullets: bullets }
//!             - { title: AMOUNT, value: amount, money: true }
//!           total: { label: TOTAL, sums: { amount: subtotal } }
//!       - image: { asset: stamp, height: 28mm }
//!         when: doc.final
//! ```
//!
//! - Text is plain text with `{field}` placeholders (record fields, computed
//!   values, totals and lookups; in a table row the line's own fields;
//!   `{doc.version}` and the other `doc` values anywhere), a format after a
//!   bar (`{date|DD/MM/YYYY}`, `{total|money}`, `{name|upper}`,
//!   `{number|or:DRAFT}`) and `**bold**`. Nothing else is markup: values
//!   are shown as they are, escaped in HTML. A line whose placeholders are
//!   all empty disappears (`Attn: {attention}` with no attention).
//! - `when:` on any block, column, text line or terms row is an expression
//!   over the record (`tax_rate > 0`, `doc.final`); it shows the part only
//!   when true (a value that is not true or false counts as shown when it is
//!   not empty).
//! - The data is the same filtered data object a template sees, so a layout
//!   never shows more than the viewer (and the audience) may read; the
//!   contract check also refuses names the audience may not see.
//! - Checking and resolving are separate from drawing: `resolve` turns the
//!   blocks and the data into `Doc` (text already filled in, images read),
//!   and both `html` and `pdf::render` draw that same `Doc`.
use crate::barcode::Code;
use crate::documents::Embeds;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

pub const BLOCKS: [&str; 10] = ["header", "boxes", "box", "text", "table", "terms", "image", "barcode", "spacer", "page_break"];
pub const SIZES: [&str; 4] = ["A4", "A5", "Letter", "80mm"];
/// Points in a millimetre.
pub const MM: f32 = 72.0 / 25.4;
pub const FORMATS_HELP: &str = "money, upper, lower, or:TEXT, lines:1-3 (or lines:4-), before:TEXT, from:TEXT, or a date format such as DD/MM/YYYY; add |labels to bold each line's leading \"Label:\"";

// ---- text: placeholders and **bold**

/// One piece of a text string: literal text or a `{name|format}` placeholder.
#[derive(Debug, Clone, PartialEq)]
enum Piece {
    Lit(String),
    Ph(String, Option<String>),
}

fn pieces(s: &str) -> Vec<Piece> {
    let mut out = vec![];
    let mut lit = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '{' {
            if it.peek() == Some(&'{') {
                it.next();
                lit.push('{');
                continue;
            }
            let mut inner = String::new();
            let mut closed = false;
            for d in it.by_ref() {
                if d == '}' {
                    closed = true;
                    break;
                }
                inner.push(d);
            }
            if !closed {
                lit.push('{');
                lit.push_str(&inner);
                continue;
            }
            if !lit.is_empty() {
                out.push(Piece::Lit(std::mem::take(&mut lit)));
            }
            let (name, fmt) = match inner.split_once('|') {
                Some((n, f)) => (n.trim().to_string(), Some(f.trim().to_string())),
                None => (inner.trim().to_string(), None),
            };
            out.push(Piece::Ph(name, fmt));
        } else if c == '}' && it.peek() == Some(&'}') {
            it.next();
            lit.push('}');
        } else {
            lit.push(c);
        }
    }
    if !lit.is_empty() {
        out.push(Piece::Lit(lit));
    }
    out
}

/// `**bold**` segments of a text string, as (text, bold).
fn segments(s: &str) -> Vec<(String, bool)> {
    s.split("**").enumerate().filter(|(_, t)| !t.is_empty()).map(|(i, t)| (t.to_string(), i % 2 == 1)).collect()
}

/// A run of text in one style.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    pub bold: bool,
}

/// One line of text (it may wrap when drawn).
pub type Line = Vec<Run>;

pub fn plain(line: &Line) -> String {
    line.iter().map(|r| r.text.as_str()).collect()
}

fn is_date_format(f: &str) -> bool {
    ["YYYY", "MM", "DD", "D", "M", "HH", "mm", "Do", "ddd"].iter().any(|t| f.contains(t))
}

/// The `{name|format}` placeholders of a text string, as (name, format).
pub fn placeholders(s: &str) -> Vec<(String, Option<String>)> {
    pieces(s).into_iter().filter_map(|p| match p {
        Piece::Ph(n, f) => Some((n, f)),
        Piece::Lit(_) => None,
    }).collect()
}

/// Parses a 1-based, inclusive line range as an offset and optional count.
fn line_range(f: &str) -> Option<(usize, Option<usize>)> {
    let (start, end) = f.strip_prefix("lines:")?.split_once('-')?;
    let index = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then_some(s)?.parse::<usize>().ok();
    let start = index(start)?;
    let offset = start.checked_sub(1)?;
    let count = if end.is_empty() { None } else { Some(index(end)?.checked_sub(start)? + 1) };
    Some((offset, count))
}

/// Splits a trailing `labels` off a format: the format before it (if any),
/// and whether `labels` was given (`{terms|labels}`, `{terms|from:Order|labels}`).
fn split_labels(f: &str) -> (Option<&str>, bool) {
    if f.trim() == "labels" {
        return (None, true);
    }
    match f.rsplit_once('|') {
        Some((rest, last)) if last.trim() == "labels" => (Some(rest.trim()), true),
        _ => (Some(f), false),
    }
}

/// Is `f` a format a placeholder may name?
pub fn format_ok(f: &str) -> bool {
    match split_labels(f) {
        (None, _) => true,
        (Some(base), _) => format_ok_one(base),
    }
}

fn format_ok_one(f: &str) -> bool {
    if let Some(t) = f.strip_prefix("before:").or_else(|| f.strip_prefix("from:")) {
        return !t.trim().is_empty();
    }
    if f.starts_with("lines:") {
        return line_range(f).is_some();
    }
    matches!(f, "money" | "upper" | "lower") || f.starts_with("or:") || is_date_format(f)
}

/// A value as text, with an optional format.
pub fn show(v: &Value, fmt: Option<&str>) -> String {
    let base = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "Yes" } else { "No" }.to_string(),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => i.to_string(),
            (None, Some(f)) if f.fract() == 0.0 && f.abs() < 9e15 => format!("{}", f as i64),
            (None, Some(f)) => f.to_string(),
            _ => n.to_string(),
        },
        // a file field: its file names
        Value::Array(a) => a.iter().map(|x| x.get("name").map(|n| show(n, None)).unwrap_or_else(|| show(x, None))).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "),
        Value::Object(o) => o.get("name").map(|n| show(n, None)).unwrap_or_default(),
    };
    match fmt {
        None => base,
        Some("money") => {
            let n = match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().replace(',', "").parse::<f64>().ok(),
                _ => None,
            };
            n.map(crate::documents::money).unwrap_or_default()
        }
        Some("upper") => base.to_uppercase(),
        Some("lower") => base.to_lowercase(),
        Some(f) if f.starts_with("lines:") => line_range(f)
            .map(|(start, count)| base.lines().skip(start).take(count.unwrap_or(usize::MAX)).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default(),
        Some(f) if f.starts_with("before:") || f.starts_with("from:") => {
            // the lines before (or from) the first line that starts with the text,
            // ignoring case and leading spaces; `before:` keeps every line when
            // none matches, `from:` keeps none
            let (from, text) = match f.strip_prefix("from:") {
                Some(t) => (true, t),
                None => (false, &f[7..]),
            };
            let text = text.trim().to_lowercase();
            let lines: Vec<&str> = base.lines().collect();
            match (from, lines.iter().position(|l| l.trim_start().to_lowercase().starts_with(&text))) {
                (false, Some(i)) => lines[..i].join("\n"),
                (false, None) => base,
                (true, Some(i)) => lines[i..].join("\n"),
                (true, None) => String::new(),
            }
        }
        Some(f) if f.starts_with("or:") => {
            if base.trim().is_empty() {
                f[3..].to_string()
            } else {
                base
            }
        }
        Some(f) => {
            if base.is_empty() {
                base
            } else {
                crate::documents::format_date_str(&base, f)
            }
        }
    }
}

/// What text is filled in from: the record, or a line of the table being
/// drawn, and the `doc` values.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    pub record: &'a Value,
    pub doc: &'a Value,
    pub line: Option<&'a Value>,
}

impl<'a> Ctx<'a> {
    fn get(&self, name: &str) -> Value {
        if let Some(k) = name.strip_prefix("doc.") {
            return self.doc.get(k).cloned().unwrap_or(Value::Null);
        }
        self.line.unwrap_or(self.record).get(name).cloned().unwrap_or(Value::Null)
    }
}

/// Fills in a text string. `None` when it has placeholders and every one of
/// them is empty (the line disappears). A value with line breaks makes
/// several lines.
pub fn fill(s: &str, ctx: &Ctx) -> Option<Vec<Line>> {
    let lines = fill_lines(s, ctx)?;
    let n = lines.len();
    Some(lines.into_iter().filter(|l| n == 1 || !plain(l).trim().is_empty()).collect())
}

/// Where a line's leading label ends (just after its colon): a colon within
/// the first 40 characters, after some text and before a space or the end
/// of the line ("Payment Terms: 30 days"), so "10:30" and "https://" are not labels.
fn label_end(line: &str) -> Option<usize> {
    let (i, _) = line.char_indices().take(40).find(|(_, c)| *c == ':')?;
    let after = line[i + 1..].chars().next();
    (!line[..i].trim().is_empty() && after.map_or(true, char::is_whitespace)).then_some(i + 1)
}

/// A value's runs with each line's leading "Label:" in bold (`|labels`).
fn label_runs(t: &str) -> Vec<Run> {
    let mut out = vec![];
    for (i, line) in t.replace("\r\n", "\n").split('\n').enumerate() {
        if i > 0 {
            out.push(Run { text: "\n".into(), bold: false });
        }
        let cut = label_end(line).unwrap_or(0);
        if cut > 0 {
            out.push(Run { text: line[..cut].to_string(), bold: true });
        }
        if cut < line.len() {
            out.push(Run { text: line[cut..].to_string(), bold: false });
        }
    }
    out
}

fn fill_lines(s: &str, ctx: &Ctx) -> Option<Vec<Line>> {
    let (mut had, mut filled) = (false, false);
    let mut runs: Line = vec![];
    for (seg, bold) in segments(s) {
        for p in pieces(&seg) {
            let text = match p {
                Piece::Lit(t) => t,
                Piece::Ph(name, fmt) => {
                    had = true;
                    let (fmt, labels) = match fmt.as_deref() {
                        Some(f) => split_labels(f),
                        None => (None, false),
                    };
                    let t = show(&ctx.get(&name), fmt);
                    if !t.trim().is_empty() {
                        filled = true;
                    }
                    if labels && !bold {
                        runs.extend(label_runs(&t));
                        continue;
                    }
                    t
                }
            };
            if !text.is_empty() {
                runs.push(Run { text, bold });
            }
        }
    }
    if had && !filled {
        return None;
    }
    // split at line breaks
    let mut lines: Vec<Line> = vec![vec![]];
    for r in runs {
        let text = r.text.replace("\r\n", "\n");
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                lines.push(vec![]);
            }
            if !part.is_empty() {
                lines.last_mut().unwrap().push(Run { text: part.to_string(), bold: r.bold });
            }
        }
    }
    Some(lines)
}

/// The bindings an expression sees: the record's (or line's) values and `doc`.
fn truth(src: &str, ctx: &Ctx) -> bool {
    let mut b = ctx.line.unwrap_or(ctx.record).clone();
    if let Value::Object(o) = &mut b {
        o.insert("doc".into(), ctx.doc.clone());
    }
    if let Some(c) = keelson_engine::clock() {
        c.bind(&mut b);
    }
    match keelson_expr::parse(src).and_then(|e| keelson_expr::eval(&e, &b)) {
        Ok(Value::Bool(t)) => t,
        Ok(Value::Null) | Err(_) => false,
        Ok(Value::String(s)) => !s.trim().is_empty(),
        Ok(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Ok(Value::Array(a)) => !a.is_empty(),
        Ok(Value::Object(_)) => true,
    }
}

fn shown(def: &Value, ctx: &Ctx) -> bool {
    match def.get("when").and_then(|w| w.as_str()) {
        Some(w) => truth(w, ctx),
        None => true,
    }
}

/// A list of text lines (`text: "..."` or `text: [ "...", { text, when } ]`).
fn text_lines(v: Option<&Value>, ctx: &Ctx) -> Vec<Line> {
    let mut out = vec![];
    let items: Vec<&Value> = match v {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(x) => vec![x],
        None => vec![],
    };
    for it in items {
        let (s, ok) = match it {
            Value::String(s) => (s.as_str(), true),
            Value::Object(_) => (it.get("text").and_then(|t| t.as_str()).unwrap_or(""), shown(it, ctx)),
            _ => ("", false),
        };
        if ok {
            if let Some(ls) = fill(s, ctx) {
                out.extend(ls);
            }
        }
    }
    out
}

fn bullet_lines(value: &Value) -> Vec<String> {
    show(value, None).lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

// ---- lengths and colours

/// `14mm`, `1.5cm`, `0.5in`, `20pt`, `10px`, or a bare number of millimetres, in points.
pub fn length(v: &Value) -> Option<f32> {
    if let Some(n) = v.as_f64() {
        return Some(n as f32 * MM);
    }
    let s = v.as_str()?.trim();
    let (num, unit) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len()));
    let n: f32 = num.trim().parse().ok()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some(match unit {
        "" | "mm" => n * MM,
        "cm" => n * 10.0 * MM,
        "in" => n * 72.0,
        "pt" => n,
        "px" => n * 0.75,
        _ => return None,
    })
}

/// `#1d3557` or `#fff`.
pub fn color(s: &str) -> Option<[u8; 3]> {
    let h = s.strip_prefix('#')?;
    // ASCII hex digits only, before any slicing (a multi-byte letter would split)
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let h: String = if h.len() == 3 { h.chars().flat_map(|c| [c, c]).collect() } else { h.to_string() };
    if h.len() != 6 {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some([p(0)?, p(2)?, p(4)?])
}

/// A page margin: one to four lengths, as in CSS (top, right, bottom, left).
pub fn margins(v: &Value) -> Option<[f32; 4]> {
    let parts: Vec<f32> = match v {
        Value::String(s) => s.split_whitespace().map(|p| length(&json!(p))).collect::<Option<Vec<_>>>()?,
        other => vec![length(other)?],
    };
    Some(match parts.as_slice() {
        [a] => [*a, *a, *a, *a],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    })
}

// ---- the contract check

/// What a check needs to know about the document it is in.
pub struct Scope<'a> {
    pub contract: &'a Value,
    pub at: String,
    pub ent: &'a str,
    pub edef: &'a Value,
    pub line_ent: Option<(&'a str, &'a Value)>,
    pub hide: &'a BTreeSet<String>,
    pub lhide: &'a BTreeSet<String>,
    pub aud: &'a str,
    pub assets: &'a Map<String, Value>,
}

const DOC_KEYS: [&str; 6] = ["name", "title", "audience", "final", "version", "issued_at"];

fn doc_key(k: &str, row: bool) -> bool {
    DOC_KEYS.contains(&k) || (row && k == "first_line")
}

impl Scope<'_> {
    /// A name read in record context (`row == false`) or in a table row.
    fn name(&self, errs: &mut Vec<String>, at: &str, name: &str, row: bool) {
        if let Some(k) = name.strip_prefix("doc.") {
            if !doc_key(k, row) {
                errs.push(format!("{}: `{{{}}}`: doc has {}", at, name, DOC_KEYS.join(", ")));
            }
            return;
        }
        let (ent, def, hide) = match (row, self.line_ent) {
            (true, Some((le, ld))) => (le, ld, self.lhide),
            _ => (self.ent, self.edef, self.hide),
        };
        if !crate::declared(def, name) {
            errs.push(format!("{}: `{}` is not a field of {}", at, name, ent));
        } else if hide.contains(name) {
            errs.push(format!("{}: `{}` is not shown to a {} (it has a `read` list, or is worked out from one); a {} document cannot show it", at, name, self.aud, self.aud));
        }
    }

    fn text(&self, errs: &mut Vec<String>, at: &str, v: &Value, row: bool, extra: &[&str]) {
        let Some(s) = v.as_str() else {
            errs.push(format!("{}: must be text", at));
            return;
        };
        for p in pieces(s) {
            if let Piece::Ph(name, fmt) = p {
                if let Some(f) = &fmt {
                    if !format_ok(f) {
                        errs.push(format!("{}: `{{{}|{}}}`: unknown format; use {}", at, name, f, FORMATS_HELP));
                    }
                }
                if !extra.contains(&name.as_str()) {
                    self.name(errs, at, &name, row);
                }
            }
        }
    }

    fn texts(&self, errs: &mut Vec<String>, at: &str, v: &Value, row: bool) {
        let items: Vec<&Value> = match v {
            Value::Array(a) => a.iter().collect(),
            other => vec![other],
        };
        for (i, it) in items.iter().enumerate() {
            let at = if v.is_array() { format!("{}[{}]", at, i) } else { at.to_string() };
            match it {
                Value::String(_) => self.text(errs, &at, it, row, &[]),
                Value::Object(o) => {
                    keys(errs, &at, it, &["text", "when"]);
                    match o.get("text") {
                        Some(t) => self.text(errs, &format!("{}.text", at), t, row, &[]),
                        None => errs.push(format!("{}: needs `text`", at)),
                    }
                    self.when(errs, &at, it, row);
                }
                _ => errs.push(format!("{}: must be text, or {{ text, when }}", at)),
            }
        }
    }

    fn when(&self, errs: &mut Vec<String>, at: &str, def: &Value, row: bool) {
        self.when_with(errs, at, def, row, &[]);
    }

    /// `when`, where the names in `extra` are known too (a grouped total row's group field).
    fn when_with(&self, errs: &mut Vec<String>, at: &str, def: &Value, row: bool, extra: &[&str]) {
        let Some(w) = def.get("when") else { return };
        let Some(src) = w.as_str() else {
            errs.push(format!("{}.when: must be an expression such as \"tax_rate > 0\" or \"doc.final\"", at));
            return;
        };
        match keelson_expr::parse(src) {
            Err(e) => errs.push(format!("{}.when: {}", at, e.0)),
            Ok(e) => {
                for p in keelson_expr::paths(&e) {
                    if p[0] == "doc" {
                        if p.len() != 2 || !doc_key(&p[1], row) {
                            errs.push(format!("{}.when: `{}`: doc has {}", at, p.join("."), DOC_KEYS.join(", ")));
                        }
                    } else if p.len() == 1 && extra.contains(&p[0].as_str()) {
                    } else if p.len() > 1 {
                        errs.push(format!("{}.when: `{}` reads through a link; add a computed field (`{}: {{ expr: \"{}\" }}`) and name that", at, p.join("."), p.join("_"), p.join(".")));
                    } else {
                        self.name(errs, &format!("{}.when", at), &p[0], row);
                    }
                }
            }
        }
    }

    fn asset(&self, errs: &mut Vec<String>, at: &str, v: &Value, kind: &str) {
        let name = v.as_str().unwrap_or("");
        match self.assets.get(name) {
            None => errs.push(format!("{}: asset `{}` is not declared; add it under `assets` in the contract", at, name)),
            Some(d) if d.get("kind").and_then(|k| k.as_str()).unwrap_or("image") != kind => errs.push(format!("{}: asset `{}` is not a {} (it is declared as kind {})", at, name, kind, d.get("kind").and_then(|k| k.as_str()).unwrap_or("?"))),
            _ => {}
        }
    }

    /// An image read from a file: a file field of the record, a computed
    /// value holding one, or a path through links (`issuing_company.logo`)
    /// ending on a stored file field.
    fn file_field(&self, errs: &mut Vec<String>, at: &str, v: &Value) {
        let Some(name) = v.as_str().filter(|n| !n.is_empty()) else {
            errs.push(format!("{}: must name a file field, such as `logo` or `issuing_company.logo`", at));
            return;
        };
        if !name.contains('.') {
            self.name(errs, at, name, false);
            if self.edef.pointer(&format!("/fields/{}/type", name)).and_then(|t| t.as_str()).is_some_and(|t| t != "file") {
                errs.push(format!("{}: `{}` is not a file field", at, name));
            }
            return;
        }
        let path: Vec<String> = name.split('.').map(String::from).collect();
        match crate::lookups::resolve(self.contract, self.edef, &path) {
            Err(e) => errs.push(format!("{}: {}", at, e)),
            Ok(t) if t.computed || t.def.get("type").and_then(|x| x.as_str()) != Some("file") => {
                errs.push(format!("{}: `{}` is not a file field of {}", at, name, t.entity));
            }
            Ok(_) => {
                if self.aud != "internal" && crate::documents::outside_path_hidden(self.contract, self.ent, &path) {
                    errs.push(format!("{}: `{}` is not shown to a {} (a field on the way has a `read` list); a {} document cannot show it", at, name, self.aud, self.aud));
                }
            }
        }
    }

    fn len(&self, errs: &mut Vec<String>, at: &str, v: Option<&Value>) {
        if let Some(v) = v {
            if length(v).is_none() {
                errs.push(format!("{}: must be a length such as 6mm, 1cm, 12pt or 0.5in", at));
            }
        }
    }

    fn align(&self, errs: &mut Vec<String>, at: &str, v: Option<&Value>) {
        if let Some(v) = v {
            if !matches!(v.as_str(), Some("left" | "center" | "right")) {
                errs.push(format!("{}: must be left, center or right", at));
            }
        }
    }
}

fn keys(errs: &mut Vec<String>, at: &str, v: &Value, allowed: &[&str]) {
    for k in v.as_object().into_iter().flat_map(|o| o.keys()) {
        if !allowed.contains(&k.as_str()) {
            errs.push(format!("{}: unknown option `{}` (use {})", at, k, allowed.join(", ")));
        }
    }
}

/// The block name and body of a layout item, with its `when`.
fn split_item(item: &Value) -> Option<(&str, Value, Option<&Value>)> {
    match item {
        Value::String(s) => Some((s.as_str(), Value::Null, None)),
        Value::Object(o) => {
            let kinds: Vec<&String> = o.keys().filter(|k| k.as_str() != "when").collect();
            if kinds.len() != 1 {
                return None;
            }
            Some((kinds[0].as_str(), o[kinds[0]].clone(), o.get("when")))
        }
        _ => None,
    }
}

/// Checks a document's `layout`, `page` and `style`.
pub fn check(s: &Scope, ddef: &Value) -> Vec<String> {
    let mut errs = vec![];
    let at = &s.at;
    if let Some(p) = ddef.get("page") {
        keys(&mut errs, &format!("{}.page", at), p, &["size", "margin", "footer"]);
        if let Some(z) = p.get("size") {
            if !z.as_str().map(|z| SIZES.contains(&z)).unwrap_or(false) {
                errs.push(format!("{}.page.size: must be one of {}", at, SIZES.join(", ")));
            }
        }
        if let Some(m) = p.get("margin") {
            if margins(m).is_none() {
                errs.push(format!("{}.page.margin: must be one to four lengths such as \"14mm\" or \"14mm 14mm 18mm\"", at));
            }
        }
        if let Some(f) = p.get("footer") {
            s.text(&mut errs, &format!("{}.page.footer", at), f, false, &["page", "pages"]);
        }
    }
    if let Some(st) = ddef.get("style") {
        keys(&mut errs, &format!("{}.style", at), st, &["color", "fill", "grid", "leading", "gap", "font", "size"]);
        for k in ["color", "fill"] {
            if let Some(c) = st.get(k) {
                if c.as_str().and_then(color).is_none() {
                    errs.push(format!("{}.style.{}: must be a colour such as \"#1d3557\"", at, k));
                }
            }
        }
        if let Some(g) = st.get("grid") {
            if !g.is_boolean() {
                errs.push(format!("{}.style.grid: must be true or false", at));
            }
        }
        if let Some(l) = st.get("leading") {
            if !l.as_f64().map(|l| (1.0..=2.0).contains(&l)).unwrap_or(false) {
                errs.push(format!("{}.style.leading: must be a line height from 1 to 2 (times the font size; 1.4 by default)", at));
            }
        }
        if let Some(g) = st.get("gap") {
            if !length(g).is_some_and(|h| h.is_finite() && h >= 0.0) {
                errs.push(format!("{}.style.gap: must be a non-negative length such as 3mm", at));
            }
        }
        if let Some(f) = st.get("font") {
            s.asset(&mut errs, &format!("{}.style.font", at), f, "font");
        }
        if let Some(z) = st.get("size") {
            if !z.as_f64().map(|z| (6.0..=24.0).contains(&z)).unwrap_or(false) {
                errs.push(format!("{}.style.size: must be a font size in points from 6 to 24", at));
            }
        }
    }
    let Some(items) = ddef.get("layout").and_then(|l| l.as_array()) else {
        errs.push(format!("{}.layout: must be a list of blocks ({})", at, BLOCKS.join(", ")));
        return errs;
    };
    for (i, item) in items.iter().enumerate() {
        let at = format!("{}.layout[{}]", at, i);
        let Some((kind, body, when)) = split_item(item) else {
            errs.push(format!("{}: must be one block such as `- text: ...` (blocks: {}), with an optional `when`", at, BLOCKS.join(", ")));
            continue;
        };
        if !BLOCKS.contains(&kind) {
            errs.push(format!("{}: unknown block `{}` (use {})", at, kind, BLOCKS.join(", ")));
            continue;
        }
        if let Some(w) = when {
            s.when(&mut errs, &at, &json!({"when": w}), false);
        }
        let at = format!("{}.{}", at, kind);
        if body.is_object() {
            s.when(&mut errs, &at, &body, false);
        }
        check_block(s, &mut errs, &at, kind, &body, ddef);
    }
    errs
}

fn check_block(s: &Scope, errs: &mut Vec<String>, at: &str, kind: &str, body: &Value, ddef: &Value) {
    match kind {
        "page_break" => {
            if !(body.is_null() || body == &json!(true) || body.as_object().map(|o| o.keys().all(|k| k == "when")).unwrap_or(false)) {
                errs.push(format!("{}: write `- page_break` (it takes no options)", at));
            }
        }
        "spacer" => {
            if body.is_object() {
                keys(errs, at, body, &["height", "when"]);
                s.len(errs, &format!("{}.height", at), body.get("height"));
            } else if length(body).is_none() {
                errs.push(format!("{}: must be a height such as 6mm", at));
            }
        }
        "text" => match body {
            Value::String(_) | Value::Array(_) => s.texts(errs, at, body, false),
            Value::Object(o) => {
                keys(errs, at, body, &["text", "size", "align", "color", "when"]);
                match o.get("text") {
                    Some(t) => s.texts(errs, &format!("{}.text", at), t, false),
                    None => errs.push(format!("{}: needs `text`", at)),
                }
                if let Some(z) = o.get("size") {
                    if !z.as_f64().map(|z| (5.0..=48.0).contains(&z)).unwrap_or(false) {
                        errs.push(format!("{}.size: must be a font size in points from 5 to 48", at));
                    }
                }
                if let Some(c) = o.get("color") {
                    if c.as_str().and_then(color).is_none() {
                        errs.push(format!("{}.color: must be a colour such as \"#1d3557\"", at));
                    }
                }
                s.align(errs, &format!("{}.align", at), o.get("align"));
            }
            _ => errs.push(format!("{}: must be text, a list of lines, or {{ text, size, align }}", at)),
        },
        "header" => {
            keys(errs, at, body, &["logo", "title", "text", "rule", "when"]);
            if let Some(r) = body.get("rule") {
                if !r.is_boolean() {
                    errs.push(format!("{}.rule: must be true or false (a thin line under the header)", at));
                }
            }
            if !body.is_object() {
                errs.push(format!("{}: must be a map such as {{ logo: logo, title: QUOTATION, text: [...] }}", at));
                return;
            }
            match body.get("logo") {
                Some(l @ Value::Object(_)) => {
                    let at = format!("{}.logo", at);
                    keys(errs, &at, l, &["field", "asset"]);
                    match l.get("field") {
                        Some(f) => s.file_field(errs, &format!("{}.field", at), f),
                        None => errs.push(format!("{}: needs `field` (a file field, e.g. issuing_company.logo), with an optional `asset` to fall back to", at)),
                    }
                    if let Some(a) = l.get("asset") {
                        s.asset(errs, &format!("{}.asset", at), a, "image");
                    }
                }
                Some(l) => s.asset(errs, &format!("{}.logo", at), l, "image"),
                None => {}
            }
            if let Some(t) = body.get("title") {
                let at = format!("{}.title", at);
                if t.is_object() {
                    keys(errs, &at, t, &["text", "bold"]);
                    match t.get("text") {
                        Some(text) => s.text(errs, &format!("{}.text", at), text, false, &[]),
                        None => errs.push(format!("{}: needs `text`", at)),
                    }
                    check_bold(errs, &at, t);
                } else {
                    s.text(errs, &at, t, false, &[]);
                }
            }
            if let Some(t) = body.get("text") {
                s.texts(errs, &format!("{}.text", at), t, false);
            }
        }
        "box" => check_box(s, errs, at, body, true),
        "boxes" => match body.as_array() {
            Some(a) if !a.is_empty() => {
                for (i, b) in a.iter().enumerate() {
                    check_box(s, errs, &format!("{}[{}]", at, i), b, false);
                }
            }
            _ => errs.push(format!("{}: must be a list of boxes, e.g. [{{ title: ADDRESS, width: 2, text: [...] }}, ...]", at)),
        },
        "terms" => {
            keys(errs, at, body, &["title", "rows", "when"]);
            if let Some(t) = body.get("title") {
                s.text(errs, &format!("{}.title", at), t, false, &[]);
            }
            match body.get("rows").and_then(|r| r.as_array()) {
                Some(rows) => {
                    for (i, r) in rows.iter().enumerate() {
                        let at = format!("{}.rows[{}]", at, i);
                        keys(errs, &at, r, &["label", "value", "when"]);
                        match (r.get("label"), r.get("value")) {
                            (Some(l), Some(v)) => {
                                s.text(errs, &format!("{}.label", at), l, false, &[]);
                                s.texts(errs, &format!("{}.value", at), v, false);
                            }
                            _ => errs.push(format!("{}: needs `label` and `value`", at)),
                        }
                        s.when(errs, &at, r, false);
                    }
                }
                None => errs.push(format!("{}.rows: must be a list of {{ label, value }}", at)),
            }
        }
        "image" => {
            keys(errs, at, body, &["asset", "field", "width", "height", "align", "when"]);
            if body.get("asset").is_none() && body.get("field").is_none() {
                errs.push(format!("{}: needs `asset` (a declared image), `field` (a file field of the record, or one through a link such as issuing_company.logo), or both (the field, falling back to the asset)", at));
            }
            if let Some(a) = body.get("asset") {
                s.asset(errs, &format!("{}.asset", at), a, "image");
            }
            if let Some(f) = body.get("field") {
                s.file_field(errs, &format!("{}.field", at), f);
            }
            s.len(errs, &format!("{}.width", at), body.get("width"));
            s.len(errs, &format!("{}.height", at), body.get("height"));
            s.align(errs, &format!("{}.align", at), body.get("align"));
        }
        "barcode" => match body {
            Value::String(_) => s.text(errs, at, body, false, &[]),
            Value::Object(o) => {
                keys(errs, at, body, &["value", "kind", "width", "height", "align", "text", "when"]);
                match o.get("value") {
                    Some(v) => s.text(errs, &format!("{}.value", at), v, false, &[]),
                    None => errs.push(format!("{}: needs `value`, the text to encode, e.g. \"{{code}}\"", at)),
                }
                check_barcode_kind(errs, at, o.get("kind"));
                if o.get("text").is_some_and(|t| !t.is_boolean()) {
                    errs.push(format!("{}.text: must be true or false (print the value under the code)", at));
                }
                s.len(errs, &format!("{}.width", at), o.get("width"));
                s.len(errs, &format!("{}.height", at), o.get("height"));
                s.align(errs, &format!("{}.align", at), o.get("align"));
            }
            _ => errs.push(format!("{}: must be the value to encode, e.g. \"{{code}}\", or {{ value, kind, width, height, align, text }}", at)),
        },
        "table" => {
            keys(errs, at, body, &["rows", "columns", "notes", "total", "when"]);
            if body.get("rows").and_then(|r| r.as_str()) != Some("lines") {
                errs.push(format!("{}.rows: must be `lines` (the document's lines)", at));
            }
            if ddef.get("lines").is_none() {
                errs.push(format!("{}: lists `lines`, but the document has no `lines` (add lines: {{ entity, via, sort }})", at));
            }
            let Some(cols) = body.get("columns").and_then(|c| c.as_array()).filter(|c| !c.is_empty()) else {
                errs.push(format!("{}.columns: must be a list of columns, e.g. [{{ title: QTY, value: quantity, align: right }}]", at));
                return;
            };
            let mut values = vec![];
            for (i, c) in cols.iter().enumerate() {
                let at = format!("{}.columns[{}]", at, i);
                keys(errs, &at, c, &["title", "value", "text", "bullets", "width", "align", "money", "barcode", "when"]);
                if c.get("barcode").is_some() {
                    check_barcode_kind(errs, &at, c.get("barcode"));
                }
                if let Some(t) = c.get("title") {
                    s.text(errs, &format!("{}.title", at), t, false, &[]);
                }
                match (c.get("value"), c.get("text")) {
                    (Some(v), None) => {
                        let name = v.as_str().unwrap_or("");
                        s.name(errs, &format!("{}.value", at), name, true);
                        values.push(name.to_string());
                    }
                    (None, Some(t)) => s.texts(errs, &format!("{}.text", at), t, true),
                    _ => errs.push(format!("{}: needs either `value` (a field of the line) or `text` (lines with {{field}} placeholders)", at)),
                }
                if let Some(b) = c.get("bullets") {
                    s.name(errs, &format!("{}.bullets", at), b.as_str().unwrap_or(""), true);
                }
                if let Some(m) = c.get("money") {
                    if !m.is_boolean() {
                        errs.push(format!("{}.money: must be true or false", at));
                    }
                }
                if let Some(w) = c.get("width") {
                    if width(w).is_none() {
                        errs.push(format!("{}.width: must be a share such as 2 (relative to the other columns), a percentage such as \"30%\", or a length such as 25mm", at));
                    }
                }
                s.align(errs, &format!("{}.align", at), c.get("align"));
                s.when(errs, &at, c, false);
            }
            if let Some(notes) = body.get("notes") {
                match notes.as_array() {
                    Some(rows) => {
                        for (i, row) in rows.iter().enumerate() {
                            let at = format!("{}.notes[{}]", at, i);
                            if !row.is_object() {
                                errs.push(format!("{}: must be a row with `text` or `bullets`", at));
                                continue;
                            }
                            keys(errs, &at, row, &["text", "bullets", "when"]);
                            match (row.get("text"), row.get("bullets")) {
                                (None, None) => errs.push(format!("{}: needs `text` or `bullets`", at)),
                                (text, bullets) => {
                                    if let Some(t) = text {
                                        s.texts(errs, &format!("{}.text", at), t, false);
                                    }
                                    if let Some(b) = bullets {
                                        match b.as_str() {
                                            Some(field) => s.name(errs, &format!("{}.bullets", at), field, false),
                                            None => errs.push(format!("{}.bullets: must name a field of the record", at)),
                                        }
                                    }
                                }
                            }
                            s.when(errs, &at, row, false);
                        }
                    }
                    None => errs.push(format!("{}.notes: must be a list of rows with `text` or `bullets`", at)),
                }
            }
            match body.get("total") {
                None => {}
                Some(Value::Array(rows)) if !rows.is_empty() => {
                    for (i, t) in rows.iter().enumerate() {
                        check_total(s, errs, &format!("{}.total[{}]", at, i), t, &values);
                    }
                }
                Some(t @ Value::Object(_)) => check_total(s, errs, &format!("{}.total", at), t, &values),
                Some(_) => errs.push(format!("{}.total: must be a row {{ label, sums }} or a list of rows, e.g. [{{ label: SUBTOTAL, sums: {{ amount: subtotal }} }}, {{ label: \"Tax {{rate}}%\", group: rate, sums: {{ tax: sum }} }}]", at)),
            }
        }
        _ => {}
    }
}

fn check_barcode_kind(errs: &mut Vec<String>, at: &str, kind: Option<&Value>) {
    if let Some(k) = kind {
        if !k.as_str().is_some_and(|k| crate::barcode::KINDS.contains(&k)) {
            errs.push(format!("{}.{}: must be one of {}", at, if at.contains(".columns[") { "barcode" } else { "kind" }, crate::barcode::KINDS.join(", ")));
        }
    }
}

/// One total row of a table: `{ label, sums, when }`, or with `group: <a
/// line field>` one row for each value of that field among the lines.
fn check_total(s: &Scope, errs: &mut Vec<String>, at: &str, t: &Value, values: &[String]) {
    if !t.is_object() {
        errs.push(format!("{}: must be a row such as {{ label: TOTAL, sums: {{ amount: subtotal }} }}", at));
        return;
    }
    keys(errs, at, t, &["label", "sums", "group", "bold", "when"]);
    check_bold(errs, at, t);
    let group = match t.get("group") {
        None => None,
        Some(g) => match g.as_str() {
            Some(g) => {
                s.name(errs, &format!("{}.group", at), g, true);
                Some(g)
            }
            None => {
                errs.push(format!("{}.group: must name a field of the lines, such as `rate`", at));
                None
            }
        },
    };
    let extra: Vec<&str> = group.into_iter().collect();
    if let Some(l) = t.get("label") {
        s.text(errs, &format!("{}.label", at), l, false, &extra);
    }
    s.when_with(errs, at, t, false, &extra);
    match t.get("sums").and_then(|x| x.as_object()) {
        Some(sums) => {
            for (k, v) in sums {
                if !values.iter().any(|x| x == k) {
                    errs.push(format!("{}.sums: `{}` is not the `value` of a column", at, k));
                }
                match (v.as_str(), group) {
                    (Some("sum"), _) => {}
                    (Some(_), Some(g)) => errs.push(format!("{}.sums.{}: a row per `{}` adds up its own lines; write `sum`", at, k, g)),
                    (Some(f), None) => s.name(errs, &format!("{}.sums.{}", at, k), f, false),
                    (None, _) => errs.push(format!("{}.sums.{}: must name a field of the record (such as subtotal) or be `sum`", at, k)),
                }
            }
        }
        None => errs.push(format!("{}.sums: must be a map from a column's `value` to a field of the record, e.g. {{ amount: subtotal }}", at)),
    }
}

fn check_bold(errs: &mut Vec<String>, at: &str, def: &Value) {
    if def.get("bold").is_some_and(|b| !b.is_boolean()) {
        errs.push(format!("{}.bold: must be true or false", at));
    }
}

fn check_box(s: &Scope, errs: &mut Vec<String>, at: &str, b: &Value, single: bool) {
    let allowed: &[&str] = if single { &["title", "text", "at", "align", "panel", "note", "when"] } else { &["title", "text", "width", "then", "align", "joined", "note", "when"] };
    if !b.is_object() {
        errs.push(format!("{}: must be a map such as {{ title: ADDRESS, text: [...] }}", at));
        return;
    }
    keys(errs, at, b, allowed);
    if let Some(a) = b.get("align") {
        if !matches!(a.as_str(), Some("left" | "center" | "right")) {
            errs.push(format!("{}.align: must be left, center or right", at));
        }
    }
    for k in ["joined", "panel"] {
        if let Some(v) = b.get(k) {
            if !v.is_boolean() {
                errs.push(format!("{}.{}: must be true or false", at, k));
            }
        }
    }
    if let Some(t) = b.get("title") {
        s.text(errs, &format!("{}.title", at), t, false, &[]);
    }
    if let Some(t) = b.get("text") {
        s.texts(errs, &format!("{}.text", at), t, false);
    }
    if let Some(t) = b.get("note") {
        s.texts(errs, &format!("{}.note", at), t, false);
    }
    s.when(errs, at, b, false);
    if let Some(a) = b.get("at") {
        if a.as_str() != Some("bottom") {
            errs.push(format!("{}.at: the only value is `bottom` (kept at the foot of the last page)", at));
        }
    }
    if let Some(w) = b.get("width") {
        if !w.as_f64().map(|w| w > 0.0).unwrap_or(false) {
            errs.push(format!("{}.width: must be a number, its share of the row (2 is twice as wide as 1)", at));
        }
    }
    if let Some(t) = b.get("then") {
        keys(errs, &format!("{}.then", at), t, &["title", "text"]);
        if let Some(x) = t.get("title") {
            s.text(errs, &format!("{}.then.title", at), x, false, &[]);
        }
        if let Some(x) = t.get("text") {
            s.texts(errs, &format!("{}.then.text", at), x, false);
        }
    }
}

/// The assets a layout names (logo, images, the font), each once.
pub fn asset_names(ddef: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut add = |v: Option<&Value>| {
        if let Some(n) = v.and_then(|v| v.as_str()) {
            if !out.iter().any(|o| o == n) {
                out.push(n.to_string());
            }
        }
    };
    add(ddef.pointer("/style/font"));
    for item in ddef.get("layout").and_then(|l| l.as_array()).into_iter().flatten() {
        if let Some((kind, body, _)) = split_item(item) {
            match kind {
                "header" => add(body.get("logo").map(|l| l.get("asset").unwrap_or(l))),
                "image" => add(body.get("asset")),
                _ => {}
            }
        }
    }
    out
}

/// The file fields the layout shows images from (header logos and image
/// blocks), each once: names of the record and paths through links.
pub fn image_fields(ddef: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for item in ddef.get("layout").and_then(|l| l.as_array()).into_iter().flatten() {
        let Some((kind, body, _)) = split_item(item) else { continue };
        let f = match kind {
            "header" => body.pointer("/logo/field"),
            "image" => body.get("field"),
            _ => None,
        };
        if let Some(f) = f.and_then(|f| f.as_str()) {
            if !out.iter().any(|o| o == f) {
                out.push(f.to_string());
            }
        }
    }
    out
}

/// The paths through links (`issuing_company.logo`) the layout shows images from.
pub fn image_paths(ddef: &Value) -> Vec<Vec<String>> {
    image_fields(ddef).into_iter().filter(|f| f.contains('.')).map(|f| f.split('.').map(String::from).collect()).collect()
}

/// Does the layout show images from file fields?
pub fn wants_images(ddef: &Value) -> bool {
    !image_fields(ddef).is_empty()
}

// ---- resolving: blocks + data → what is drawn

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A code's size in points: a 1D code 0.33 mm a module (EAN's nominal size)
/// and 15 mm tall, a QR code 25 mm square, unless given. A QR code is square:
/// the smaller of width and height.
pub fn barcode_size(code: &Code, w: Option<f32>, h: Option<f32>) -> (f32, f32) {
    match code {
        Code::Bars(b) => (w.unwrap_or(b.len() as f32 * 0.33 * MM), h.unwrap_or(15.0 * MM)),
        Code::Matrix { .. } => {
            let side = match (w, h) {
                (Some(w), Some(h)) => w.min(h),
                (Some(x), None) | (None, Some(x)) => x,
                (None, None) => 25.0 * MM,
            };
            (side, side)
        }
    }
}

fn align_of(v: Option<&Value>, default: Align) -> Align {
    match v.and_then(|a| a.as_str()) {
        Some("left") => Align::Left,
        Some("center") => Align::Center,
        Some("right") => Align::Right,
        _ => default,
    }
}

/// An image to draw: its bytes as stored (PNG, JPEG or WebP).
#[derive(Debug, Clone)]
pub struct Img {
    pub name: String,
    pub mime: String,
    pub bytes: Arc<Vec<u8>>,
}

/// A column's width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Width {
    /// Sized to fit its content (numbers, money).
    Auto,
    /// A share of what the fixed and fitted columns leave.
    Share(f32),
    /// A fraction of the table's width.
    Percent(f32),
    /// Points.
    Fixed(f32),
}

fn width(v: &Value) -> Option<Width> {
    if let Some(n) = v.as_f64() {
        return (n > 0.0).then_some(Width::Share(n as f32));
    }
    let s = v.as_str()?.trim();
    if let Some(p) = s.strip_suffix('%') {
        let p: f32 = p.trim().parse().ok()?;
        return (p > 0.0 && p <= 100.0).then_some(Width::Percent(p / 100.0));
    }
    length(&json!(s)).map(Width::Fixed)
}

#[derive(Debug, Clone)]
pub struct Section {
    pub title: Option<String>,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone)]
pub struct BoxDef {
    pub share: f32,
    pub sections: Vec<Section>,
    /// Unboxed lines below the whole group, in box order.
    pub note: Vec<Line>,
    /// Text alignment inside the box (titles too).
    pub align: Align,
    /// In `boxes`: drawn against the box before it, no gap, sharing its height.
    pub joined: bool,
    /// A `box` drawn as a tinted panel: a coloured rule on top, its title as coloured text.
    pub panel: bool,
}

#[derive(Debug, Clone)]
pub struct Column {
    pub title: String,
    pub width: Width,
    pub align: Align,
    /// Each cell's value drawn as this kind of code, above the value.
    pub barcode: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Cell {
    pub lines: Vec<Line>,
    pub bullets: Vec<String>,
    /// Drawn above the lines (a `barcode` column).
    pub code: Option<Code>,
}

#[derive(Debug, Clone)]
pub struct TotalRow {
    pub label: String,
    pub cells: Vec<Option<String>>,
    pub bold: bool,
}

#[derive(Debug, Clone)]
pub enum Block {
    Header { logo: Option<Img>, title: String, bold: bool, lines: Vec<Line>, rule: bool },
    Boxes(Vec<BoxDef>),
    Text { lines: Vec<Line>, size: Option<f32>, align: Align, color: Option<[u8; 3]> },
    /// `totals`: rows under the lines, each a label and a value per column.
    Table { columns: Vec<Column>, rows: Vec<Vec<Cell>>, totals: Vec<TotalRow> },
    Terms { title: Option<String>, rows: Vec<(String, Vec<Line>)> },
    Image { img: Img, width: Option<f32>, height: Option<f32>, align: Align },
    /// `text`: printed under the code.
    Barcode { code: Code, width: f32, height: f32, align: Align, text: Option<String> },
    Spacer(f32),
    PageBreak,
}

/// A document ready to draw.
#[derive(Debug, Clone)]
pub struct Doc {
    pub title: String,
    /// Width and height in points; a height of 0 is a receipt roll (as long as its content).
    pub page: (f32, f32),
    pub margin: [f32; 4],
    pub footer: Option<String>,
    pub color: [u8; 3],
    /// `style.fill`: title bars and table header cells drawn in this light
    /// colour with dark text, instead of `color` with white text.
    pub fill: Option<[u8; 3]>,
    /// `style.grid`: every table cell bordered, headers centred, the total's
    /// label beside its sums; boxes keep their own height.
    pub grid: bool,
    /// Line height, times the font size.
    pub leading: f32,
    /// Space between layout blocks. The default is 5mm.
    pub gap: Option<f32>,
    pub size: f32,
    pub font: Option<Img>,
    pub blocks: Vec<Block>,
    /// Kept at the foot of the last page.
    pub bottom: Vec<Block>,
    pub draft: bool,
}

pub fn page_size(name: &str) -> (f32, f32) {
    match name {
        "A5" => (148.0 * MM, 210.0 * MM),
        "Letter" => (612.0, 792.0),
        "80mm" => (80.0 * MM, 0.0),
        _ => (210.0 * MM, 297.0 * MM),
    }
}

pub const DRAFT_TEXT: &str = "DRAFT: this document has not been issued and changes when the record changes.";

/// Fills in a layout from a data object (`record`, `lines`, `doc`) and what
/// `gather` read. Fails when a block that is shown needs an asset that is
/// not available.
pub fn resolve(ddef: &Value, data: &Value, embeds: &Embeds, draft: bool) -> Result<Doc, String> {
    resolve_with_barcode_budget(ddef, data, embeds, draft, crate::pdf::MAX_OPS)
}

fn resolve_with_barcode_budget(ddef: &Value, data: &Value, embeds: &Embeds, draft: bool, mut barcode_budget: usize) -> Result<Doc, String> {
    let null = Value::Null;
    let record = data.get("record").unwrap_or(&null);
    let doc = data.get("doc").unwrap_or(&null);
    let ctx = Ctx { record, doc, line: None };
    let lines: Vec<&Value> = data.get("lines").and_then(|l| l.as_array()).map(|l| l.iter().collect()).unwrap_or_default();
    let asset = |name: &str| -> Result<Img, String> {
        match embeds.assets.get(name) {
            Some((mime, bytes)) => Ok(Img { name: name.to_string(), mime: mime.clone(), bytes: bytes.clone() }),
            None => Err(embeds.missing.get(name).cloned().unwrap_or_else(|| format!("asset `{}` is not available", name))),
        }
    };
    // `{ field, asset }`: the image in the file field (read through links for
    // `a.b`), else the asset; nothing when neither gives one
    let picture = |def: &Value| -> Result<Option<Img>, String> {
        if let Some(f) = def.get("field").and_then(|f| f.as_str()) {
            let mut ids = vec![];
            crate::documents::image_files(record.get(f).unwrap_or(&null), &mut ids);
            if let Some((mime, bytes)) = ids.iter().find_map(|id| embeds.images.get(id)) {
                return Ok(Some(Img { name: f.to_string(), mime: mime.clone(), bytes: bytes.clone() }));
            }
        }
        match def.get("asset").and_then(|a| a.as_str()) {
            Some(a) => asset(a).map(Some),
            None => Ok(None),
        }
    };
    let one = |v: Option<&Value>| -> String { v.and_then(|v| v.as_str()).and_then(|s| fill(s, &ctx)).map(|ls| ls.iter().map(plain).collect::<Vec<_>>().join(" ")).unwrap_or_default() };
    let page = ddef.get("page").cloned().unwrap_or(Value::Null);
    let size_name = page.get("size").and_then(|s| s.as_str()).unwrap_or("A4");
    let receipt = size_name == "80mm";
    let margin = page.get("margin").and_then(margins).unwrap_or(if receipt { [4.0 * MM; 4] } else { [14.0 * MM, 14.0 * MM, 18.0 * MM, 14.0 * MM] });
    let style = ddef.get("style").cloned().unwrap_or(Value::Null);
    let font = match style.get("font").and_then(|f| f.as_str()) {
        Some(f) => Some(asset(f)?),
        None => None,
    };
    let mut out = Doc {
        title: doc.get("title").and_then(|t| t.as_str()).unwrap_or("Document").to_string(),
        page: page_size(size_name),
        margin,
        footer: page.get("footer").and_then(|f| f.as_str()).map(|f| f.to_string()),
        color: style.get("color").and_then(|c| c.as_str()).and_then(color).unwrap_or([0x1d, 0x35, 0x57]),
        fill: style.get("fill").and_then(|c| c.as_str()).and_then(color),
        grid: style.get("grid").and_then(|g| g.as_bool()).unwrap_or(false),
        leading: style.get("leading").and_then(|l| l.as_f64()).map(|l| (l as f32).clamp(1.0, 2.0)).unwrap_or(1.4),
        gap: style.get("gap").and_then(length),
        size: style.get("size").and_then(|s| s.as_f64()).map(|s| s as f32).unwrap_or(if receipt { 8.5 } else { 9.5 }),
        font,
        blocks: vec![],
        bottom: vec![],
        draft,
    };
    // the footer's own placeholders, page numbers aside
    if let Some(f) = &out.footer {
        let kept = f.replace("{page}", "\u{1}").replace("{pages}", "\u{2}");
        out.footer = Some(fill(&kept, &ctx).map(|ls| ls.iter().map(plain).collect::<Vec<_>>().join(" ")).unwrap_or_default().replace('\u{1}', "{page}").replace('\u{2}', "{pages}"));
    }
    for item in ddef.get("layout").and_then(|l| l.as_array()).into_iter().flatten() {
        let Some((kind, body, when)) = split_item(item) else { continue };
        if let Some(w) = when.and_then(|w| w.as_str()) {
            if !truth(w, &ctx) {
                continue;
            }
        }
        if body.is_object() && !shown(&body, &ctx) {
            continue;
        }
        let mut bottom = false;
        let block = match kind {
            "page_break" => Block::PageBreak,
            "spacer" => Block::Spacer(length(body.get("height").unwrap_or(&body)).unwrap_or(0.0)),
            "text" => match &body {
                Value::Object(o) => Block::Text {
                    lines: text_lines(o.get("text"), &ctx),
                    size: o.get("size").and_then(|s| s.as_f64()).map(|s| s as f32),
                    align: align_of(o.get("align"), Align::Left),
                    color: o.get("color").and_then(|c| c.as_str()).and_then(color),
                },
                other => Block::Text { lines: text_lines(Some(other), &ctx), size: None, align: Align::Left, color: None },
            },
            "header" => Block::Header {
                logo: match body.get("logo") {
                    Some(Value::String(l)) => Some(asset(l)?),
                    Some(l @ Value::Object(_)) => picture(l)?,
                    _ => None,
                },
                title: one(body.get("title").map(|t| t.get("text").unwrap_or(t))),
                bold: body.pointer("/title/bold").and_then(Value::as_bool).unwrap_or(true),
                lines: text_lines(body.get("text"), &ctx),
                rule: body.get("rule").and_then(|r| r.as_bool()).unwrap_or(false),
            },
            "box" => {
                bottom = body.get("at").and_then(|a| a.as_str()) == Some("bottom");
                Block::Boxes(vec![box_of(&body, &ctx, &one)])
            }
            "boxes" => Block::Boxes(body.as_array().into_iter().flatten().filter(|b| shown(b, &ctx)).map(|b| box_of(b, &ctx, &one)).collect()),
            "terms" => Block::Terms {
                title: body.get("title").map(|t| one(Some(t))).filter(|t| !t.is_empty()),
                rows: body
                    .get("rows")
                    .and_then(|r| r.as_array())
                    .into_iter()
                    .flatten()
                    .filter(|r| shown(r, &ctx))
                    .filter_map(|r| {
                        let v = text_lines(r.get("value"), &ctx);
                        (!v.is_empty()).then(|| (one(r.get("label")), v))
                    })
                    .collect(),
            },
            "image" => {
                match picture(&body)? {
                    Some(img) => Block::Image { img, width: body.get("width").and_then(length), height: body.get("height").and_then(length), align: align_of(body.get("align"), Align::Left) },
                    None => continue,
                }
            }
            "barcode" => {
                let def = if body.is_string() { json!({ "value": body }) } else { body.clone() };
                let value = one(def.get("value"));
                if value.is_empty() {
                    continue;
                }
                let kind = def.get("kind").and_then(Value::as_str).unwrap_or("code128");
                match crate::barcode::encode(kind, &value) {
                    Ok(code) => {
                        crate::pdf::charge_barcode(&mut barcode_budget, &code)?;
                        let (width, height) = barcode_size(&code, def.get("width").and_then(length), def.get("height").and_then(length));
                        let text = def.get("text").and_then(Value::as_bool).unwrap_or(kind != "qr").then_some(value);
                        Block::Barcode { code, width, height, align: align_of(def.get("align"), Align::Left), text }
                    }
                    // the value itself, so the document still says what it is
                    Err(e) => Block::Text { lines: vec![vec![Run { text: format!("{} ({} cannot be drawn: {})", value, kind, e), bold: false }]], size: None, align: Align::Left, color: None },
                }
            }
            "table" => {
                let cols: Vec<&Value> = body.get("columns").and_then(|c| c.as_array()).into_iter().flatten().filter(|c| shown(c, &ctx)).collect();
                let columns: Vec<Column> = cols
                    .iter()
                    .map(|c| {
                        let numeric = c.get("money").and_then(|m| m.as_bool()).unwrap_or(false);
                        let coded = c.get("barcode").is_some();
                        let align = align_of(c.get("align"), if numeric { Align::Right } else if coded { Align::Center } else { Align::Left });
                        let w = c.get("width").and_then(width).unwrap_or(if numeric || align == Align::Right { Width::Auto } else { Width::Share(1.0) });
                        let title = c.get("title").and_then(Value::as_str).and_then(|s| fill_lines(s, &ctx))
                            .map(|lines| lines.iter().map(plain).collect::<Vec<_>>().join("\n")).unwrap_or_default();
                        let barcode = c.get("barcode").and_then(Value::as_str).map(str::to_string);
                        let w = if coded && c.get("width").is_none() { Width::Share(1.0) } else { w };
                        Column { title, width: w, align, barcode }
                    })
                    .collect();
                let mut rows = vec![];
                let mut sums = vec![0.0f64; cols.len()];
                let line_doc = |first| {
                    let mut fields = doc.as_object().cloned().unwrap_or_default();
                    fields.insert("first_line".into(), Value::Bool(first));
                    Value::Object(fields)
                };
                let first_doc = line_doc(true);
                let later_doc = line_doc(false);
                for (index, l) in lines.iter().enumerate() {
                    let rc = Ctx { line: Some(l), doc: if index == 0 { &first_doc } else { &later_doc }, ..ctx };
                    let mut row = vec![];
                    for (i, c) in cols.iter().enumerate() {
                        let money = c.get("money").and_then(|m| m.as_bool()).unwrap_or(false);
                        let mut cell = Cell::default();
                        if let Some(v) = c.get("value").and_then(|v| v.as_str()) {
                            let val = l.get(v).cloned().unwrap_or(Value::Null);
                            sums[i] += val.as_f64().unwrap_or(0.0);
                            let t = show(&val, money.then_some("money"));
                            if !t.is_empty() {
                                cell.lines.push(vec![Run { text: t, bold: false }]);
                            }
                        } else {
                            cell.lines = text_lines(c.get("text"), &rc);
                        }
                        if let Some(b) = c.get("bullets").and_then(|b| b.as_str()) {
                            cell.bullets = bullet_lines(l.get(b).unwrap_or(&null));
                        }
                        if let Some(kind) = c.get("barcode").and_then(Value::as_str) {
                            let value = cell.lines.iter().map(plain).collect::<Vec<_>>().join(" ");
                            cell.code = crate::barcode::encode(kind, value.trim()).ok();
                            if let Some(code) = &cell.code {
                                crate::pdf::charge_barcode(&mut barcode_budget, code)?;
                            }
                            if kind == "qr" && cell.code.is_some() {
                                cell.lines.clear();
                            }
                        }
                        row.push(cell);
                    }
                    rows.push(row);
                }
                if !columns.is_empty() {
                    for note in body.get("notes").and_then(Value::as_array).into_iter().flatten().filter(|n| shown(n, &ctx)) {
                        let mut text = text_lines(note.get("text"), &ctx);
                        text.retain(|line| !plain(line).trim().is_empty());
                        let bullets = note.get("bullets").and_then(Value::as_str)
                            .map(|field| bullet_lines(&ctx.get(field))).unwrap_or_default();
                        if !text.is_empty() || !bullets.is_empty() {
                            let mut row = vec![Cell::default(); columns.len()];
                            row[0] = Cell { lines: text, bullets, code: None };
                            rows.push(row);
                        }
                    }
                }
                let defs: Vec<Value> = match body.get("total") {
                    Some(Value::Array(a)) => a.clone(),
                    Some(t @ Value::Object(_)) => vec![t.clone()],
                    _ => vec![],
                };
                let mut totals = vec![];
                for t in &defs {
                    let sums_def = t.get("sums").and_then(|s| s.as_object()).cloned().unwrap_or_default();
                    let money_of = |c: &Value| c.get("money").and_then(|m| m.as_bool()).unwrap_or(false);
                    let bold = t.get("bold").and_then(Value::as_bool).unwrap_or(true);
                    match t.get("group").and_then(|g| g.as_str()) {
                        None => {
                            if !shown(t, &ctx) {
                                continue;
                            }
                            let cells = cols
                                .iter()
                                .enumerate()
                                .map(|(i, c)| {
                                    let key = c.get("value").and_then(|v| v.as_str())?;
                                    let src = sums_def.get(key)?.as_str()?;
                                    let v = if src == "sum" { json!(sums[i]) } else { record.get(src).cloned().unwrap_or(Value::Null) };
                                    Some(show(&v, money_of(c).then_some("money")))
                                })
                                .collect();
                            totals.push(TotalRow { label: one(t.get("label")), cells, bold });
                        }
                        Some(g) => {
                            // one row per value of `g`, in the order the lines first show it;
                            // lines with no value in `g` are in no group
                            let mut groups: Vec<(String, Value, Vec<f64>)> = vec![];
                            for l in &lines {
                                let raw = l.get(g).cloned().unwrap_or(Value::Null);
                                let key = show(&raw, None);
                                if key.trim().is_empty() {
                                    continue;
                                }
                                let at = match groups.iter().position(|x| x.0 == key) {
                                    Some(i) => i,
                                    None => {
                                        groups.push((key, raw, vec![0.0; cols.len()]));
                                        groups.len() - 1
                                    }
                                };
                                for (i, c) in cols.iter().enumerate() {
                                    if let Some(v) = c.get("value").and_then(|v| v.as_str()) {
                                        groups[at].2[i] += l.get(v).and_then(|x| x.as_f64()).unwrap_or(0.0);
                                    }
                                }
                            }
                            for (_, raw, gsums) in groups {
                                // the label and `when` see the record, with the group's value under `g`
                                let mut seen = record.clone();
                                if let Value::Object(o) = &mut seen {
                                    o.insert(g.to_string(), raw);
                                }
                                let gctx = Ctx { record: &seen, doc, line: None };
                                if !shown(t, &gctx) {
                                    continue;
                                }
                                let label = t.get("label").and_then(|v| v.as_str()).and_then(|s| fill(s, &gctx)).map(|ls| ls.iter().map(plain).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                                let cells = cols
                                    .iter()
                                    .enumerate()
                                    .map(|(i, c)| {
                                        let key = c.get("value").and_then(|v| v.as_str())?;
                                        sums_def.get(key)?;
                                        Some(show(&json!(gsums[i]), money_of(c).then_some("money")))
                                    })
                                    .collect();
                                totals.push(TotalRow { label, cells, bold });
                            }
                        }
                    }
                }
                Block::Table { columns, rows, totals }
            }
            _ => continue,
        };
        if bottom {
            out.bottom.push(block);
        } else {
            out.blocks.push(block);
        }
    }
    Ok(out)
}

fn box_of(b: &Value, ctx: &Ctx, one: &dyn Fn(Option<&Value>) -> String) -> BoxDef {
    let mut sections = vec![Section { title: b.get("title").map(|t| one(Some(t))), lines: text_lines(b.get("text"), ctx) }];
    if let Some(t) = b.get("then") {
        sections.push(Section { title: t.get("title").map(|x| one(Some(x))), lines: text_lines(t.get("text"), ctx) });
    }
    BoxDef {
        share: b.get("width").and_then(|w| w.as_f64()).unwrap_or(1.0) as f32,
        sections,
        note: text_lines(b.get("note"), ctx),
        align: align_of(b.get("align"), Align::Left),
        joined: b.get("joined").and_then(|j| j.as_bool()).unwrap_or(false),
        panel: b.get("panel").and_then(|p| p.as_bool()).unwrap_or(false),
    }
}

// ---- HTML

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

fn line_html(l: &Line) -> String {
    l.iter().map(|r| if r.bold { format!("<b>{}</b>", esc(&r.text)) } else { esc(&r.text) }).collect()
}

fn lines_html(ls: &[Line]) -> String {
    ls.iter().map(line_html).collect::<Vec<_>>().join("<br>\n")
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn img_html(img: &Img, style: &str, alt: &str) -> String {
    format!("<img src=\"{}\" alt=\"{}\" style=\"{}\">", crate::assets::data_url(&img.mime, &img.bytes), esc(alt), style)
}

/// One character inside a CSS string: as it is, or as a hex escape (`\22 `)
/// for every control character (`\r` and `\f` end a string as `\n` does),
/// quote, backslash, and anything that means something to CSS or HTML
/// around it. A NUL becomes U+FFFD.
fn css_char(c: char, out: &mut String) {
    let c = if c == '\0' { '\u{fffd}' } else { c };
    if c.is_control() || matches!(c, '"' | '\'' | '\\' | '<' | '>' | '&' | '{' | '}' | ';' | '\u{2028}' | '\u{2029}') {
        out.push_str(&format!("\\{:X} ", c as u32));
    } else {
        out.push(c);
    }
}

/// A CSS string for the footer: `"Page " counter(page) " of " counter(pages)`.
fn footer_css(f: &str) -> String {
    let q = |s: &str| {
        let mut o = String::from("\"");
        s.chars().for_each(|c| css_char(c, &mut o));
        o.push('"');
        o
    };
    let mut parts = vec![];
    let mut rest = f;
    while !rest.is_empty() {
        let next = [("{pages}", "counter(pages)"), ("{page}", "counter(page)")].iter().filter_map(|(k, v)| rest.find(k).map(|i| (i, *k, *v))).min_by_key(|x| x.0);
        match next {
            Some((i, k, v)) => {
                if i > 0 {
                    parts.push(q(&rest[..i]));
                }
                parts.push(v.to_string());
                rest = &rest[i + k.len()..];
            }
            None => {
                parts.push(q(rest));
                rest = "";
            }
        }
    }
    parts.join(" ")
}

fn pt(x: f32) -> String {
    format!("{:.1}pt", x)
}

/// The document as an HTML page: what the viewer shows and a browser prints.
pub fn html(d: &Doc) -> String {
    let c = hex(d.color);
    let (w, h) = d.page;
    let size = if h > 0.0 { format!("{} {}", pt(w), pt(h)) } else { format!("{} auto", pt(w)) };
    let footer = d.footer.as_deref().map(|f| format!(" @bottom-right {{ content: {}; font: 8pt Arial, Helvetica, sans-serif; color: #555; }}", footer_css(f))).unwrap_or_default();
    let mut o = String::new();
    o.push_str("<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>");
    o.push_str(&esc(&d.title));
    o.push_str("</title>\n<style>\n");
    o.push_str(&format!("@page {{ size: {}; margin: {} {} {} {};{} }}\n", size, pt(d.margin[0]), pt(d.margin[1]), pt(d.margin[2]), pt(d.margin[3]), footer));
    o.push_str(&format!(
        "body {{ font: {}/{} Arial, Helvetica, sans-serif; color: #222; margin: 0; }}\n\
.sheet {{ max-width: {}; margin: 0 auto; padding: 8mm 0; }}\n\
.blk {{ margin: 0 0 {gap}; }}\n\
.top {{ display: flex; justify-content: space-between; align-items: center; gap: 8mm; }}\n\
.top img {{ max-height: 22mm; max-width: 60mm; }}\n\
.top h1 {{ font-size: 22pt; letter-spacing: 3px; margin: 0 0 2mm; color: {c}; text-align: right; }}\n\
.top .who {{ text-align: right; font-size: 8.5pt; }}\n\
.boxes {{ display: flex; gap: 5mm; }}\n\
.box {{ border: 1px solid {c}; }}\n\
.box h2 {{ background: {c}; color: #fff; font-size: 8pt; letter-spacing: 1px; margin: 0; padding: 1.5mm 2mm; }}\n\
.box div {{ padding: 2mm; }}\n\
table {{ width: 100%; border-collapse: collapse; }}\n\
thead {{ display: table-header-group; }}\n\
.lines th {{ background: {c}; color: #fff; font-size: 8pt; text-align: left; padding: 1.5mm 2mm; }}\n\
.lines td {{ border-bottom: 1px solid #ccc; padding: 2mm; vertical-align: top; }}\n\
.lines ul {{ margin: 1mm 0 0 4mm; padding: 0; }}\n\
tr {{ break-inside: avoid; page-break-inside: avoid; }}\n\
.r, .lines th.r {{ text-align: right; }} .c, .lines th.c {{ text-align: center; }} .fit {{ white-space: nowrap; width: 1%; }}\n\
.total td {{ font-weight: bold; border-top: 2px solid {c}; border-bottom: 0; }}\n\
.total.more td {{ border-top: 0; }}\n\
h3 {{ font-size: 9pt; letter-spacing: 1px; color: {c}; margin: 0 0 2mm; }}\n\
.terms td {{ border: 1px solid #ccc; padding: 1.5mm 2mm; vertical-align: top; }}\n\
.terms td:first-child {{ width: 32%; font-weight: bold; background: #f3f5f8; }}\n\
.code {{ display: inline-block; }}\n\
.code svg {{ display: block; }}\n\
.code-text {{ text-align: center; letter-spacing: 1px; margin-top: 1mm; }}\n\
.bottom {{ break-inside: avoid; }}\n\
.pb {{ break-after: page; page-break-after: always; }}\n\
@media print {{ .sheet {{ padding: 0; max-width: none; }} }}\n\
.top.rule {{ border-bottom: 1px solid #808080; padding-bottom: 2mm; }}\n\
.group {{ display: flex; }}\n\
.group .box + .box {{ border-left: 0; }}\n\
.panel {{ background: {shade}; border: 0; border-top: 1pt solid {c}; padding: 1mm 2mm; }}\n\
.panel h2, .box.panel h2 {{ background: none; color: {c}; padding: 2mm 2mm 0; }}\n",
        pt(d.size),
        d.leading,
        pt(w - d.margin[1] - d.margin[3]),
        gap = d.gap.map(pt).unwrap_or_else(|| "5mm".into()),
        shade = d.fill.map(hex).unwrap_or_else(|| "#f3f5f8".into()),
    ));
    if let Some(f) = d.fill {
        let f = hex(f);
        o.push_str(&format!(".box {{ border-color: #222; }}\n.box h2, .lines th {{ background: {f}; color: #222; letter-spacing: 0.5px; }}\n.box h2 {{ border-bottom: 1px solid #222; }}\n"));
    }
    if d.grid {
        o.push_str(".boxes { align-items: flex-start; }\n.box { border-color: #222; }\n.lines th, .lines td { border: 1px solid #222; }\n.lines th, .lines th.r { text-align: center; }\n.total td { border-top: 1px solid #222; }\n.total td.lab { text-align: right; }\n");
    }
    o.push_str("</style></head>\n<body><div class=\"sheet\">\n");
    for b in d.blocks.iter() {
        o.push_str(&block_html(b, d));
    }
    for b in d.bottom.iter() {
        o.push_str("<div class=\"bottom\">");
        o.push_str(&block_html(b, d));
        o.push_str("</div>");
    }
    o.push_str("</div></body></html>\n");
    o
}

/// A code in a table cell: a 1D code 0.25 mm a module and 9 mm tall, a QR code 16 mm.
pub fn cell_code_size(code: &Code) -> (f32, f32) {
    match code {
        Code::Bars(b) => (b.len() as f32 * 0.25 * MM, 9.0 * MM),
        Code::Matrix { .. } => (16.0 * MM, 16.0 * MM),
    }
}

fn align_class(a: Align) -> &'static str {
    match a {
        Align::Left => "",
        Align::Center => "c",
        Align::Right => "r",
    }
}

fn block_html(b: &Block, d: &Doc) -> String {
    match b {
        Block::PageBreak => "<div class=\"pb\"></div>\n".to_string(),
        Block::Spacer(h) => format!("<div style=\"height:{}\"></div>\n", pt(*h)),
        Block::Text { lines, size, align, color } => {
            let mut st = String::new();
            if let Some(s) = size {
                st.push_str(&format!("font-size:{};", pt(*s)));
            }
            if let Some(c) = color {
                st.push_str(&format!("color:{};", hex(*c)));
            }
            format!("<div class=\"blk {}\" style=\"{}\">{}</div>\n", align_class(*align), st, lines_html(lines))
        }
        Block::Header { logo, title, bold, lines, rule } => {
            let img = logo.as_ref().map(|l| img_html(l, "", &d.title)).unwrap_or_default();
            let heading = if title.is_empty() {
                String::new()
            } else {
                let style = if *bold { "" } else { " style=\"font-size:24pt;font-weight:normal;letter-spacing:normal;\"" };
                format!("<h1{}>{}</h1>", style, esc(title))
            };
            format!("<div class=\"blk top{}\"><div>{}</div><div class=\"who\">{}{}</div></div>\n", if *rule { " rule" } else { "" }, img, heading, lines_html(lines))
        }
        Block::Boxes(boxes) => {
            // a box and the boxes joined to it make one group, side by side with no gap
            let mut groups: Vec<Vec<&BoxDef>> = vec![];
            for bx in boxes {
                match groups.last_mut() {
                    Some(g) if bx.joined => g.push(bx),
                    _ => groups.push(vec![bx]),
                }
            }
            let mut o = String::from("<div class=\"blk boxes\">");
            for g in groups {
                let share: f32 = g.iter().map(|b| b.share).sum();
                let has_note = g.iter().any(|b| !b.note.is_empty());
                if has_note {
                    o.push_str(&format!("<div style=\"flex:{};min-width:0;\">", share));
                }
                o.push_str(&format!("<div class=\"group\" style=\"flex:{}\">", share));
                for bx in &g {
                    let mut st = format!("flex:{};", bx.share);
                    if bx.align != Align::Left {
                        st.push_str(&format!("text-align:{};", if bx.align == Align::Center { "center" } else { "right" }));
                    }
                    o.push_str(&format!("<div class=\"box{}\" style=\"{}\">", if bx.panel { " panel" } else { "" }, st));
                    for s in &bx.sections {
                        if let Some(t) = &s.title {
                            o.push_str(&format!("<h2>{}</h2>", esc(t)));
                        }
                        o.push_str(&format!("<div>{}</div>", lines_html(&s.lines)));
                    }
                    o.push_str("</div>");
                }
                o.push_str("</div>");
                if has_note {
                    for bx in g.iter().filter(|b| !b.note.is_empty()) {
                        o.push_str(&format!("<div class=\"box-note\" style=\"margin-top:1.5mm;overflow-wrap:anywhere;\">{}</div>", lines_html(&bx.note)));
                    }
                    o.push_str("</div>");
                }
            }
            o.push_str("</div>\n");
            o
        }
        Block::Terms { title, rows } => {
            let mut o = String::from("<div class=\"blk\">");
            if let Some(t) = title {
                o.push_str(&format!("<h3>{}</h3>", esc(t)));
            }
            o.push_str("<table class=\"terms\">");
            for (l, v) in rows {
                o.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", esc(l), lines_html(v)));
            }
            o.push_str("</table></div>\n");
            o
        }
        Block::Image { img, width, height, align } => {
            let mut st = String::from("max-width:100%;");
            if let Some(w) = width {
                st.push_str(&format!("width:{};", pt(*w)));
            }
            if let Some(h) = height {
                st.push_str(&format!("height:{};", pt(*h)));
            }
            format!("<div class=\"blk {}\">{}</div>\n", align_class(*align), img_html(img, &st, &img.name))
        }
        Block::Barcode { code, width, height, align, text } => {
            let caption = text.as_ref().map(|t| format!("<div class=\"code-text\" style=\"width:{}\">{}</div>", pt(*width), esc(t))).unwrap_or_default();
            format!("<div class=\"blk {}\"><div class=\"code\">{}{}</div></div>\n", align_class(*align), crate::barcode::svg(code, *width, *height), caption)
        }
        Block::Table { columns, rows, totals } => {
            let cls = |c: &Column| {
                let mut v = vec![align_class(c.align)];
                if c.width == Width::Auto {
                    v.push("fit");
                }
                v.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ")
            };
            let style = |c: &Column| match c.width {
                Width::Percent(p) => format!(" style=\"width:{:.1}%\"", p * 100.0),
                Width::Fixed(f) => format!(" style=\"width:{}\"", pt(f)),
                _ => String::new(),
            };
            let mut o = String::from("<div class=\"blk\"><table class=\"lines\"><thead><tr>");
            for c in columns {
                o.push_str(&format!("<th class=\"{}\"{}>{}</th>", cls(c), style(c), esc(&c.title).replace('\n', "<br>")));
            }
            o.push_str("</tr></thead><tbody>\n");
            for r in rows {
                o.push_str("<tr>");
                for (c, cell) in columns.iter().zip(r) {
                    o.push_str(&format!("<td class=\"{}\">", cls(c)));
                    if let Some(code) = &cell.code {
                        let (w, h) = cell_code_size(code);
                        o.push_str(&format!("<div><div class=\"code\">{}</div></div>", crate::barcode::svg(code, w, h)));
                    }
                    o.push_str(&lines_html(&cell.lines));
                    if !cell.bullets.is_empty() {
                        o.push_str("<ul>");
                        for b in &cell.bullets {
                            o.push_str(&format!("<li>{}</li>", esc(b)));
                        }
                        o.push_str("</ul>");
                    }
                    o.push_str("</td>");
                }
                o.push_str("</tr>\n");
            }
            for (n, TotalRow { label, cells, bold }) in totals.iter().enumerate() {
                let first = cells.iter().position(|c| c.is_some()).unwrap_or(cells.len());
                let class = if n == 0 { "total" } else { "total more" };
                let weight = if *bold { "" } else { " style=\"font-weight:normal;\"" };
                o.push_str(&format!("<tr class=\"{}\">", class));
                if d.grid && first >= 2 {
                    // the label beside its sums, the first column left empty
                    o.push_str(&format!("<td></td><td class=\"lab\" colspan=\"{}\"{}>{}</td>", first - 1, weight, esc(label)));
                } else if first > 0 {
                    o.push_str(&format!("<td colspan=\"{}\"{}>{}</td>", first, weight, esc(label)));
                }
                for (c, v) in columns.iter().zip(cells).skip(first) {
                    o.push_str(&format!("<td class=\"{}\"{}>{}</td>", cls(c), weight, esc(v.as_deref().unwrap_or(""))));
                }
                o.push_str("</tr>\n");
            }
            o.push_str("</tbody></table></div>\n");
            o
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_fill(s: &str, rec: Value) -> Option<Vec<String>> {
        let doc = json!({"final": false});
        fill(s, &Ctx { record: &rec, doc: &doc, line: None }).map(|ls| ls.iter().map(plain).collect())
    }

    #[test]
    fn placeholders_formats_and_empty_lines() {
        let rec = json!({"n": "Q-1", "a": "x\ny", "amt": 1234.5, "d": "2026-11-30", "e": null, "q": 2});
        assert_eq!(ctx_fill("No. {n}", rec.clone()), Some(vec!["No. Q-1".into()]));
        assert_eq!(ctx_fill("{a}", rec.clone()), Some(vec!["x".into(), "y".into()]));
        assert_eq!(ctx_fill("{amt|money} / {q}", rec.clone()), Some(vec!["1,234.50 / 2".into()]));
        assert_eq!(ctx_fill("{d|DD/MM/YYYY}", rec.clone()), Some(vec!["30/11/2026".into()]));
        assert_eq!(ctx_fill("Attn: {e}", rec.clone()), None);
        assert_eq!(ctx_fill("{e|or:DRAFT}", rec.clone()), Some(vec!["DRAFT".into()]));
        assert_eq!(ctx_fill("plain {{braces}}", rec.clone()), Some(vec!["plain {braces}".into()]));
        let doc = json!({});
        let l = fill("**Bold {n}** rest", &Ctx { record: &rec, doc: &doc, line: None }).unwrap();
        assert_eq!(l[0], vec![Run { text: "Bold ".into(), bold: true }, Run { text: "Q-1".into(), bold: true }, Run { text: " rest".into(), bold: false }]);
        // a value is never markup
        let rec2 = json!({"n": "**not bold**"});
        let l = fill("{n}", &Ctx { record: &rec2, doc: &doc, line: None }).unwrap();
        assert_eq!(l[0], vec![Run { text: "**not bold**".into(), bold: false }]);
    }

    #[test]
    fn line_formats_pick_an_inclusive_range_from_multiline_text() {
        let rec = json!({"terms": "Payment\r\nPrices\r\nWarranty\r\nOrder confirmation\r\nTax\r\n"});
        assert_eq!(ctx_fill("{terms|lines:1-3}", rec.clone()), Some(vec!["Payment".into(), "Prices".into(), "Warranty".into()]));
        assert_eq!(ctx_fill("{terms|lines:4-}", rec.clone()), Some(vec!["Order confirmation".into(), "Tax".into()]));
        assert_eq!(ctx_fill("{terms|lines:2-2}", rec.clone()), Some(vec!["Prices".into()]));
        assert_eq!(ctx_fill("{terms|lines:6-}", rec), None);
        for format in ["lines:", "lines:0-3", "lines:3-2", "lines:-2", "lines:2-DD", "lines:+2-3"] {
            assert!(!format_ok(format), "{format}");
        }
    }

    #[test]
    fn before_and_from_split_text_at_a_line_and_labels_bolds_each_label() {
        let rec = json!({"terms": "Payment Terms: 30 days\r\nDelivery: 2 weeks\r\n  order confirmation: by PO\r\nTax: SST 8%\r\nCall at 10:30 or see https://x.test"});
        assert_eq!(ctx_fill("{terms|before:Order Confirmation}", rec.clone()), Some(vec!["Payment Terms: 30 days".into(), "Delivery: 2 weeks".into()]));
        assert_eq!(ctx_fill("{terms|from:Order Confirmation}", rec.clone()).unwrap().len(), 3);
        // no line matches: before keeps all, from keeps none (the line disappears)
        assert_eq!(ctx_fill("{terms|before:Warranty}", rec.clone()).unwrap().len(), 5);
        assert_eq!(ctx_fill("{terms|from:Warranty}", rec.clone()), None);
        let doc = json!({"final": false});
        let lines = fill("{terms|from:Order Confirmation|labels}", &Ctx { record: &rec, doc: &doc, line: None }).unwrap();
        let bold = |l: &Line| l.iter().filter(|r| r.bold).map(|r| r.text.clone()).collect::<Vec<_>>();
        assert_eq!(bold(&lines[0]), vec!["  order confirmation:".to_string()]);
        assert_eq!(plain(&lines[1]), "Tax: SST 8%");
        assert_eq!(bold(&lines[1]), vec!["Tax:".to_string()]);
        // a time or a link is not a label
        assert!(bold(&lines[2]).is_empty());
        let all = fill("{terms|labels}", &Ctx { record: &rec, doc: &doc, line: None }).unwrap();
        assert_eq!(all.len(), 5);
        assert_eq!(bold(&all[0]), vec!["Payment Terms:".to_string()]);
        for format in ["labels", "before:Order", "from:Order|labels", "lines:2-3|labels", "DD/MM/YYYY | labels"] {
            assert!(format_ok(format), "{format}");
        }
        for format in ["before:", "from: ", "before:|labels", "label", "lines:0-2|labels"] {
            assert!(!format_ok(format), "{format}");
        }
    }

    #[test]
    fn barcode_blocks_and_table_cells_share_the_render_budget() {
        let ddef = json!({"layout": [
            {"barcode": {"value": "sample", "kind": "code128"}},
            {"table": {"rows": "lines", "columns": [{"value": "sample", "barcode": "qr"}]}}
        ]});
        let data = json!({"lines": [{"sample": "label"}]});
        let rects = |kind, text| crate::barcode::rect_count(&crate::barcode::encode(kind, text).unwrap());
        let budget = rects("code128", "sample") + rects("qr", "label");
        let embeds = Embeds::default();
        let doc = resolve_with_barcode_budget(&ddef, &data, &embeds, false, budget).unwrap();
        assert_eq!(html(&doc).matches("<svg").count(), 2);
        assert!(crate::pdf::render(&doc).is_ok());
        let refused = resolve_with_barcode_budget(&ddef, &data, &embeds, false, budget - 1).err().unwrap();
        assert!(refused.contains("too large to draw") && refused.contains("drawing commands"), "{refused}");
    }

    #[test]
    fn lengths_colours_and_margins() {
        assert!((length(&json!("10mm")).unwrap() - 28.346).abs() < 0.01);
        assert_eq!(length(&json!("12pt")), Some(12.0));
        assert_eq!(length(&json!("1in")), Some(72.0));
        assert_eq!(length(&json!("ten")), None);
        assert_eq!(color("#1d3557"), Some([0x1d, 0x35, 0x57]));
        assert_eq!(color("#fff"), Some([255, 255, 255]));
        assert_eq!(color("red"), None);
        // not ASCII: refused, not a panic on a split letter
        assert_eq!(color("#aébcd"), None);
        assert_eq!(color("#ééé"), None);
        assert_eq!(color("#12345g"), None);
        assert_eq!(margins(&json!("1pt 2pt 3pt")), Some([1.0, 2.0, 3.0, 2.0]));
    }

    #[test]
    fn when_reads_the_record_and_doc() {
        let rec = json!({"tax_rate": 8, "about": "", "x": null});
        let doc = json!({"final": true});
        let c = Ctx { record: &rec, doc: &doc, line: None };
        assert!(truth("tax_rate > 0", &c));
        assert!(truth("doc.final", &c));
        assert!(!truth("about", &c));
        assert!(!truth("x > 0", &c), "an error hides the part");
    }

    #[test]
    fn html_escapes_and_footer_css() {
        assert_eq!(footer_css("Page {page} of {pages}"), "\"Page \" counter(page) \" of \" counter(pages)");
        assert_eq!(footer_css("a\"</style>"), "\"a\\22 \\3C /style\\3E \"");
        assert!(!footer_css("x</style>").contains("</style>"));
        // nothing a value holds ends the string: \r and \f end a line as \n does
        let f = footer_css("R1\r} } body{background:#ff0000} .x{\u{c}\0'\\\" {page}");
        assert_eq!(f, "\"R1\\D \\7D  \\7D  body\\7B background:#ff0000\\7D  .x\\7B \\C \u{fffd}\\27 \\5C \\22  \" counter(page)");
        assert!(!f.chars().any(|c| c.is_control()) && f.matches('"').count() == 2, "{}", f);
        let d = Doc { title: "<T>".into(), page: page_size("A4"), margin: [10.0; 4], footer: None, color: [0, 0, 0], fill: None, grid: false, leading: 1.4, gap: None, size: 9.0, font: None, blocks: vec![Block::Text { lines: vec![vec![Run { text: "<script>".into(), bold: true }]], size: None, align: Align::Left, color: None }], bottom: vec![], draft: false };
        let h = html(&d);
        assert!(h.contains("<b>&lt;script&gt;</b>") && h.contains("&lt;T&gt;") && !h.contains("<script>"));
    }
}
