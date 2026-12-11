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

/// Walk the original text once. Both document runs and stored text use the
/// same parser, escaping and display formats.
fn substitute<E>(s: &str, mut value: impl FnMut(&str) -> Result<Value, E>,
    mut write: impl FnMut(String, bool), mut blank: impl FnMut(&str, Option<&str>, &Value, &str)) -> Result<(), E> {
    for piece in pieces(s) {
        match piece {
            Piece::Lit(text) => write(text, false),
            Piece::Ph(name, format) => {
                let (fmt, labels) = format.as_deref().map(split_labels).unwrap_or((None, false));
                let v = value(&name)?;
                let text = show(&v, fmt);
                blank(&name, format.as_deref(), &v, &text);
                write(text, labels);
            }
        }
    }
    Ok(())
}

/// Stored text keeps its whitespace and markup. List every unresolved blank
/// so the caller can fix them together.
pub(crate) fn fill_text<E>(s: &str, value: impl FnMut(&str) -> Result<Value, E>) -> Result<Result<String, Vec<String>>, E> {
    let mut text = String::new();
    let mut missing = Vec::new();
    let mut seen = std::collections::HashSet::new();
    substitute(s, value, |part, _| text.push_str(&part), |name, fmt, value, formatted| {
        if fmt.is_some_and(|f| !format_ok(f)) || show(value, None).trim().is_empty() || formatted.trim().is_empty() {
            let blank = match fmt {
                Some(f) => format!("{{{name}|{f}}}"),
                None => format!("{{{name}}}"),
            };
            if seen.insert(blank.clone()) {
                missing.push(blank);
            }
        }
    })?;
    Ok(if missing.is_empty() { Ok(text) } else { Err(missing) })
}

fn fill_lines(s: &str, ctx: &Ctx) -> Option<Vec<Line>> {
    let (mut had, mut filled) = (false, false);
    let mut runs: Line = vec![];
    for (seg, bold) in segments(s) {
        let _: Result<(), std::convert::Infallible> = substitute(&seg, |name| Ok(ctx.get(name)), |text, labels| {
            if labels && !bold {
                runs.extend(label_runs(&text));
            } else if !text.is_empty() {
                runs.push(Run { text, bold });
            }
        }, |_, _, _, text| {
            had = true;
            filled |= !text.trim().is_empty();
        });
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
    truthy(keelson_expr::parse(src).and_then(|e| keelson_expr::eval(&e, &b)))
}

pub(crate) fn truthy(result: Result<Value, keelson_expr::ExprError>) -> bool {
    match result {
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
    resolved_lines(v, ctx).map(|(line, _)| line).collect()
}

fn resolved_lines<'a>(v: Option<&'a Value>, ctx: &'a Ctx) -> impl Iterator<Item = (Line, &'a Value)> + 'a {
    let items = v.map(|v| v.as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(v))).unwrap_or_default();
    items.iter().flat_map(|it| {
        let (s, ok) = match it {
            Value::String(s) => (s.as_str(), true),
            Value::Object(_) => (it.get("text").and_then(|t| t.as_str()).unwrap_or(""), shown(it, ctx)),
            _ => ("", false),
        };
        ok.then(|| fill(s, ctx)).flatten().into_iter().flatten().map(move |line| (line, it))
    })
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
        self.check_lines(errs, at, v, row, false);
    }

    fn check_lines(&self, errs: &mut Vec<String>, at: &str, v: &Value, row: bool, styled: bool) {
        let items: Vec<&Value> = match v {
            Value::Array(a) => a.iter().collect(),
            other => vec![other],
        };
        for (i, it) in items.iter().enumerate() {
            let at = if v.is_array() { format!("{}[{}]", at, i) } else { at.to_string() };
            match it {
                Value::String(_) => self.text(errs, &at, it, row, &[]),
                Value::Object(o) => {
                    keys(errs, &at, it, if styled { &["text", "when", "size", "color", "space_after"] } else { &["text", "when"] });
                    if styled {
                        check_size(errs, &at, it);
                        check_colors(errs, &at, it, &["color"]);
                        check_lengths(errs, &at, it, &["space_after"]);
                    }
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

    fn image_source(&self, errs: &mut Vec<String>, at: &str, def: &Value) {
        if def.get("asset").is_none() && def.get("field").is_none() {
            errs.push(format!("{at}: needs `asset` (a declared image), `field` (a file field), or both"));
        }
        if let Some(a) = def.get("asset") {
            self.asset(errs, &format!("{at}.asset"), a, "image");
        }
        if let Some(f) = def.get("field") {
            self.file_field(errs, &format!("{at}.field"), f);
        }
    }

    fn small_image(&self, errs: &mut Vec<String>, at: &str, def: &Value) {
        if def.is_string() {
            self.asset(errs, at, def, "image");
            return;
        }
        keys(errs, at, def, &["asset", "field", "height"]);
        self.image_source(errs, at, def);
        if def.get("height").is_some_and(|v| !length(v).is_some_and(|h| h.is_finite() && h > 0.0)) {
            errs.push(format!("{at}.height: must be a positive length such as 8mm"));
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
        self.check_align(errs, at, v, false);
    }

    fn check_align(&self, errs: &mut Vec<String>, at: &str, v: Option<&Value>, justify: bool) {
        if let Some(v) = v {
            if !matches!(v.as_str(), Some("left" | "center" | "right")) && !(justify && v.as_str() == Some("justify")) {
                let choices = if justify { "left, center, right or justify" } else { "left, center or right" };
                errs.push(format!("{at}: must be {choices}"));
            }
        }
    }
}

fn check_colors(errs: &mut Vec<String>, at: &str, def: &Value, keys: &[&str]) {
    for key in keys {
        if def.get(key).is_some_and(|v| v.as_str().and_then(color).is_none()) {
            errs.push(format!("{at}.{key}: must be a colour such as \"#1d3557\""));
        }
    }
}

fn check_lengths(errs: &mut Vec<String>, at: &str, def: &Value, keys: &[&str]) {
    for key in keys {
        if def.get(key).is_some_and(|v| !length(v).is_some_and(|h| h.is_finite() && h >= 0.0)) {
            errs.push(format!("{at}.{key}: must be a non-negative length such as 2mm"));
        }
    }
}

fn check_middle(errs: &mut Vec<String>, at: &str, def: &Value) {
    if def.get("valign").is_some_and(|v| v.as_str() != Some("middle")) {
        errs.push(format!("{at}.valign: must be middle"));
    }
}

fn check_band(errs: &mut Vec<String>, at: &str, def: &Value) {
    check_size(errs, at, def);
    check_bool(errs, at, def, "rule");
    check_colors(errs, at, def, &["color", "rule_color"]);
    check_lengths(errs, at, def, &["offset", "rule_gap"]);
}

fn check_size(errs: &mut Vec<String>, at: &str, def: &Value) {
    check_size_key(errs, at, def, "size");
}

fn check_size_key(errs: &mut Vec<String>, at: &str, def: &Value, key: &str) {
    if def.get(key).is_some_and(|v| !v.as_f64().is_some_and(|z| (5.0..=48.0).contains(&z))) {
        errs.push(format!("{at}.{key}: must be a font size in points from 5 to 48"));
    }
}

fn check_bool(errs: &mut Vec<String>, at: &str, def: &Value, key: &str) {
    if def.get(key).is_some_and(|v| !v.is_boolean()) {
        errs.push(format!("{at}.{key}: must be true or false"));
    }
}

fn check_money(errs: &mut Vec<String>, at: &str, def: &Value) {
    if def.get("money").is_some_and(|v| !v.is_boolean() && v.as_str() != Some("accounting")) {
        errs.push(format!("{at}.money: must be true, false or accounting"));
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
        keys(&mut errs, &format!("{}.page", at), p, &["size", "margin", "header", "footer"]);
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
        if let Some(h) = p.get("header") {
            let at = format!("{at}.page.header");
            if !h.is_object() {
                errs.push(format!("{at}: must be a map with logo, text, rule or skip_first"));
            }
            keys(&mut errs, &at, h, &["logo", "text", "rule", "skip_first", "size", "color", "bold_color", "rule_color", "rule_gap", "offset"]);
            if let Some(l) = h.get("logo") {
                s.small_image(&mut errs, &format!("{at}.logo"), l);
            }
            if let Some(t) = h.get("text") {
                s.texts(&mut errs, &format!("{at}.text"), t, false);
            }
            check_band(&mut errs, &at, h);
            check_colors(&mut errs, &at, h, &["bold_color"]);
            check_bool(&mut errs, &at, h, "skip_first");
        }
        if let Some(f) = p.get("footer") {
            let at = format!("{at}.page.footer");
            let text = if f.is_object() {
                keys(&mut errs, &at, f, &["text", "align", "rule", "size", "color", "rule_color", "rule_gap", "offset"]);
                s.align(&mut errs, &format!("{at}.align"), f.get("align"));
                check_band(&mut errs, &at, f);
                f.get("text")
            } else {
                Some(f)
            };
            if let Some(t) = text {
                let at = if f.is_object() { format!("{at}.text") } else { at };
                s.text(&mut errs, &at, t, false, &["page", "pages"]);
            } else if f.get("rule").and_then(Value::as_bool) != Some(true) {
                errs.push(format!("{at}: needs `text` or `rule: true`"));
            }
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
                keys(errs, at, body, &["text", "size", "align", "color", "when", "list", "italic", "keep_with_next", "keep_with_previous", "numbered", "space_above", "space_below", "rule_color", "rule_gap", "bullet_indent", "bullet_offset", "bullet_gap", "keep_items"]);
                match o.get("text") {
                    Some(t) => s.texts(errs, &format!("{}.text", at), t, false),
                    None => errs.push(format!("{}: needs `text`", at)),
                }
                check_size(errs, at, body);
                check_colors(errs, at, body, &["color", "rule_color"]);
                check_lengths(errs, at, body, &["space_above", "space_below", "rule_gap", "bullet_indent", "bullet_offset", "bullet_gap"]);
                check_bool(errs, at, body, "italic");
                check_bool(errs, at, body, "keep_with_next");
                check_bool(errs, at, body, "keep_with_previous");
                check_bool(errs, at, body, "keep_items");
                check_bool(errs, at, body, "numbered");
                if o.get("list").is_some_and(|v| v.as_str() != Some("bullet")) {
                    errs.push(format!("{at}.list: must be bullet"));
                }
                s.check_align(errs, &format!("{}.align", at), o.get("align"), true);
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
                    keys(errs, &at, t, &["text", "bold", "size", "letter_spacing"]);
                    match t.get("text") {
                        Some(text) => s.text(errs, &format!("{}.text", at), text, false, &[]),
                        None => errs.push(format!("{}: needs `text`", at)),
                    }
                    check_bold(errs, &at, t);
                    check_size(errs, &at, t);
                    check_lengths(errs, &at, t, &["letter_spacing"]);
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
            keys(errs, at, body, &["title", "rows", "when", "label_fill", "label_color", "padding_x", "padding_y", "valign"]);
            check_colors(errs, at, body, &["label_fill", "label_color"]);
            check_lengths(errs, at, body, &["padding_x", "padding_y"]);
            check_middle(errs, at, body);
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
            keys(errs, at, body, &["rows", "where", "columns", "notes", "total", "when", "grid_color", "padding_x", "padding_y", "header_align", "header_size", "header", "valign", "keep_together"]);
            check_colors(errs, at, body, &["grid_color"]);
            check_bool(errs, at, body, "header");
            check_bool(errs, at, body, "keep_together");
            check_size_key(errs, at, body, "header_size");
            check_middle(errs, at, body);
            s.align(errs, &format!("{at}.header_align"), body.get("header_align"));
            check_lengths(errs, at, body, &["padding_x", "padding_y"]);
            let inline = body.get("rows").and_then(Value::as_array);
            let line_rows = body.get("rows").and_then(Value::as_str) == Some("lines");
            if !line_rows && inline.is_none() {
                errs.push(format!("{at}.rows: must be `lines` or a list of rows, each a list of cells"));
            }
            if line_rows && ddef.get("lines").is_none() {
                errs.push(format!("{}: lists `lines`, but the document has no `lines` (add lines: {{ entity, via, sort }})", at));
            }
            if inline.is_some() && body.get("where").is_some() {
                errs.push(format!("{at}.where: requires `rows: lines`"));
            } else if let Some(filter) = body.get("where") {
                let at = format!("{}.where", at);
                match filter.as_str().map(keelson_expr::parse) {
                    None => errs.push(format!("{}: must be an expression over the line fields", at)),
                    Some(Err(e)) => errs.push(format!("{}: {}", at, e.0)),
                    Some(Ok(expr)) => {
                        if !keelson_expr::finds(&expr).is_empty() {
                            errs.push(format!("{}: record lookups are not allowed; name a computed line field", at));
                        }
                        for path in keelson_expr::paths(&expr) {
                            if path.len() != 1 {
                                errs.push(format!("{}: `{}` must be a line field; use a computed line field for lookups", at, path.join(".")));
                            } else if s.line_ent.is_some() {
                                s.name(errs, &at, &path[0], true);
                            }
                        }
                    }
                }
            }
            let Some(cols) = body.get("columns").and_then(|c| c.as_array()).filter(|c| !c.is_empty()) else {
                errs.push(format!("{}.columns: must be a list of columns, e.g. [{{ title: QTY, value: quantity, align: right }}]", at));
                return;
            };
            let mut values = vec![];
            if let Some(rows) = inline {
                for (i, row) in rows.iter().enumerate() {
                    let at = format!("{at}.rows[{i}]");
                    let Some(cells) = row.as_array().filter(|cells| cells.len() == cols.len()) else {
                        errs.push(format!("{at}: must be a list of {} cells, one for each column", cols.len()));
                        continue;
                    };
                    for (j, cell) in cells.iter().enumerate() {
                        let at = format!("{at}[{j}]");
                        if let Some(v) = cell.get("value") {
                            keys(errs, &at, cell, &["value", "money"]);
                            s.name(errs, &format!("{at}.value"), v.as_str().unwrap_or(""), false);
                            check_money(errs, &at, cell);
                        } else {
                            s.check_lines(errs, &at, cell, false, true);
                        }
                    }
                }
            }
            for (i, c) in cols.iter().enumerate() {
                let at = format!("{}.columns[{}]", at, i);
                if inline.is_some() && !c.is_object() {
                    errs.push(format!("{at}: must be a map of column options"));
                }
                let mut allowed = vec!["title", "width", "align", "when", "fill", "alternate_fill", "color", "valign", "header_align"];
                if inline.is_none() {
                    allowed.extend(["value", "text", "bullets", "money", "barcode"]);
                }
                keys(errs, &at, c, &allowed);
                check_colors(errs, &at, c, &["fill", "alternate_fill", "color"]);
                check_middle(errs, &at, c);
                s.align(errs, &format!("{at}.header_align"), c.get("header_align"));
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
                    (None, Some(t)) => s.check_lines(errs, &format!("{}.text", at), t, true, true),
                    (None, None) if inline.is_some() => {},
                    _ => errs.push(format!("{}: needs either `value` (a field of the line) or `text` (lines with {{field}} placeholders)", at)),
                }
                if let Some(b) = c.get("bullets") {
                    s.name(errs, &format!("{}.bullets", at), b.as_str().unwrap_or(""), true);
                }
                check_money(errs, &at, c);
                if c.get("money").and_then(Value::as_str) == Some("accounting") && c.get("value").is_none() {
                    errs.push(format!("{at}.money: accounting requires a `value` field"));
                }
                if let Some(w) = c.get("width") {
                    if width(w).is_none() {
                        errs.push(format!("{}.width: must be a share such as 2 (relative to the other columns), a percentage such as \"30%\", or a length such as 25mm", at));
                    }
                }
                s.check_align(errs, &format!("{}.align", at), c.get("align"), true);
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
                Some(_) if inline.is_some() => errs.push(format!("{at}.total: requires `rows: lines`")),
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
    keys(errs, at, t, &["label", "sums", "group", "bold", "when", "placement", "fill", "color", "money", "size", "prefix", "keep_with_previous"]);
    check_bold(errs, at, t);
    check_colors(errs, at, t, &["fill", "color"]);
    check_money(errs, at, t);
    check_size(errs, at, t);
    check_bool(errs, at, t, "keep_with_previous");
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
    if let Some(p) = t.get("placement") {
        if p.as_str() != Some("after_group") {
            errs.push(format!("{at}.placement: must be after_group"));
        } else if group.is_none() {
            errs.push(format!("{at}.placement: after_group requires `group`"));
        }
    }
    let extra: Vec<&str> = group.into_iter().collect();
    if let Some(l) = t.get("label") {
        s.text(errs, &format!("{}.label", at), l, false, &extra);
    }
    if let Some(p) = t.get("prefix") {
        s.text(errs, &format!("{at}.prefix"), p, false, &extra);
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
    let mut allowed = vec!["title", "text", "align", "note", "when", "fill", "color", "image", "entries", "border", "padding"];
    allowed.extend(if single { &["at", "panel"][..] } else { &["width", "then", "joined"][..] });
    if !b.is_object() {
        errs.push(format!("{}: must be a map such as {{ title: ADDRESS, text: [...] }}", at));
        return;
    }
    keys(errs, at, b, &allowed);
    check_colors(errs, at, b, &["fill", "color"]);
    check_bool(errs, at, b, "border");
    check_lengths(errs, at, b, &["padding"]);
    if let Some(entries) = b.get("entries") {
        let at = format!("{at}.entries");
        if let Some(entries) = entries.as_array() {
            for (i, entry) in entries.iter().enumerate() {
                let at = format!("{at}[{i}]");
                keys(errs, &at, entry, &["text", "image", "min_height", "space_above", "rule_above", "rule_width", "rule_gap", "align_bottom", "size", "color", "when"]);
                if let Some(t) = entry.get("text") {
                    s.texts(errs, &format!("{at}.text"), t, false);
                }
                if let Some(image) = entry.get("image") {
                    s.small_image(errs, &format!("{at}.image"), image);
                }
                if !entry.is_object() {
                    errs.push(format!("{at}: must be a map"));
                }
                check_lengths(errs, &at, entry, &["min_height", "space_above", "rule_width", "rule_gap"]);
                check_bool(errs, &at, entry, "align_bottom");
                check_colors(errs, &at, entry, &["color", "rule_above"]);
                check_size(errs, &at, entry);
                s.when(errs, &at, entry, false);
            }
        } else {
            errs.push(format!("{at}: must be a list of entries"));
        }
        if ["title", "text", "then", "image"].iter().any(|key| b.get(key).is_some()) {
            errs.push(format!("{at}: use title, text, then and image inside the existing box format, or use entries"));
        }
    }
    if let Some(image) = b.get("image") {
        s.small_image(errs, &format!("{at}.image"), image);
    }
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
    if let Some(n) = ddef.pointer("/style/font").and_then(Value::as_str) {
        out.push(n.into());
    }
    visit_images(ddef, |v| add_name(&mut out, v.get("asset").unwrap_or(v)));
    out
}

fn add_name(out: &mut Vec<String>, value: &Value) {
    if let Some(name) = value.as_str().filter(|n| !out.iter().any(|o| o == n)) {
        out.push(name.into());
    }
}

fn visit_images(ddef: &Value, mut visit: impl FnMut(&Value)) {
    if let Some(logo) = ddef.pointer("/page/header/logo") {
        visit(logo);
    }
    let box_images = |b: &Value, visit: &mut dyn FnMut(&Value)| {
        b.get("image").into_iter().for_each(&mut *visit);
        b.get("entries").and_then(Value::as_array).into_iter().flatten()
            .filter_map(|entry| entry.get("image")).for_each(visit);
    };
    for item in ddef.get("layout").and_then(Value::as_array).into_iter().flatten() {
        let Some((kind, body, _)) = split_item(item) else { continue };
        match kind {
            "header" => body.get("logo").into_iter().for_each(&mut visit),
            "image" => visit(&body),
            "box" => box_images(&body, &mut visit),
            "boxes" => body.as_array().into_iter().flatten().for_each(|b| box_images(b, &mut visit)),
            _ => {}
        }
    }
}

/// The file fields the layout shows images from, each once.
pub fn image_fields(ddef: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    visit_images(ddef, |v| {
        if let Some(field) = v.get("field") {
            add_name(&mut out, field);
        }
    });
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
    Justify,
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
        Some("justify") => Align::Justify,
        _ => default,
    }
}

/// An image to draw: its bytes as stored (PNG, JPEG or WebP).
#[derive(Debug, Clone)]
pub struct Img {
    pub name: String,
    pub mime: String,
    pub bytes: Arc<Vec<u8>>,
    pub placeholder: Option<String>,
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
    pub fill: Option<[u8; 3]>,
    pub color: Option<[u8; 3]>,
    pub image: Option<SmallImage>,
    pub appearance: BoxAppearance,
}

#[derive(Debug, Clone, Default)]
pub struct BoxAppearance {
    pub borderless: bool,
    pub padding: Option<f32>,
    pub entries: Option<Vec<BoxEntry>>,
}

#[derive(Debug, Clone)]
pub struct BoxEntry {
    pub lines: Vec<Line>,
    pub image: Option<SmallImage>,
    pub min_height: f32,
    pub space_above: f32,
    pub rule_above: Option<[u8; 3]>,
    pub rule_width: Option<f32>,
    pub rule_gap: f32,
    pub align_bottom: bool,
    pub size: Option<f32>,
    pub color: Option<[u8; 3]>,
}

#[derive(Debug, Clone)]
pub struct SmallImage {
    pub img: Img,
    pub height: f32,
}

#[derive(Debug, Clone)]
pub struct PageHeader {
    pub logo: Option<SmallImage>,
    pub lines: Vec<Line>,
    pub rule: bool,
    pub skip_first: bool,
    pub style: BandStyle,
    pub bold_color: Option<[u8; 3]>,
}

#[derive(Debug, Clone)]
pub struct PageFooter {
    pub text: String,
    pub align: Align,
    pub rule: bool,
    pub style: BandStyle,
}

#[derive(Debug, Clone, Default)]
pub struct BandStyle {
    pub size: Option<f32>,
    pub color: Option<[u8; 3]>,
    pub rule_color: Option<[u8; 3]>,
    pub rule_gap: Option<f32>,
    pub offset: Option<f32>,
}

impl BandStyle {
    fn from_def(def: &Value) -> Self {
        Self {
            size: size_at(def, "size"),
            color: color_at(def, "color"),
            rule_color: color_at(def, "rule_color"),
            rule_gap: def.get("rule_gap").and_then(length),
            offset: def.get("offset").and_then(length),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Column {
    pub title: String,
    pub width: Width,
    pub align: Align,
    /// Each cell's value drawn as this kind of code, above the value.
    pub barcode: Option<String>,
    pub fill: Option<[u8; 3]>,
    pub alternate_fill: Option<[u8; 3]>,
    pub color: Option<[u8; 3]>,
    pub middle: bool,
    pub header_align: Option<Align>,
}

impl Column {
    pub fn row_fill(&self, index: usize) -> Option<[u8; 3]> {
        if index % 2 == 1 { self.alternate_fill.or(self.fill) } else { self.fill }
    }
}

#[derive(Debug, Clone)]
pub struct CellLine {
    pub line: Line,
    pub size: Option<f32>,
    pub color: Option<[u8; 3]>,
    pub space_after: Option<f32>,
}

impl From<Line> for CellLine {
    fn from(line: Line) -> Self {
        Self { line, size: None, color: None, space_after: None }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Cell {
    pub lines: Vec<CellLine>,
    pub bullets: Vec<String>,
    /// Drawn above the lines (a `barcode` column).
    pub code: Option<Code>,
}

#[derive(Debug, Clone)]
pub struct TotalRow {
    pub label: String,
    pub cells: Vec<Option<String>>,
    pub bold: bool,
    pub fill: Option<[u8; 3]>,
    pub color: Option<[u8; 3]>,
    /// Zero-based index of the last line in the group if placed in the body.
    pub after: Option<usize>,
    pub size: Option<f32>,
    pub keep_with_previous: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TableStyle {
    pub grid_color: Option<[u8; 3]>,
    pub padding_x: Option<f32>,
    pub padding_y: Option<f32>,
    pub header_align: Option<Align>,
    pub hide_header: bool,
    pub inline_rows: bool,
    pub header_size: Option<f32>,
    pub middle: bool,
    pub keep_together: bool,
}

pub(crate) enum TableRow<'a> {
    Body(usize, &'a [Cell]),
    Total(&'a TotalRow, bool),
}

/// Iterate in drawing order, with the first total of each consecutive set marked.
pub(crate) fn table_rows<'a>(rows: &'a [Vec<Cell>], totals: &'a [TotalRow]) -> impl Iterator<Item = TableRow<'a>> {
    let mut ordered: Vec<_> = totals.iter().collect();
    ordered.sort_by_key(|t| t.after.unwrap_or(usize::MAX));
    let mut totals = ordered.into_iter().peekable();
    let (mut index, mut last_total) = (0, None);
    std::iter::from_fn(move || {
        if totals.peek().is_some_and(|t| index == rows.len() || t.after.is_some_and(|i| i < index)) {
            let total = totals.next().unwrap();
            let first = last_total != Some(total.after);
            last_total = Some(total.after);
            return Some(TableRow::Total(total, first));
        }
        let row = rows.get(index)?;
        let item = TableRow::Body(index, row);
        index += 1;
        last_total = None;
        Some(item)
    })
}

#[derive(Debug, Clone, Default)]
pub struct TextStyle {
    pub italic: bool,
    pub bullet: bool,
    pub keep_with_next: bool,
    pub keep_with_previous: bool,
    pub space_above: Option<f32>,
    pub space_below: Option<f32>,
    pub rule_color: Option<[u8; 3]>,
    pub rule_gap: Option<f32>,
    pub bullet_indent: Option<f32>,
    pub bullet_offset: Option<f32>,
    pub bullet_gap: Option<f32>,
    pub keep_items: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TermsStyle {
    pub label_fill: Option<[u8; 3]>,
    pub label_color: Option<[u8; 3]>,
    pub padding_x: Option<f32>,
    pub padding_y: Option<f32>,
    pub middle: bool,
}

#[derive(Debug, Clone)]
pub enum Block {
    Header { logo: Option<Img>, title: String, bold: bool, title_size: Option<f32>, letter_spacing: Option<f32>, lines: Vec<Line>, rule: bool },
    Boxes(Vec<BoxDef>),
    Text { lines: Vec<Line>, size: Option<f32>, align: Align, color: Option<[u8; 3]>, style: TextStyle },
    /// `totals`: rows under the lines, each a label and a value per column.
    Table { columns: Vec<Column>, rows: Vec<Vec<Cell>>, totals: Vec<TotalRow>, style: TableStyle },
    Terms { title: Option<String>, rows: Vec<(String, Vec<Line>)>, style: TermsStyle },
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
    pub page_header: Option<PageHeader>,
    pub page_footer: Option<PageFooter>,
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

fn color_at(def: &Value, key: &str) -> Option<[u8; 3]> {
    def.get(key).and_then(Value::as_str).and_then(color)
}

fn size_at(def: &Value, key: &str) -> Option<f32> {
    def.get(key).and_then(Value::as_f64).map(|s| s as f32)
}

fn enabled(def: &Value, key: &str) -> bool {
    def.get(key).and_then(Value::as_bool) == Some(true)
}

fn cell_lines(v: Option<&Value>, ctx: &Ctx) -> Vec<CellLine> {
    resolved_lines(v, ctx).map(|(line, def)| CellLine {
        line,
        size: size_at(def, "size"),
        color: color_at(def, "color"),
        space_after: def.get("space_after").and_then(length),
    }).collect()
}

fn money_value(val: &Value, mode: Option<&Value>) -> String {
    let accounting = mode.and_then(Value::as_str) == Some("accounting");
    let text = show(val, (accounting || mode.and_then(Value::as_bool) == Some(true)).then_some("money"));
    if let Some(abs) = text.strip_prefix('-').filter(|_| accounting) {
        format!("({abs})")
    } else {
        text
    }
}

fn total_value(val: &Value, mode: Option<&Value>, prefix: &str) -> String {
    let text = money_value(val, mode);
    if prefix.is_empty() || text.is_empty() {
        text
    } else if let Some(value) = text.strip_prefix('(').filter(|_| mode.and_then(Value::as_str) == Some("accounting")) {
        format!("({prefix} {value}")
    } else {
        format!("{prefix} {text}")
    }
}

fn cell_value(val: &Value, mode: Option<&Value>) -> Vec<CellLine> {
    let text = money_value(val, mode);
    if text.is_empty() { vec![] } else { vec![vec![Run { text, bold: false }].into()] }
}

fn resolve_with_barcode_budget(ddef: &Value, data: &Value, embeds: &Embeds, draft: bool, mut barcode_budget: usize) -> Result<Doc, String> {
    let null = Value::Null;
    let record = data.get("record").unwrap_or(&null);
    let doc = data.get("doc").unwrap_or(&null);
    let ctx = Ctx { record, doc, line: None };
    let lines: Vec<&Value> = data.get("lines").and_then(|l| l.as_array()).map(|l| l.iter().collect()).unwrap_or_default();
    let asset = |name: &str| -> Result<Img, String> {
        if let Some(title) = embeds.placeholders.get(name) {
            return Ok(Img { name: name.into(), mime: String::new(), bytes: Arc::default(), placeholder: Some(title.clone()) });
        }
        match embeds.assets.get(name) {
            Some((mime, bytes)) => Ok(Img { name: name.to_string(), mime: mime.clone(), bytes: bytes.clone(), placeholder: None }),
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
                return Ok(Some(Img { name: f.to_string(), mime: mime.clone(), bytes: bytes.clone(), placeholder: None }));
            }
        }
        match def.get("asset").and_then(|a| a.as_str()) {
            Some(a) => asset(a).map(Some),
            None => Ok(None),
        }
    };
    let small_image = |def: Option<&Value>, default_height: f32| -> Result<Option<SmallImage>, String> {
        let Some(def) = def else { return Ok(None) };
        let img = match def.as_str() {
            Some(name) => Some(asset(name)?),
            None => picture(def)?,
        };
        Ok(img.map(|img| SmallImage { img, height: def.get("height").and_then(length).unwrap_or(default_height) }))
    };
    let one = |v: Option<&Value>| -> String { v.and_then(|v| v.as_str()).and_then(|s| fill(s, &ctx)).map(|ls| ls.iter().map(plain).collect::<Vec<_>>().join(" ")).unwrap_or_default() };
    let page = ddef.get("page").cloned().unwrap_or(Value::Null);
    let size_name = page.get("size").and_then(|s| s.as_str()).unwrap_or("A4");
    let receipt = size_name == "80mm";
    let margin = page.get("margin").and_then(margins).unwrap_or(if receipt { [4.0 * MM; 4] } else { [14.0 * MM, 14.0 * MM, 18.0 * MM, 14.0 * MM] });
    let style = ddef.get("style").cloned().unwrap_or(Value::Null);
    let font = match style.get("font").and_then(|f| f.as_str()) {
        Some(f) if !embeds.placeholders.contains_key(f) => Some(asset(f)?),
        _ => None,
    };
    let mut out = Doc {
        title: doc.get("title").and_then(|t| t.as_str()).unwrap_or("Document").to_string(),
        page: page_size(size_name),
        margin,
        footer: page.get("footer").and_then(|f| f.as_str()).map(|f| f.to_string()),
        page_header: match page.get("header") {
            Some(h) => Some(PageHeader {
                logo: small_image(h.get("logo"), 8.0 * MM)?,
                lines: text_lines(h.get("text"), &ctx).into_iter().filter(|l| !plain(l).trim().is_empty()).collect(),
                rule: enabled(h, "rule"),
                skip_first: enabled(h, "skip_first"),
                style: BandStyle::from_def(h),
                bold_color: color_at(h, "bold_color"),
            }),
            None => None,
        },
        page_footer: page.get("footer").filter(|f| f.is_object()).map(|f| PageFooter {
            text: f.get("text").and_then(Value::as_str).unwrap_or_default().into(),
            align: align_of(f.get("align"), Align::Right),
            rule: enabled(f, "rule"),
            style: BandStyle::from_def(f),
        }),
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
    if let Some(font) = style["font"].as_str().filter(|name| embeds.placeholders.contains_key(*name)) {
        out.blocks.push(Block::Image { img: asset(font)?, width: None, height: None, align: Align::Left });
    }
    // the footer's own placeholders, page numbers aside
    let footer_text = |f: &str| {
        let kept = f.replace("{page}", "\u{1}").replace("{pages}", "\u{2}");
        fill(&kept, &ctx).map(|ls| ls.iter().map(plain).collect::<Vec<_>>().join(" ")).unwrap_or_default().replace('\u{1}', "{page}").replace('\u{2}', "{pages}")
    };
    out.footer = out.footer.as_deref().map(footer_text);
    if let Some(f) = &mut out.page_footer {
        f.text = footer_text(&f.text);
    }
    let mut section = 0;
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
                Value::Object(o) => {
                    let align = align_of(o.get("align"), Align::Left);
                    let style = TextStyle {
                        italic: enabled(&body, "italic"),
                        bullet: o.get("list").and_then(Value::as_str) == Some("bullet"),
                        keep_with_next: enabled(&body, "keep_with_next"),
                        keep_with_previous: enabled(&body, "keep_with_previous"),
                        space_above: o.get("space_above").and_then(length),
                        space_below: o.get("space_below").and_then(length),
                        rule_color: color_at(&body, "rule_color"),
                        rule_gap: o.get("rule_gap").and_then(length),
                        bullet_indent: o.get("bullet_indent").and_then(length),
                        bullet_offset: o.get("bullet_offset").and_then(length),
                        bullet_gap: o.get("bullet_gap").and_then(length),
                        keep_items: enabled(&body, "keep_items"),
                    };
                    let mut lines = text_lines(o.get("text"), &ctx);
                    let numbered = enabled(&body, "numbered");
                    if numbered || style.italic || style.bullet || style.keep_with_next || style.keep_with_previous || style.rule_color.is_some() || align == Align::Justify {
                        lines.retain(|line| !plain(line).trim().is_empty());
                        if lines.is_empty() {
                            continue;
                        }
                    }
                    if numbered {
                        section += 1;
                        let bold = lines[0].first().is_some_and(|run| run.bold);
                        lines[0].insert(0, Run { text: format!("{section}. "), bold });
                    }
                    Block::Text { lines, size: size_at(&body, "size"), align, color: color_at(&body, "color"), style }
                }
                other => Block::Text { lines: text_lines(Some(other), &ctx), size: None, align: Align::Left, color: None, style: TextStyle::default() },
            },
            "header" => Block::Header {
                logo: match body.get("logo") {
                    Some(Value::String(l)) => Some(asset(l)?),
                    Some(l @ Value::Object(_)) => picture(l)?,
                    _ => None,
                },
                title: one(body.get("title").map(|t| t.get("text").unwrap_or(t))),
                bold: body.pointer("/title/bold").and_then(Value::as_bool).unwrap_or(true),
                title_size: size_at(&body["title"], "size"),
                letter_spacing: body.pointer("/title/letter_spacing").and_then(length),
                lines: text_lines(body.get("text"), &ctx),
                rule: body.get("rule").and_then(|r| r.as_bool()).unwrap_or(false),
            },
            "box" => {
                bottom = body.get("at").and_then(|a| a.as_str()) == Some("bottom");
                Block::Boxes(vec![box_of(&body, &ctx, &one, &small_image)?])
            }
            "boxes" => Block::Boxes(body.as_array().into_iter().flatten().filter(|b| shown(b, &ctx))
                .map(|b| box_of(b, &ctx, &one, &small_image))
                .collect::<Result<_, String>>()?),
            "terms" => Block::Terms {
                title: body.get("title").map(|t| one(Some(t))).filter(|t| !t.is_empty()),
                style: TermsStyle {
                    label_fill: color_at(&body, "label_fill"),
                    label_color: color_at(&body, "label_color"),
                    padding_x: body.get("padding_x").and_then(length),
                    padding_y: body.get("padding_y").and_then(length),
                    middle: body["valign"].as_str() == Some("middle"),
                },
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
                    Err(e) => Block::Text { lines: vec![vec![Run { text: format!("{} ({} cannot be drawn: {})", value, kind, e), bold: false }]], size: None, align: Align::Left, color: None, style: TextStyle::default() },
                }
            }
            "table" => {
                let filtered;
                let inline = body.get("rows").and_then(Value::as_array);
                let lines = if inline.is_some() {
                    &[][..]
                } else if let Some(src) = body.get("where").and_then(Value::as_str) {
                    let expr = keelson_expr::parse(src).map_err(|e| format!("table.where: {}", e.0))?;
                    filtered = lines.iter().copied().filter(|line| truthy(keelson_expr::eval(&expr, line))).collect::<Vec<_>>();
                    &filtered
                } else {
                    &lines
                };
                let (column_indices, cols): (Vec<_>, Vec<_>) = body.get("columns").and_then(Value::as_array)
                    .into_iter().flatten().enumerate().filter(|(_, c)| shown(c, &ctx)).unzip();
                let columns: Vec<Column> = cols
                    .iter()
                    .map(|c| {
                        let numeric = enabled(c, "money") || c.get("money").and_then(Value::as_str) == Some("accounting");
                        let coded = c.get("barcode").is_some();
                        let align = align_of(c.get("align"), if numeric { Align::Right } else if coded { Align::Center } else { Align::Left });
                        let w = c.get("width").and_then(width).unwrap_or(if numeric || align == Align::Right { Width::Auto } else { Width::Share(1.0) });
                        let title = c.get("title").and_then(Value::as_str).and_then(|s| fill_lines(s, &ctx))
                            .map(|lines| lines.iter().map(plain).collect::<Vec<_>>().join("\n")).unwrap_or_default();
                        let barcode = c.get("barcode").and_then(Value::as_str).map(str::to_string);
                        let w = if coded && c.get("width").is_none() { Width::Share(1.0) } else { w };
                        Column {
                            title, width: w, align, barcode,
                            fill: color_at(c, "fill"),
                            alternate_fill: color_at(c, "alternate_fill"),
                            color: color_at(c, "color"),
                            middle: c.get("valign").and_then(Value::as_str) == Some("middle"),
                            header_align: c.get("header_align").map(|a| align_of(Some(a), Align::Left)),
                        }
                    })
                    .collect();
                let mut rows: Vec<Vec<Cell>> = inline.into_iter().flatten().map(|row| {
                    column_indices.iter().map(|i| {
                        let def = &row[*i];
                        let lines = match def.get("value").and_then(Value::as_str) {
                            Some(field) => cell_value(&ctx.get(field), def.get("money")),
                            None => cell_lines(Some(def), &ctx),
                        };
                        Cell { lines, ..Cell::default() }
                    }).collect()
                }).collect();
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
                        let mut cell = Cell::default();
                        if let Some(v) = c.get("value").and_then(|v| v.as_str()) {
                            let val = l.get(v).cloned().unwrap_or(Value::Null);
                            sums[i] += val.as_f64().unwrap_or(0.0);
                            cell.lines = cell_value(&val, c.get("money"));
                        } else {
                            cell.lines = cell_lines(c.get("text"), &rc);
                        }
                        if let Some(b) = c.get("bullets").and_then(|b| b.as_str()) {
                            cell.bullets = bullet_lines(l.get(b).unwrap_or(&null));
                        }
                        if let Some(kind) = c.get("barcode").and_then(Value::as_str) {
                            let value = cell.lines.iter().map(|l| plain(&l.line)).collect::<Vec<_>>().join(" ");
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
                            row[0] = Cell { lines: text.into_iter().map(CellLine::from).collect(), bullets, code: None };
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
                    let total_money = t.get("money");
                    let bold = t.get("bold").and_then(Value::as_bool).unwrap_or(true);
                    let fill_color = color_at(t, "fill");
                    let ink = color_at(t, "color");
                    let size = size_at(t, "size");
                    let keep_with_previous = enabled(t, "keep_with_previous");
                    match t.get("group").and_then(|g| g.as_str()) {
                        None => {
                            if !shown(t, &ctx) {
                                continue;
                            }
                            let prefix = one(t.get("prefix"));
                            let cells = cols
                                .iter()
                                .enumerate()
                                .map(|(i, c)| {
                                    let key = c.get("value").and_then(|v| v.as_str())?;
                                    let src = sums_def.get(key)?.as_str()?;
                                    let v = if src == "sum" { json!(sums[i]) } else { record.get(src).cloned().unwrap_or(Value::Null) };
                                    Some(total_value(&v, total_money.or_else(|| c.get("money")), &prefix))
                                })
                                .collect();
                            totals.push(TotalRow { label: one(t.get("label")), cells, bold, fill: fill_color, color: ink, after: None, size, keep_with_previous });
                        }
                        Some(g) => {
                            // one row per value of `g`, in the order the lines first show it;
                            // lines with no value in `g` are in no group
                            let mut groups: Vec<(Value, Vec<f64>, usize)> = vec![];
                            let mut group_indices = std::collections::HashMap::new();
                            for (index, l) in lines.iter().enumerate() {
                                let raw = l.get(g).cloned().unwrap_or(Value::Null);
                                let key = show(&raw, None);
                                if key.trim().is_empty() {
                                    continue;
                                }
                                let at = *group_indices.entry(key).or_insert_with(|| {
                                    groups.push((raw, vec![0.0; cols.len()], index));
                                    groups.len() - 1
                                });
                                groups[at].2 = index;
                                for (i, c) in cols.iter().enumerate() {
                                    if let Some(v) = c.get("value").and_then(|v| v.as_str()) {
                                        groups[at].1[i] += l.get(v).and_then(|x| x.as_f64()).unwrap_or(0.0);
                                    }
                                }
                            }
                            for (raw, gsums, last) in groups {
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
                                let prefix = t["prefix"].as_str().and_then(|p| fill(p, &gctx))
                                    .map(|ls| ls.iter().map(plain).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                                let cells = cols
                                    .iter()
                                    .enumerate()
                                    .map(|(i, c)| {
                                        let key = c.get("value").and_then(|v| v.as_str())?;
                                        sums_def.get(key)?;
                                        Some(total_value(&json!(gsums[i]), total_money.or_else(|| c.get("money")), &prefix))
                                    })
                                    .collect();
                                let after = (t.get("placement").and_then(Value::as_str) == Some("after_group")).then_some(last);
                                totals.push(TotalRow { label, cells, bold, fill: fill_color, color: ink, after, size, keep_with_previous });
                            }
                        }
                    }
                }
                let style = TableStyle {
                    grid_color: color_at(&body, "grid_color"),
                    padding_x: body.get("padding_x").and_then(length),
                    padding_y: body.get("padding_y").and_then(length),
                    header_align: body.get("header_align").map(|a| align_of(Some(a), Align::Left)),
                    hide_header: body.get("header").and_then(Value::as_bool) == Some(false),
                    inline_rows: inline.is_some(),
                    header_size: size_at(&body, "header_size"),
                    keep_together: enabled(&body, "keep_together"),
                    middle: body["valign"].as_str() == Some("middle"),
                };
                Block::Table { columns, rows, totals, style }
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

fn box_of(
    b: &Value, ctx: &Ctx, one: &dyn Fn(Option<&Value>) -> String,
    small_image: &dyn Fn(Option<&Value>, f32) -> Result<Option<SmallImage>, String>,
) -> Result<BoxDef, String> {
    let mut sections = vec![Section { title: b.get("title").map(|t| one(Some(t))), lines: text_lines(b.get("text"), ctx) }];
    if let Some(t) = b.get("then") {
        sections.push(Section { title: t.get("title").map(|x| one(Some(x))), lines: text_lines(t.get("text"), ctx) });
    }
    let entries = b.get("entries").and_then(Value::as_array).map(|entries| {
        entries.iter().filter(|entry| shown(entry, ctx)).map(|entry| {
            Ok(BoxEntry {
                lines: text_lines(entry.get("text"), ctx),
                image: small_image(entry.get("image"), 12.0 * MM)?,
                min_height: entry.get("min_height").and_then(length).unwrap_or(0.0),
                space_above: entry.get("space_above").and_then(length).unwrap_or(0.0),
                rule_above: color_at(entry, "rule_above"),
                rule_width: entry.get("rule_width").and_then(length),
                rule_gap: entry.get("rule_gap").and_then(length).unwrap_or(0.0),
                align_bottom: enabled(entry, "align_bottom"),
                size: size_at(entry, "size"),
                color: color_at(entry, "color"),
            })
        }).collect::<Result<Vec<_>, String>>()
    }).transpose()?;
    Ok(BoxDef {
        share: b.get("width").and_then(|w| w.as_f64()).unwrap_or(1.0) as f32,
        sections,
        note: text_lines(b.get("note"), ctx),
        align: align_of(b.get("align"), Align::Left),
        joined: b.get("joined").and_then(|j| j.as_bool()).unwrap_or(false),
        panel: b.get("panel").and_then(|p| p.as_bool()).unwrap_or(false),
        fill: color_at(b, "fill"),
        color: color_at(b, "color"),
        image: small_image(b.get("image"), 12.0 * MM)?,
        appearance: BoxAppearance {
            borderless: b["border"].as_bool() == Some(false),
            padding: b.get("padding").and_then(length),
            entries,
        },
    })
}

// ---- HTML

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

fn line_html(l: &Line) -> String {
    l.iter().map(|r| if r.bold { format!("<b>{}</b>", esc(&r.text)) } else { esc(&r.text) }).collect()
}

fn lines_html(ls: &[Line]) -> String {
    ls.iter().map(line_html).collect::<Vec<_>>().join("<br>\n")
}

pub(crate) fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn img_html(img: &Img, style: &str, alt: &str) -> String {
    if let Some(title) = &img.placeholder {
        return format!("<span class=\"keelson-asset-placeholder\" style=\"display:inline-flex;align-items:center;justify-content:center;background:#ddd;color:#333;padding:6pt;box-sizing:border-box;{style}\">{}</span>", esc(title));
    }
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
pub fn html(d: &Doc) -> Result<String, String> {
    let c = hex(d.color);
    let (w, h) = d.page;
    let size = if h > 0.0 { format!("{} {}", pt(w), pt(h)) } else { format!("{} auto", pt(w)) };
    let mut footer = d.footer.as_deref().map(|f| format!(" @bottom-right {{ content: {}; font: 8pt Arial, Helvetica, sans-serif; color: #555; }}", footer_css(f))).unwrap_or_default();
    let mut margins = d.margin;
    let mut running = String::new();
    let mut first = String::new();
    let mut screen_header = String::new();
    if d.page_header.is_some() || d.page_footer.is_some() {
        let bands = crate::pdf::print_bands(d)?;
        margins[0] = bands.top;
        margins[2] = bands.bottom;
        let width = pt(w - d.margin[1] - d.margin[3]);
        if let Some(svg) = bands.header_svg {
            let url = crate::assets::data_url("image/svg+xml", svg.as_bytes());
            let header = d.page_header.as_ref().unwrap();
            let position = header.style.offset.map(|offset| format!("vertical-align: top; padding-top: {};", pt(offset)))
                .unwrap_or_else(|| "vertical-align: bottom; padding-bottom: 3mm;".into());
            running = format!(" @top-center {{ content: url(\"{url}\"); {position} width: {width}; }}");
            if header.skip_first {
                first = format!("@page :first {{ margin-top: {}; @top-center {{ content: none; }} }}\n", pt(d.margin[0]));
            }
            let logo = header.logo.as_ref().map(|l| img_html(&l.img, &format!("height:{};max-width:100%;object-fit:contain;", pt(l.height)), "Logo")).unwrap_or_default();
            let mut rule_style = String::new();
            if header.rule {
                css_color(&mut rule_style, "border-color", header.style.rule_color);
                if let Some(gap) = header.style.rule_gap {
                    rule_style.push_str(&format!("padding-bottom:{};", pt(gap)));
                }
            }
            let mut ink = String::new();
            css_color(&mut ink, "color", header.style.color);
            if let Some(size) = header.style.size {
                ink.push_str(&format!("font-size:{};", pt(size)));
            }
            let text = match header.bold_color {
                Some(color) => header.lines.iter().map(|line| line.iter().map(|run| {
                    if run.bold {
                        format!("<b style=\"color:{}\">{}</b>", hex(color), esc(&run.text))
                    } else {
                        esc(&run.text)
                    }
                }).collect::<String>()).collect::<Vec<_>>().join("<br>"),
                None => lines_html(&header.lines),
            };
            screen_header = format!("<div class=\"blk top running-header{}\"{}><div style=\"max-width:40%\">{logo}</div><div class=\"who\"{}>{text}</div></div>\n",
                if header.rule { " rule" } else { "" }, inline_style(&rule_style), inline_style(&ink));
        }
        if let Some(f) = &d.page_footer {
            if bands.footer_visible {
                let align = align_css(f.align);
                let content = if f.text.trim().is_empty() { "\"\"".into() } else { footer_css(&f.text) };
                let rule = if f.rule {
                    let color = f.style.rule_color.map(hex).unwrap_or_else(|| "#808080".into());
                    let gap = f.style.rule_gap.map(pt).unwrap_or_else(|| "2mm".into());
                    format!("border-top: 0.75pt solid {color}; padding-top: {gap};")
                } else { String::new() };
                let size = f.style.size.map(pt).unwrap_or_else(|| "8pt".into());
                let color = f.style.color.map(hex).unwrap_or_else(|| "#555".into());
                let position = f.style.offset.map(|offset| format!("vertical-align: bottom; width: {width}; margin-bottom: {};", pt(offset)))
                    .unwrap_or_else(|| format!("vertical-align: top; width: {width}; margin-top: 3mm;"));
                footer = format!(" @bottom-center {{ content: {content}; font: {size}/{leading} Arial, Helvetica, sans-serif; color: {color}; text-align: {align}; {position} {rule} }}", leading = d.leading);
            }
        }
    }
    let mut o = String::new();
    o.push_str("<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>");
    o.push_str(&esc(&d.title));
    o.push_str("</title>\n<style>\n");
    o.push_str(&format!("@page {{ size: {}; margin: {} {} {} {};{}{} }}\n{}", size, pt(margins[0]), pt(margins[1]), pt(margins[2]), pt(margins[3]), running, footer, first));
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
    if !screen_header.is_empty() {
        o.push_str("@media print { .running-header { display: none; } }\n");
    }
    o.push_str("</style></head>\n<body><div class=\"sheet\">\n");
    if d.page_header.as_ref().is_some_and(|h| !h.skip_first) {
        o.push_str(&screen_header);
    }
    let mut chapter = false;
    for (i, b) in d.blocks.iter().enumerate() {
        o.push_str(&block_html(b, d));
        if matches!(b, Block::PageBreak) {
            if chapter && d.blocks[i + 1..].iter().any(|b| !matches!(b, Block::PageBreak)) {
                o.push_str(&screen_header);
            }
            chapter = false;
        } else {
            chapter = true;
        }
    }
    for b in d.bottom.iter() {
        o.push_str("<div class=\"bottom\">");
        o.push_str(&block_html(b, d));
        o.push_str("</div>");
    }
    o.push_str("</div></body></html>\n");
    Ok(o)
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
        Align::Justify => "",
    }
}

fn align_css(a: Align) -> &'static str {
    match a {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
        Align::Justify => "justify",
    }
}

fn css_color(style: &mut String, property: &str, value: Option<[u8; 3]>) {
    if let Some(c) = value {
        style.push_str(&format!("{property}:{};", hex(c)));
    }
}

fn inline_style(style: &str) -> String {
    if style.is_empty() { String::new() } else { format!(" style=\"{style}\"") }
}

fn paragraphs_html(lines: impl IntoIterator<Item = String>) -> String {
    lines.into_iter().map(|line| format!("<div>{line}</div>")).collect()
}

fn block_html(b: &Block, d: &Doc) -> String {
    match b {
        Block::PageBreak => "<div class=\"pb\"></div>\n".to_string(),
        Block::Spacer(h) => format!("<div style=\"height:{}\"></div>\n", pt(*h)),
        Block::Text { lines, size, align, color, style } => {
            let mut st = String::new();
            if let Some(s) = size {
                st.push_str(&format!("font-size:{};", pt(*s)));
            }
            if let Some(c) = color {
                st.push_str(&format!("color:{};", hex(*c)));
            }
            if style.italic {
                st.push_str("font-style:italic;");
            }
            if style.keep_with_next {
                st.push_str("break-inside:avoid;break-after:avoid;page-break-after:avoid;");
            }
            if style.keep_with_previous {
                st.push_str("break-inside:avoid;break-before:avoid;");
            }
            if let Some(above) = style.space_above {
                st.push_str(&format!("margin-top:{};", pt(above)));
            }
            if let Some(below) = style.space_below {
                st.push_str(&format!("margin-bottom:{};", pt(below)));
            }
            if let Some(color) = style.rule_color {
                st.push_str(&format!("border-bottom:0.75pt solid {};", hex(color)));
                if let Some(gap) = style.rule_gap {
                    st.push_str(&format!("padding-bottom:{};", pt(gap)));
                }
            }
            if *align == Align::Justify {
                st.push_str("text-align:justify;text-align-last:left;");
            }
            let text = if style.bullet {
                let offset = style.bullet_offset.map(|offset| offset.min(style.bullet_indent.unwrap_or(4.0 * MM)));
                let items: String = lines.iter().enumerate().map(|(i, line)| {
                    let mut st = style.bullet_gap.filter(|_| i > 0)
                        .map(|gap| format!("margin-top:{};", pt(gap))).unwrap_or_default();
                    if style.keep_items {
                        st.push_str("break-inside:avoid;");
                    }
                    let marker = offset.map(|offset| {
                        st.push_str("position:relative;list-style:none;");
                        let x = offset - style.bullet_indent.unwrap_or(4.0 * MM);
                        format!("<span aria-hidden=\"true\" style=\"position:absolute;left:{x}pt;\">•</span>")
                    }).unwrap_or_default();
                    format!("<li{}>{marker}{}</li>", inline_style(&st), line_html(line))
                }).collect();
                let indent = style.bullet_indent.map(pt).unwrap_or_else(|| "4mm".into());
                format!("<ul style=\"margin:0;padding-left:{indent};\">{items}</ul>")
            } else if *align == Align::Justify {
                paragraphs_html(lines.iter().map(line_html))
            } else {
                lines_html(lines)
            };
            format!("<div class=\"blk {}\" style=\"{}\">{text}</div>\n", align_class(*align), st)
        }
        Block::Header { logo, title, bold, title_size, letter_spacing, lines, rule } => {
            let img = logo.as_ref().map(|l| img_html(l, "", &d.title)).unwrap_or_default();
            let heading = if title.is_empty() {
                String::new()
            } else {
                let mut st = String::new();
                if let Some(size) = title_size {
                    st.push_str(&format!("font-size:{};", pt(*size)));
                } else if !*bold {
                    st.push_str("font-size:24pt;");
                }
                if !*bold && letter_spacing.is_none() {
                    st.push_str("font-weight:normal;letter-spacing:normal;");
                } else {
                    if !*bold {
                        st.push_str("font-weight:normal;");
                    }
                    if let Some(spacing) = letter_spacing {
                        st.push_str(&format!("letter-spacing:{};", pt(*spacing)));
                    }
                }
                let style = inline_style(&st);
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
            let mut o = if boxes.iter().any(|b| b.appearance.entries.is_some()) {
                String::from("<div class=\"blk boxes\" style=\"break-inside:avoid;\">")
            } else {
                String::from("<div class=\"blk boxes\">")
            };
            for g in groups {
                let share: f32 = g.iter().map(|b| b.share).sum();
                let has_note = g.iter().any(|b| !b.note.is_empty());
                if has_note {
                    o.push_str(&format!("<div style=\"flex:{};min-width:0;\">", share));
                }
                o.push_str(&format!("<div class=\"group\" style=\"flex:{}\">", share));
                for bx in &g {
                    let mut st = format!("flex:{};", bx.share);
                    css_color(&mut st, "background-color", bx.fill);
                    css_color(&mut st, "color", bx.color);
                    if bx.fill.is_some() {
                        st.push_str("print-color-adjust:exact;-webkit-print-color-adjust:exact;");
                    }
                    if bx.align != Align::Left {
                        st.push_str(&format!("text-align:{};", if bx.align == Align::Center { "center" } else { "right" }));
                    }
                    if bx.appearance.borderless && !bx.panel {
                        st.push_str("border:0;");
                    }
                    if let Some(padding) = bx.appearance.padding {
                        st.push_str(&format!("padding:{};", pt(padding)));
                    }
                    o.push_str(&format!("<div class=\"box{}\" style=\"{}\">", if bx.panel { " panel" } else { "" }, st));
                    if let Some(entries) = &bx.appearance.entries {
                        for entry in entries {
                            let mut st = format!("padding:0;min-height:{};margin-top:{};", pt(entry.min_height), pt(entry.space_above));
                            css_color(&mut st, "color", entry.color);
                            if let Some(size) = entry.size {
                                st.push_str(&format!("font-size:{};", pt(size)));
                            }
                            if let Some(color) = entry.rule_above {
                                let width = entry.rule_width.map(pt).unwrap_or_else(|| "0.75pt".into());
                                st.push_str(&format!("border-top:{width} solid {};", hex(color)));
                                if entry.rule_gap > 0.0 {
                                    st.push_str(&format!("padding-top:{};", pt(entry.rule_gap)));
                                }
                            }
                            if entry.align_bottom {
                                st.push_str("display:flex;flex-direction:column;justify-content:flex-end;");
                            }
                            o.push_str(&format!("<div style=\"{st}\">"));
                            if let Some(image) = &entry.image {
                                let inset = (entry.min_height - image.height).max(0.0) / 2.0;
                                let style = format!("display:block;width:100%;height:{};margin-block:{};max-width:100%;object-fit:contain;object-position:{} center;",
                                    pt(image.height), pt(inset), align_css(bx.align));
                                o.push_str(&img_html(&image.img, &style, &image.img.name));
                            }
                            let text = lines_html(&entry.lines);
                            if entry.align_bottom && !text.is_empty() {
                                o.push_str(&format!("<span>{text}</span>"));
                            } else {
                                o.push_str(&text);
                            }
                            o.push_str("</div>");
                        }
                    } else {
                        let child_style = bx.appearance.padding.map(|_| " style=\"padding:0;\"").unwrap_or("");
                        for s in &bx.sections {
                            if let Some(t) = &s.title {
                                let mut st = String::new();
                                css_color(&mut st, "color", bx.color);
                                o.push_str(&format!("<h2{}>{}</h2>", inline_style(&st), esc(t)));
                            }
                            o.push_str(&format!("<div{child_style}>{}</div>", lines_html(&s.lines)));
                        }
                        if let Some(image) = &bx.image {
                            let style = format!("height:{};max-width:100%;object-fit:contain;object-position:{} center;",
                                pt(image.height), align_css(bx.align));
                            o.push_str(&format!("<div{child_style}>{}</div>", img_html(&image.img, &style, "Signature")));
                        }
                    }
                    o.push_str("</div>");
                }
                o.push_str("</div>");
                if has_note {
                    for bx in g.iter().filter(|b| !b.note.is_empty()) {
                        let mut st = String::from("margin-top:1.5mm;overflow-wrap:anywhere;");
                        css_color(&mut st, "color", bx.color);
                        o.push_str(&format!("<div class=\"box-note\" style=\"{st}\">{}</div>", lines_html(&bx.note)));
                    }
                    o.push_str("</div>");
                }
            }
            o.push_str("</div>\n");
            o
        }
        Block::Terms { title, rows, style } => {
            let mut o = String::from("<div class=\"blk\">");
            if let Some(t) = title {
                o.push_str(&format!("<h3>{}</h3>", esc(t)));
            }
            o.push_str("<table class=\"terms\">");
            let mut cells = String::new();
            if let Some(padding) = style.padding_x {
                cells.push_str(&format!("padding-inline:{};", pt(padding)));
            }
            if let Some(padding) = style.padding_y {
                cells.push_str(&format!("padding-block:{};", pt(padding)));
            }
            if style.middle {
                cells.push_str("vertical-align:middle;");
            }
            let mut labels = cells.clone();
            css_color(&mut labels, "background-color", style.label_fill);
            css_color(&mut labels, "color", style.label_color);
            if style.label_fill.is_some() {
                labels.push_str("print-color-adjust:exact;-webkit-print-color-adjust:exact;");
            }
            for (l, v) in rows {
                o.push_str(&format!("<tr><td{}>{}</td><td{}>{}</td></tr>", inline_style(&labels), esc(l), inline_style(&cells), lines_html(v)));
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
        Block::Table { columns, rows, totals, style } => {
            let cls = |c: &Column| {
                let mut v = vec![align_class(c.align)];
                if c.width == Width::Auto {
                    v.push("fit");
                }
                v.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ")
            };
            let width = |c: &Column| match c.width {
                Width::Percent(p) => format!("width:{:.1}%", p * 100.0),
                Width::Fixed(f) => format!("width:{}", pt(f)),
                _ => String::new(),
            };
            let edges = |st: &mut String| {
                if let Some(px) = style.padding_x {
                    st.push_str(&format!("padding-inline:{};", pt(px)));
                }
                if let Some(py) = style.padding_y {
                    st.push_str(&format!("padding-block:{};", pt(py)));
                }
                css_color(st, "border-color", style.grid_color);
            };
            let keep_table = if style.keep_together { " style=\"break-inside:avoid;\"" } else { "" };
            let mut o = format!("<div class=\"blk\"{keep_table}><table class=\"lines\">");
            if style.hide_header || style.inline_rows {
                let shares: f32 = columns.iter().filter_map(|c| match c.width { Width::Share(s) => Some(s), _ => None }).sum();
                let all_shares = columns.iter().all(|c| matches!(c.width, Width::Share(_)));
                o.push_str("<colgroup>");
                for c in columns {
                    let st = match c.width {
                        Width::Share(s) if all_shares => format!("width:{:.1}%", 100.0 * s / shares),
                        _ => width(c),
                    };
                    o.push_str(&format!("<col{}>", inline_style(&st)));
                }
                o.push_str("</colgroup>");
            }
            if !style.hide_header {
                o.push_str("<thead><tr>");
                for c in columns {
                    let mut st = width(c);
                    let has_edges = style.padding_x.is_some() || style.padding_y.is_some() || style.grid_color.is_some();
                    let align = c.header_align.or(style.header_align);
                    if !st.is_empty() && (has_edges || align.is_some() || style.header_size.is_some() || style.middle) {
                        st.push(';');
                    }
                    edges(&mut st);
                    if let Some(a) = align {
                        st.push_str(&format!("text-align:{};", align_css(a)));
                    }
                    if let Some(size) = style.header_size {
                        st.push_str(&format!("font-size:{};", pt(size)));
                    }
                    if style.middle {
                        st.push_str("vertical-align:middle;");
                    }
                    o.push_str(&format!("<th class=\"{}\"{}>{}</th>", cls(c), inline_style(&st), esc(&c.title).replace('\n', "<br>")));
                }
                o.push_str("</tr></thead>");
            }
            o.push_str("<tbody>\n");
            let mut table_rows = table_rows(rows, totals).peekable();
            while let Some(row) = table_rows.next() {
                let keep = matches!(table_rows.peek(), Some(TableRow::Total(total, _)) if total.keep_with_previous);
                let keep = if keep { " style=\"break-after:avoid;\"" } else { "" };
                let (TotalRow { label, cells, bold, fill, color, size, .. }, first_total) = match row {
                    TableRow::Total(total, first) => (total, first),
                    TableRow::Body(index, r) => {
                        o.push_str(&format!("<tr{keep}>"));
                        for (c, cell) in columns.iter().zip(r) {
                            let mut st = String::new();
                            edges(&mut st);
                            css_color(&mut st, "color", c.color);
                            let fill = c.row_fill(index);
                            css_color(&mut st, "background-color", fill);
                            if fill.is_some() {
                                st.push_str("print-color-adjust:exact;-webkit-print-color-adjust:exact;");
                            }
                            if c.middle || style.middle {
                                st.push_str("vertical-align:middle;");
                            }
                            if c.align == Align::Justify {
                                st.push_str("text-align:justify;text-align-last:left;");
                            }
                            o.push_str(&format!("<td class=\"{}\"{}>", cls(c), inline_style(&st)));
                            if let Some(code) = &cell.code {
                                let (w, h) = cell_code_size(code);
                                o.push_str(&format!("<div><div class=\"code\">{}</div></div>", crate::barcode::svg(code, w, h)));
                            }
                            let paragraphs = c.align == Align::Justify || cell.lines.iter().any(|l| l.size.is_some() || l.space_after.is_some());
                            let lines = cell.lines.iter().map(|l| {
                                let text = line_html(&l.line);
                                let mut st = String::new();
                                if let Some(size) = l.size {
                                    st.push_str(&format!("font-size:{};", pt(size)));
                                }
                                css_color(&mut st, "color", l.color);
                                if let Some(gap) = l.space_after {
                                    st.push_str(&format!("margin-bottom:{};", pt(gap)));
                                }
                                if paragraphs {
                                    format!("<div{}>{text}</div>", inline_style(&st))
                                } else if st.is_empty() {
                                    text
                                } else {
                                    format!("<span style=\"{st}\">{text}</span>")
                                }
                            });
                            o.push_str(&lines.collect::<Vec<_>>().join(if paragraphs { "" } else { "<br>\n" }));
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
                        continue;
                    }
                };
                let first = cells.iter().position(|c| c.is_some()).unwrap_or(cells.len());
                let class = if first_total { "total" } else { "total more" };
                let mut st = String::new();
                edges(&mut st);
                if !*bold {
                    st.push_str("font-weight:normal;");
                }
                if let Some(size) = size {
                    st.push_str(&format!("font-size:{};", pt(*size)));
                }
                if style.middle {
                    st.push_str("vertical-align:middle;");
                }
                css_color(&mut st, "color", *color);
                css_color(&mut st, "background-color", *fill);
                if fill.is_some() {
                    st.push_str("print-color-adjust:exact;-webkit-print-color-adjust:exact;");
                }
                let attrs = inline_style(&st);
                o.push_str(&format!("<tr class=\"{class}\"{keep}>"));
                if d.grid && first >= 2 {
                    // the label beside its sums, the first column left empty
                    let blank_attrs = if fill.is_some() || style.grid_color.is_some() { attrs.as_str() } else { "" };
                    o.push_str(&format!("<td{blank_attrs}></td><td class=\"lab\" colspan=\"{}\"{}>{}</td>", first - 1, attrs, esc(label)));
                } else if first > 0 {
                    o.push_str(&format!("<td colspan=\"{}\"{}>{}</td>", first, attrs, esc(label)));
                }
                for (c, v) in columns.iter().zip(cells).skip(first) {
                    o.push_str(&format!("<td class=\"{}\"{}>{}</td>", cls(c), attrs, esc(v.as_deref().unwrap_or(""))));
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
        assert_eq!(html(&doc).unwrap().matches("<svg").count(), 2);
        assert!(crate::pdf::render(&doc).is_ok());
        let refused = resolve_with_barcode_budget(&ddef, &data, &embeds, false, budget - 1).err().unwrap();
        assert!(refused.contains("too large to draw") && refused.contains("drawing commands"), "{refused}");
    }

    #[test]
    fn blocks_table_where_sets_rows_first_line_and_totals() {
        let mut layout = json!({"layout": [{"table": {
            "rows": "lines",
            "columns": [
                {"text": [{"text": "First item", "when": "doc.first_line"}, "{item}"]},
                {"value": "amount", "money": true}
            ],
            "total": [
                {"label": "{group_name} total", "group": "group_name", "sums": {"amount": "sum"}},
                {"label": "Grand total", "sums": {"amount": "sum"}}
            ],
            "notes": [{"text": "{note}"}]
        }}]});
        let data = json!({"record": {"note": "Record note", "included": false}, "lines": [
            {"item": "Excluded item", "included": false, "amount": 80, "group_name": "Shared"},
            {"item": "Included item", "included": true, "amount": 30, "group_name": "Shared"},
            {"item": "Adjustment", "included": true, "amount": -5, "group_name": "Shared"},
            {"item": "Extra item", "included": true, "amount": 20},
            {"item": "Other excluded item", "amount": 200, "group_name": "Excluded"}
        ]});
        let render = |layout: &Value, data: &Value| resolve(layout, data, &Embeds::default(), false).unwrap();
        let original = render(&layout, &data);
        let unfiltered = html(&original).unwrap();
        assert!(unfiltered.contains("Excluded item") && unfiltered.contains("325.00"), "{unfiltered}");
        layout["layout"][0]["table"]["where"] = json!("true");
        let all = render(&layout, &data);
        assert_eq!(unfiltered, html(&all).unwrap());
        assert_eq!(crate::pdf::render(&original).unwrap().bytes, crate::pdf::render(&all).unwrap().bytes);

        layout["layout"][0]["table"]["where"] = json!("included == true");
        let filtered = render(&layout, &data);
        let Block::Table { rows, totals, .. } = &filtered.blocks[0] else { panic!("expected a table") };
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0][0].lines.iter().map(|l| plain(&l.line)).collect::<Vec<_>>(), ["First item", "Included item"]);
        assert_eq!(rows[1][0].lines.iter().map(|l| plain(&l.line)).collect::<Vec<_>>(), ["Adjustment"]);
        assert_eq!(plain(&rows[3][0].lines[0].line), "Record note");
        assert_eq!(totals.len(), 2);
        assert_eq!(totals[0].label, "Shared total");
        assert_eq!(totals[0].cells[1].as_deref(), Some("25.00"));
        assert_eq!(totals[1].cells[1].as_deref(), Some("45.00"));

        layout["layout"][0]["table"]["where"] = json!("false");
        let no_matches = json!({"lines": data["lines"], "record": {}});
        let empty = json!({"lines": [], "record": {}});
        assert_eq!(html(&render(&layout, &no_matches)), html(&render(&layout, &empty)));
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
        let d = Doc { title: "<T>".into(), page: page_size("A4"), margin: [10.0; 4], footer: None, page_header: None, page_footer: None, color: [0, 0, 0], fill: None, grid: false, leading: 1.4, gap: None, size: 9.0, font: None, blocks: vec![Block::Text { lines: vec![vec![Run { text: "<script>".into(), bold: true }]], size: None, align: Align::Left, color: None, style: TextStyle::default() }], bottom: vec![], draft: false };
        let h = html(&d).unwrap();
        assert!(h.contains("<b>&lt;script&gt;</b>") && h.contains("&lt;T&gt;") && !h.contains("<script>"));
    }
}
