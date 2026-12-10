//! Keelson expression language (spec §5): lexer, parser, evaluator, tracing.
use serde_json::{json, Value};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct ExprError(pub String);
impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for ExprError {}
fn err<T>(s: impl Into<String>) -> Result<T, ExprError> {
    Err(ExprError(s.into()))
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Lit(Value),
    Path(Vec<String>),
    List(Vec<Expr>),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Bin(String, Box<Expr>, Box<Expr>),
    In(Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
}

/// AST node with the source text it was parsed from (for Explain).
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: Kind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceStep {
    pub source: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Id(String),
    Op(String),
}

fn lex(src: &str) -> Result<Vec<(Tok, usize, usize)>, ExprError> {
    let c: Vec<char> = src.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let s = i;
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() {
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            let t: String = c[s..i].iter().collect();
            out.push((Tok::Num(t.parse().map_err(|_| ExprError(format!("bad number {t}")))?), s, i));
        } else if ch.is_alphabetic() || ch == '_' {
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push((Tok::Id(c[s..i].iter().collect()), s, i));
        } else if ch == '"' || ch == '\'' {
            i += 1;
            let mut v = String::new();
            while i < c.len() && c[i] != ch {
                // `\'`, `\"` and `\\` stand for the character, `\n` and `\t` for a line break
                // and a tab (a regex reads them the same way); any other backslash is
                // kept, so a pattern such as '\b' reaches matches() whole
                if c[i] == '\\' && i + 1 < c.len() && matches!(c[i + 1], 'n' | 't') {
                    v.push(if c[i + 1] == 'n' { '\n' } else { '\t' });
                    i += 2;
                    continue;
                }
                if c[i] == '\\' && i + 1 < c.len() && matches!(c[i + 1], '\'' | '"' | '\\') {
                    i += 1;
                }
                v.push(c[i]);
                i += 1;
            }
            if i >= c.len() {
                return err("unterminated string");
            }
            i += 1;
            out.push((Tok::Str(v), s, i));
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            if ["==", "!=", "<=", ">=", "&&", "||"].contains(&two.as_str()) {
                i += 2;
                out.push((Tok::Op(two), s, i));
            } else if "+-*/%<>!()[],.".contains(ch) {
                i += 1;
                out.push((Tok::Op(ch.to_string()), s, i));
            } else {
                return err(format!("unexpected character '{ch}'"));
            }
        }
    }
    Ok(out)
}

struct P<'a> {
    src: Vec<char>,
    t: Vec<(Tok, usize, usize)>,
    i: usize,
    _s: &'a str,
    /// How deep the parser is in brackets, lists, calls and `!`/`-`: each
    /// level is a few stack frames, so a formula like `((((...))))` 1,000
    /// deep would overflow the stack and abort the whole server.
    depth: usize,
}

/// The deepest nesting a formula may have. Real rules stay under 10; each level costs
/// up to about 18 KB of stack in a debug build, so 32 levels fit well inside a
/// 2 MB worker thread.
pub const MAX_DEPTH: usize = 32;

impl<'a> P<'a> {
    fn peek_op(&self, o: &str) -> bool {
        matches!(self.t.get(self.i), Some((Tok::Op(x), _, _)) if x == o)
    }
    fn peek_id(&self, o: &str) -> bool {
        matches!(self.t.get(self.i), Some((Tok::Id(x), _, _)) if x == o)
    }
    fn start(&self) -> usize {
        self.t.get(self.i).map(|x| x.1).unwrap_or(self.src.len())
    }
    fn mk(&self, kind: Kind, s: usize) -> Expr {
        let e = if self.i == 0 { s } else { self.t[self.i - 1].2 };
        Expr { kind, text: self.src[s..e.max(s)].iter().collect() }
    }
    fn expect(&mut self, o: &str) -> Result<(), ExprError> {
        if self.peek_op(o) {
            self.i += 1;
            Ok(())
        } else {
            err(format!("expected '{o}'"))
        }
    }
    /// `find(Entity, field, value)` and `count(...)`: the entity and the field
    /// are names, kept as text so nothing takes them for fields of the record;
    /// `find(...).other` reads one field of what it finds, kept as a fourth name.
    fn lookup(&mut self, id: String, mut args: Vec<Expr>, s: usize) -> Result<Expr, ExprError> {
        if id == "first" {
            if !(4..=5).contains(&args.len()) {
                return err("first() takes 4 or 5 arguments: first(Entity, field, value, by) or first(Entity, field, value, by, 'where')");
            }
            // `by` (or `-by`, largest first) is a name of the found records, kept as text
            let by = match &args[3].kind {
                Kind::Path(p) if p.len() == 1 => p[0].clone(),
                Kind::Neg(x) => match &x.kind {
                    Kind::Path(p) if p.len() == 1 => format!("-{}", p[0]),
                    _ => return err("first(): argument 4 must name a field of the records found, e.g. pick_date or -stock"),
                },
                _ => return err("first(): argument 4 must name a field of the records found, e.g. pick_date or -stock"),
            };
            args[3] = Expr { kind: Kind::Lit(Value::String(by)), text: args[3].text.clone() };
            match args.get(4).map(|a| &a.kind) {
                None => args.push(Expr { kind: Kind::Lit(Value::String(String::new())), text: "''".into() }),
                Some(Kind::Lit(Value::String(w))) => {
                    if let Err(e) = parse(w) {
                        return err(format!("first(): the condition `{}` does not parse: {}", w, e.0));
                    }
                }
                Some(_) => return err("first(): argument 5 must be a condition on the records found, in quotes, e.g. 'available > 0'"),
            }
        }
        for (i, what) in [(0, "entity"), (1, "field")] {
            let name = match &args[i].kind {
                Kind::Path(p) if p.len() == 1 => p[0].clone(),
                Kind::Lit(Value::String(n)) => n.clone(),
                _ => return err(format!("{id}(): argument {} must be the name of an {what}, e.g. {id}(Contact, email, sender)", i + 1)),
            };
            args[i] = Expr { kind: Kind::Lit(Value::String(name)), text: args[i].text.clone() };
        }
        if self.peek_op(".") {
            if id == "count" {
                return err(format!("{id}() gives a number; it has no fields"));
            }
            self.i += 1;
            let field = match self.t.get(self.i) {
                Some((Tok::Id(x), _, _)) => x.clone(),
                _ => return err("expected a field name after 'find(...).'"),
            };
            self.i += 1;
            if self.peek_op(".") {
                return err(format!("{id}(...).field reads one field of what it finds; to go further, find again by that value"));
            }
            args.push(Expr { kind: Kind::Lit(Value::String(field.clone())), text: field });
        }
        Ok(self.mk(Kind::Call(id, args), s))
    }
    fn bin_level(&mut self, ops: &[&str], next: fn(&mut Self) -> Result<Expr, ExprError>) -> Result<Expr, ExprError> {
        let s = self.start();
        let mut l = next(self)?;
        loop {
            let op = match self.t.get(self.i) {
                Some((Tok::Op(x), _, _)) if ops.contains(&x.as_str()) => x.clone(),
                _ => break,
            };
            self.i += 1;
            let r = next(self)?;
            l = self.mk(Kind::Bin(op, Box::new(l), Box::new(r)), s);
        }
        Ok(l)
    }
    /// Run `f` one level deeper, refusing past `MAX_DEPTH`.
    fn nested(&mut self, f: fn(&mut Self) -> Result<Expr, ExprError>) -> Result<Expr, ExprError> {
        if self.depth >= MAX_DEPTH {
            return err(format!("expression is nested more than {MAX_DEPTH} levels deep"));
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }
    fn or(&mut self) -> Result<Expr, ExprError> {
        self.nested(|p| p.bin_level(&["||"], Self::and))
    }
    fn and(&mut self) -> Result<Expr, ExprError> {
        self.bin_level(&["&&"], Self::eq)
    }
    fn eq(&mut self) -> Result<Expr, ExprError> {
        self.bin_level(&["==", "!="], Self::cmp)
    }
    fn cmp(&mut self) -> Result<Expr, ExprError> {
        let s = self.start();
        let l = self.bin_level(&["<", "<=", ">", ">="], Self::add)?;
        if self.peek_id("in") {
            self.i += 1;
            let r = self.add()?;
            return Ok(self.mk(Kind::In(Box::new(l), Box::new(r)), s));
        }
        Ok(l)
    }
    fn add(&mut self) -> Result<Expr, ExprError> {
        self.bin_level(&["+", "-"], Self::mul)
    }
    fn mul(&mut self) -> Result<Expr, ExprError> {
        self.bin_level(&["*", "/", "%"], Self::unary)
    }
    fn unary(&mut self) -> Result<Expr, ExprError> {
        let s = self.start();
        if self.peek_op("!") {
            self.i += 1;
            let e = self.nested(Self::unary)?;
            return Ok(self.mk(Kind::Not(Box::new(e)), s));
        }
        if self.peek_op("-") {
            self.i += 1;
            let e = self.nested(Self::unary)?;
            return Ok(self.mk(Kind::Neg(Box::new(e)), s));
        }
        self.primary()
    }
    fn primary(&mut self) -> Result<Expr, ExprError> {
        let s = self.start();
        let tok = match self.t.get(self.i) {
            Some(t) => t.0.clone(),
            None => return err("unexpected end of expression"),
        };
        self.i += 1;
        match tok {
            Tok::Num(n) => Ok(self.mk(Kind::Lit(num(n)), s)),
            Tok::Str(v) => Ok(self.mk(Kind::Lit(Value::String(v)), s)),
            Tok::Op(o) if o == "(" => {
                let e = self.or()?;
                self.expect(")")?;
                Ok(Expr { kind: e.kind, text: self.mk(Kind::Lit(Value::Null), s).text })
            }
            Tok::Op(o) if o == "[" => {
                let mut items = vec![];
                while !self.peek_op("]") {
                    items.push(self.or()?);
                    if !self.peek_op("]") {
                        self.expect(",")?;
                    }
                }
                self.i += 1;
                Ok(self.mk(Kind::List(items), s))
            }
            Tok::Id(id) => match id.as_str() {
                "true" => Ok(self.mk(Kind::Lit(Value::Bool(true)), s)),
                "false" => Ok(self.mk(Kind::Lit(Value::Bool(false)), s)),
                "null" => Ok(self.mk(Kind::Lit(Value::Null), s)),
                _ if self.peek_op("(") => {
                    self.i += 1;
                    let mut args = vec![];
                    while !self.peek_op(")") {
                        args.push(self.or()?);
                        if !self.peek_op(")") {
                            self.expect(",")?;
                        }
                    }
                    self.i += 1;
                    if let Some(n) = fixed_arity(&id) {
                        if args.len() != n {
                            return err(format!("{id}() takes {n} argument{}, not {}", if n == 1 { "" } else { "s" }, args.len()));
                        }
                    }
                    // a pattern written in the rule is checked now, so a bad one is refused when the contract loads
                    if id == "matches" {
                        if let Kind::Lit(Value::String(p)) = &args[1].kind {
                            pattern::check(p)?;
                        }
                    }
                    if id == "unique_code" {
                        // `Customer.customer_code`: the entity and field whose values must not repeat
                        let target = match &args[1].kind {
                            Kind::Path(p) if p.len() == 2 => p.join("."),
                            _ => return err("unique_code(): argument 2 is the entity and field the code must be unique in, e.g. unique_code(name, Customer.customer_code, 6)"),
                        };
                        args[1] = Expr { kind: Kind::Lit(Value::String(target)), text: args[1].text.clone() };
                        return Ok(self.mk(Kind::Call(id, args), s));
                    }
                    if LOOKUPS.contains(&id.as_str()) {
                        return self.lookup(id, args, s);
                    }
                    Ok(self.mk(Kind::Call(id, args), s))
                }
                _ => {
                    let mut path = vec![id];
                    while self.peek_op(".") {
                        self.i += 1;
                        match self.t.get(self.i) {
                            Some((Tok::Id(x), _, _)) => {
                                path.push(x.clone());
                                self.i += 1;
                            }
                            _ => return err("expected identifier after '.'"),
                        }
                    }
                    Ok(self.mk(Kind::Path(path), s))
                }
            },
            Tok::Op(o) => err(format!("unexpected '{o}'")),
        }
    }
}

/// Every function the language provides everywhere.
pub const FUNCTIONS: [&str; 24] = [
    "abs", "round", "min", "max", "len", "coalesce", "trim", "lower", "upper", "starts_with", "contains", "matches",
    "if", "today", "now", "days_between", "hours_between", "add_days", "add_hours", "date", "domain", "addresses",
    "is_email", "labelled",
];

/// Functions that read other records by a value: `find(Entity, field, value)`
/// (and `find(...).other`) and `count(Entity, field, value)`. Only automations
/// provide them (`eval_with`); they are not in `FUNCTIONS`, so a computed
/// field, guard, invariant or access rule that uses one is refused.
/// `unique_code(name, Entity.field, max)` also reads other records: which
/// codes are taken.
pub const LOOKUPS: [&str; 4] = ["find", "count", "first", "unique_code"];

/// How many codes `unique_code` tries: the code itself, then with 2, 3, ... after it.
pub const CODE_TRIES: usize = 50;

/// The code `unique_code` uses for a name with no letters or digits it can use.
pub const CODE_FALLBACK: &str = "XX";

/// The codes `unique_code` tries for `name`, in order, each at most `max`
/// characters: capital letters and digits from the name's words (A-Z, 0-9),
/// initials first, then more of the first word until there are at least 2
/// (`Acme` is `AC`, `Tan Ah Kow Trading` is `TAKT`); `XX` for a name with
/// fewer (no Latin letters: `陈氏贸易`); then the same cut short to make room for
/// 2, 3, ... (`AC2`, `AC3`).
pub fn code_candidates(name: &str, max: usize) -> Vec<String> {
    let words: Vec<Vec<char>> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_ascii_uppercase().chars().collect()).collect();
    let mut base: String = words.iter().map(|w| w[0]).take(max).collect();
    if base.len() < 2 {
        if let Some(first) = words.first() {
            base.extend(first.iter().skip(1).take(2 - base.len()));
        }
    }
    if base.len() < 2 {
        base = CODE_FALLBACK.to_string();
    }
    base.truncate(max);
    let mut out = vec![base.clone()];
    for n in 2..=CODE_TRIES {
        let tail = n.to_string();
        let keep = max.saturating_sub(tail.len()).min(base.len());
        out.push(format!("{}{}", &base[..keep], tail));
    }
    out
}

/// The codes a field's `code:` option tries for `name`, in order, each
/// exactly `len` characters: capital letters and digits from the name's
/// words (A-Z, 0-9) after the trailing words in `drop` are left off (a legal
/// form such as Sdn Bhd); initials first, then more of the first word, then
/// of the others (`Calvindle` is `CAL` at 3, `Silvindle Junewick Sdn Bhd` is `SJI`),
/// `X` for what is still missing; then the same cut short to make room for 2,
/// 3, ... (`SJ2`, `S10`).
pub fn exact_code_candidates(name: &str, len: usize, drop: &[String]) -> Vec<String> {
    let all: Vec<Vec<char>> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_ascii_uppercase().chars().collect()).collect();
    let mut words = all.clone();
    while words.len() > 1 && words.last().is_some_and(|w| drop.iter().any(|d| d.eq_ignore_ascii_case(&w.iter().collect::<String>()))) {
        words.pop();
    }
    let mut base: Vec<char> = words.iter().map(|w| w[0]).take(len).collect();
    for w in &words {
        for c in w.iter().skip(1) {
            if base.len() >= len {
                break;
            }
            base.push(*c);
        }
    }
    base.resize(len, 'X');
    let base: String = base.into_iter().collect();
    let mut out = vec![base.clone()];
    for n in 2..=CODE_TRIES {
        let tail = n.to_string();
        // keep at least one letter of the name
        if tail.len() >= len {
            break;
        }
        out.push(format!("{}{}", &base[..len - tail.len()], tail));
    }
    out
}

/// One `find` or `count`, as the host gets it.
#[derive(Debug)]
pub struct Find<'a> {
    /// `count`: how many records match; otherwise `find`.
    pub count: bool,
    pub entity: &'a str,
    pub field: &'a str,
    /// What `field` must equal. Pass numbers for `number` and `money` fields,
    /// or text for other fields. A list matches any of its values.
    pub value: &'a Value,
    /// `find(...).pick`: the one value of `pick` among the records found
    /// (those that have one), instead of the one record's id.
    pub pick: Option<&'a str>,
    /// `first(...)`: order the records found by this field (`-field`: largest
    /// first) and give the first one, instead of the one record.
    pub by: Option<&'a str>,
    /// `first(..., 'where')`: only the records found this condition holds for.
    pub filter: Option<&'a str>,
}

/// The host that answers `find` and `count` (an automation run reads the
/// records as its role); the language itself reads no records.
pub trait Finder {
    fn find(&self, q: &Find) -> Result<Value, ExprError>;
    /// Which of `values` some record of `entity` already holds in `field` (`unique_code`).
    fn taken(&self, entity: &str, field: &str, values: &[String]) -> Result<Vec<String>, ExprError>;
}

/// Functions whose argument count is checked when the expression is parsed,
/// so a contract with a wrong count is refused when it loads.
fn fixed_arity(name: &str) -> Option<usize> {
    match name {
        "today" | "now" => Some(0),
        "domain" | "addresses" => Some(1),
        "days_between" | "hours_between" | "add_days" | "add_hours" | "date" | "matches" => Some(2),
        "is_email" => Some(1),
        "if" | "find" | "count" | "labelled" | "unique_code" => Some(3),
        _ => None,
    }
}

/// `labelled(text, label, labels)`: in text where each label is on a line of
/// its own and its value on the next, the value for `label`: the next
/// non-empty line after the first line that is the label (ignoring case and
/// surrounding spaces). Nothing when that line is itself one of `labels` (the
/// value was left empty), or the text ends, or the label is not there.
fn labelled(text: &str, label: &str, labels: &[String]) -> Option<String> {
    let want = label.trim().to_lowercase();
    let mut lines = text.lines().map(str::trim);
    lines.find(|l| l.to_lowercase() == want)?;
    let next = lines.find(|l| !l.is_empty())?;
    let lower = next.to_lowercase();
    (lower != want && !labels.contains(&lower)).then(|| next.to_string())
}

/// The address in one entry of an address list, lower-cased: `Ana <Ana@Acme.com>`
/// is `ana@acme.com`. `None` for anything that is not one address with a
/// domain that has a dot (`ana`, `ana@`, `@acme.com`, `ana@acme`, `a b@c.com`).
pub fn address(text: &str) -> Option<String> {
    let t = text.trim();
    // `Name <address>`: the part in the last angle brackets
    let t = match (t.rfind('<'), t.ends_with('>')) {
        (Some(i), true) => &t[i + 1..t.len() - 1],
        _ => t,
    };
    let t = t.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
    let (local, domain) = t.split_once('@')?;
    let ok_domain = domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.') && !domain.contains("..") && !domain.contains('@');
    let ok = !local.is_empty() && ok_domain && !t.chars().any(|c| c.is_whitespace() || c == '<' || c == '>' || c == ',' || c == ';');
    ok.then_some(t)
}

/// Where the host puts records read through a link, so that `customer.name`
/// reads the `name` of the record the `customer` field points at. Keyed by the
/// path to each linked record (`customer`, `customer.region`). No expression
/// can name it, so it never clashes with a field.
pub const LINKS_KEY: &str = "$links";

/// Every field path an expression reads, in full (`customer.region.code` is
/// `["customer", "region", "code"]`), each once, in order of appearance.
pub fn paths(e: &Expr) -> Vec<Vec<String>> {
    fn walk(e: &Expr, out: &mut Vec<Vec<String>>) {
        match &e.kind {
            Kind::Lit(_) => {}
            Kind::Path(p) => {
                if !out.contains(p) {
                    out.push(p.clone());
                }
            }
            Kind::List(items) | Kind::Call(_, items) => items.iter().for_each(|i| walk(i, out)),
            Kind::Not(x) | Kind::Neg(x) => walk(x, out),
            Kind::Bin(_, l, r) | Kind::In(l, r) => {
                walk(l, out);
                walk(r, out);
            }
        }
    }
    let mut out = vec![];
    walk(e, &mut out);
    out
}

/// Each `find` and `count` an expression makes, as (function, entity, field,
/// `find(...).pick`), for the contract checks.
pub fn finds(e: &Expr) -> Vec<(String, String, String, Option<String>)> {
    fn walk(e: &Expr, out: &mut Vec<(String, String, String, Option<String>)>) {
        match &e.kind {
            Kind::Call(name, args) if LOOKUPS.contains(&name.as_str()) => {
                let text = |i: usize| match args.get(i).map(|a| &a.kind) {
                    Some(Kind::Lit(Value::String(s))) => Some(s.clone()),
                    _ => None,
                };
                if name == "unique_code" {
                    let t = text(1).unwrap_or_default();
                    let (e, f) = t.split_once('.').unwrap_or(("", ""));
                    out.push((name.clone(), e.to_string(), f.to_string(), None));
                } else if name == "first" {
                    out.push((name.clone(), text(0).unwrap_or_default(), text(1).unwrap_or_default(), text(5)));
                } else {
                    out.push((name.clone(), text(0).unwrap_or_default(), text(1).unwrap_or_default(), text(3)));
                }
                args.iter().for_each(|a| walk(a, out));
            }
            Kind::Lit(_) | Kind::Path(_) => {}
            Kind::List(items) | Kind::Call(_, items) => items.iter().for_each(|i| walk(i, out)),
            Kind::Not(x) | Kind::Neg(x) => walk(x, out),
            Kind::Bin(_, l, r) | Kind::In(l, r) => {
                walk(l, out);
                walk(r, out);
            }
        }
    }
    let mut out = vec![];
    walk(e, &mut out);
    out
}

/// Each `first` an expression makes, as (entity, `by` without its `-`, the
/// condition or ""), for the contract checks: what it reads on the records
/// it finds besides the field it matches on.
pub fn firsts(e: &Expr) -> Vec<(String, String, String)> {
    fn walk(e: &Expr, out: &mut Vec<(String, String, String)>) {
        match &e.kind {
            Kind::Call(name, args) => {
                if name == "first" {
                    let text = |i: usize| match args.get(i).map(|a| &a.kind) {
                        Some(Kind::Lit(Value::String(s))) => s.clone(),
                        _ => String::new(),
                    };
                    out.push((text(0), text(3).trim_start_matches('-').to_string(), text(4)));
                }
                args.iter().for_each(|a| walk(a, out));
            }
            Kind::Lit(_) | Kind::Path(_) => {}
            Kind::List(items) => items.iter().for_each(|i| walk(i, out)),
            Kind::Not(x) | Kind::Neg(x) => walk(x, out),
            Kind::Bin(_, l, r) | Kind::In(l, r) => {
                walk(l, out);
                walk(r, out);
            }
        }
    }
    let mut out = vec![];
    walk(e, &mut out);
    out
}

/// What kind of value this is, for an error message. Errors name the kind,
/// never the value: it may come from a field (or a linked record) the person
/// reading the message may not see.
pub fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "true or false",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

/// Names an expression depends on: (first segment of each field path, function names).
/// Used to reject a contract that refers to something that does not exist.
pub fn references(e: &Expr) -> (Vec<String>, Vec<String>) {
    fn walk(e: &Expr, fields: &mut Vec<String>, calls: &mut Vec<String>) {
        match &e.kind {
            Kind::Lit(_) => {}
            Kind::Path(p) => {
                if let Some(f) = p.first() {
                    if !fields.contains(f) {
                        fields.push(f.clone());
                    }
                }
            }
            Kind::List(items) => items.iter().for_each(|i| walk(i, fields, calls)),
            Kind::Not(x) | Kind::Neg(x) => walk(x, fields, calls),
            Kind::Bin(_, l, r) | Kind::In(l, r) => {
                walk(l, fields, calls);
                walk(r, fields, calls);
            }
            Kind::Call(name, args) => {
                if !calls.contains(name) {
                    calls.push(name.clone());
                }
                args.iter().for_each(|a| walk(a, fields, calls));
            }
        }
    }
    let (mut fields, mut calls) = (vec![], vec![]);
    walk(e, &mut fields, &mut calls);
    (fields, calls)
}

pub fn parse(src: &str) -> Result<Expr, ExprError> {
    if src.len() > 4096 {
        return err("expression exceeds 4 KB");
    }
    let t = lex(src)?;
    let mut p = P { src: src.chars().collect(), t, i: 0, _s: src, depth: 0 };
    let e = p.or()?;
    if p.i != p.t.len() {
        return err("unexpected trailing input");
    }
    Ok(e)
}

fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        json!(n as i64)
    } else {
        serde_json::Number::from_f64(n).map(Value::Number).unwrap_or(Value::Null)
    }
}
fn f(v: &Value) -> Result<f64, ExprError> {
    v.as_f64().ok_or_else(|| ExprError(format!("expected number, got {}", kind_of(v))))
}
fn truthy(v: &Value) -> Result<bool, ExprError> {
    v.as_bool().ok_or_else(|| ExprError(format!("expected bool, got {}", kind_of(v))))
}
fn equal(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

pub fn eval(expr: &Expr, b: &Value) -> Result<Value, ExprError> {
    ev(expr, b, &mut Cx { trace: None, finder: None })
}

/// `eval` where `find` and `count` are answered by `finder` (the host reads
/// the records); with plain `eval` they are errors.
pub fn eval_with(expr: &Expr, b: &Value, finder: &dyn Finder) -> Result<Value, ExprError> {
    ev(expr, b, &mut Cx { trace: None, finder: Some(finder) })
}

pub fn eval_traced(expr: &Expr, b: &Value) -> (Result<Value, ExprError>, Vec<TraceStep>) {
    let mut cx = Cx { trace: Some(vec![]), finder: None };
    let r = ev(expr, b, &mut cx);
    (r, cx.trace.unwrap_or_default())
}

/// What one evaluation carries along: the trace (for Explain) and who answers `find` and `count`.
struct Cx<'a> {
    trace: Option<Vec<TraceStep>>,
    finder: Option<&'a dyn Finder>,
}

fn ev(e: &Expr, b: &Value, tr: &mut Cx) -> Result<Value, ExprError> {
    let v = ev_inner(e, b, tr)?;
    if let Some(t) = &mut tr.trace {
        t.push(TraceStep { source: e.text.clone(), value: v.clone() });
    }
    Ok(v)
}

fn ev_inner(e: &Expr, b: &Value, tr: &mut Cx) -> Result<Value, ExprError> {
    match &e.kind {
        Kind::Lit(v) => Ok(v.clone()),
        Kind::Path(p) => {
            let mut cur = b;
            let mut rest: &[String] = p;
            // a lookup (`customer.credit_limit`): the linked record was loaded
            // into the bindings under `$links`, keyed by the path that leads to it
            if p.len() > 1 {
                if let Some(links) = b.get(LINKS_KEY).and_then(|l| l.as_object()) {
                    for k in (1..p.len()).rev() {
                        if let Some(linked) = links.get(&p[..k].join(".")) {
                            cur = linked;
                            rest = &p[k..];
                            break;
                        }
                    }
                }
            }
            for k in rest {
                cur = match cur.get(k) {
                    Some(v) => v,
                    None if cur.is_null() || cur.is_object() => return err(format!("unknown field '{}'", p.join("."))),
                    None => return err(format!("cannot traverse '{}'", p.join("."))),
                };
            }
            Ok(cur.clone())
        }
        Kind::List(items) => Ok(Value::Array(items.iter().map(|i| ev(i, b, tr)).collect::<Result<_, _>>()?)),
        Kind::Not(x) => match ev(x, b, tr)? {
            Value::Null => Ok(Value::Null),
            v => Ok(Value::Bool(!truthy(&v)?)),
        },
        Kind::Neg(x) => match ev(x, b, tr)? {
            Value::Null => Ok(Value::Null),
            v => Ok(num(-f(&v)?)),
        },
        Kind::In(x, l) => {
            let x = ev(x, b, tr)?;
            match ev(l, b, tr)? {
                Value::Array(a) => Ok(Value::Bool(a.iter().any(|y| equal(&x, y)))),
                v => err(format!("'in' needs a list, got {}", kind_of(&v))),
            }
        }
        Kind::Bin(op, l, r) => {
            if op == "&&" || op == "||" {
                // Three-valued, as in SQL: null means "no value yet".
                // false && null = false, true || null = true, otherwise null.
                let decides = op == "||"; // the value that settles the result on its own
                let lv = ev(l, b, tr)?;
                let lb = if lv.is_null() { None } else { Some(truthy(&lv)?) };
                if lb == Some(decides) {
                    return Ok(Value::Bool(decides));
                }
                let rv = ev(r, b, tr)?;
                let rb = if rv.is_null() { None } else { Some(truthy(&rv)?) };
                return Ok(match (lb, rb) {
                    (_, Some(x)) if x == decides => Value::Bool(decides),
                    (Some(_), Some(_)) => Value::Bool(!decides),
                    _ => Value::Null,
                });
            }
            let (x, y) = (ev(l, b, tr)?, ev(r, b, tr)?);
            // Arithmetic and ordering on a missing value give a missing value.
            if (x.is_null() || y.is_null()) && op != "==" && op != "!=" {
                return Ok(Value::Null);
            }
            match op.as_str() {
                "==" => Ok(Value::Bool(equal(&x, &y))),
                "!=" => Ok(Value::Bool(!equal(&x, &y))),
                "+" if x.is_string() && y.is_string() => {
                    Ok(Value::String(format!("{}{}", x.as_str().unwrap(), y.as_str().unwrap())))
                }
                "<" | "<=" | ">" | ">=" => {
                    let o = if let (Some(a), Some(c)) = (x.as_str(), y.as_str()) {
                        a.cmp(c)
                    } else {
                        f(&x)?.partial_cmp(&f(&y)?).ok_or_else(|| ExprError("NaN comparison".into()))?
                    };
                    use std::cmp::Ordering::*;
                    Ok(Value::Bool(match op.as_str() {
                        "<" => o == Less,
                        "<=" => o != Greater,
                        ">" => o == Greater,
                        _ => o != Less,
                    }))
                }
                _ => {
                    let (a, c) = (f(&x)?, f(&y)?);
                    if (op == "/" || op == "%") && c == 0.0 {
                        return err("division by zero");
                    }
                    Ok(num(match op.as_str() {
                        "+" => a + c,
                        "-" => a - c,
                        "*" => a * c,
                        "/" => a / c,
                        _ => a % c,
                    }))
                }
            }
        }
        Kind::Call(name, args) if name == "if" => {
            // lazy: only the branch that is chosen is worked out
            if args.len() != 3 {
                return err("if() takes 3 arguments");
            }
            let pick = if ev(&args[0], b, tr)? == Value::Bool(true) { &args[1] } else { &args[2] };
            ev(pick, b, tr)
        }
        Kind::Call(name, args) if name == "unique_code" => {
            let target = match args.get(1).map(|a| &a.kind) {
                Some(Kind::Lit(Value::String(t))) => t.clone(),
                _ => return err("unique_code(): give the entity and field, e.g. Customer.customer_code"),
            };
            let (entity, field) = target.split_once('.').ok_or_else(|| ExprError("unique_code(): give the entity and field, e.g. Customer.customer_code".into()))?;
            let name = ev(&args[0], b, tr)?;
            let max = ev(&args[2], b, tr)?.as_f64().filter(|m| (2.0..=20.0).contains(m) && m.fract() == 0.0).ok_or_else(|| ExprError("unique_code(): the length must be a whole number from 2 to 20".into()))? as usize;
            let tries = code_candidates(name.as_str().unwrap_or(""), max);
            let Some(finder) = tr.finder else { return err("unique_code() reads other records, so it can be used only in an automation") };
            let taken = finder.taken(entity, field, &tries)?;
            match tries.into_iter().find(|c| !taken.contains(c)) {
                Some(c) => Ok(json!(c)),
                None => err(format!("unique_code(): the first {} codes for this name are all taken", CODE_TRIES)),
            }
        }
        Kind::Call(name, args) if LOOKUPS.contains(&name.as_str()) => {
            // the entity and field names were made text when it was parsed
            let name_at = |i: usize| match args.get(i).map(|a| &a.kind) {
                Some(Kind::Lit(Value::String(s))) => Ok(s.as_str()),
                _ => err(format!("{name}(): give the entity and the field by name, e.g. {name}(Contact, email, sender)")),
            };
            let (entity, field) = (name_at(0)?, name_at(1)?);
            let first = name == "first";
            let pick_at = if first { 5 } else { 3 };
            let pick = if args.len() > pick_at { Some(name_at(pick_at)?) } else { None };
            let (by, filter) = if first { (Some(name_at(3)?), Some(name_at(4)?).filter(|w| !w.is_empty())) } else { (None, None) };
            let value = ev(args.get(2).ok_or_else(|| ExprError(format!("{name}() takes 3 arguments")))?, b, tr)?;
            let Some(finder) = tr.finder else { return err(format!("{name}() reads other records, so it can be used only in an automation")) };
            finder.find(&Find { count: name == "count", entity, field, value: &value, pick, by, filter })
        }
        Kind::Call(name, args) => {
            let a: Vec<Value> = args.iter().map(|x| ev(x, b, tr)).collect::<Result<_, _>>()?;
            if let Some(v) = time::call(name, &a, b) {
                return v;
            }
            call(name, &a)
        }
    }
}

fn call(name: &str, a: &[Value]) -> Result<Value, ExprError> {
    let need = |n: usize| if a.len() == n { Ok(()) } else { err(format!("{name}() takes {n} argument(s)")) };
    let s = |i: usize| a[i].as_str().ok_or_else(|| ExprError(format!("{name}(): argument {} must be string", i + 1)));
    match name {
        "abs" => { need(1)?; Ok(num(f(&a[0])?.abs())) }
        "round" => {
            let d = if a.len() == 2 { f(&a[1])? } else { 0.0 };
            let m = 10f64.powi(d as i32);
            Ok(num((f(a.first().ok_or_else(|| ExprError("round() needs args".into()))?)? * m).round() / m))
        }
        "min" | "max" => {
            let items: Vec<&Value> = if a.len() == 1 && a[0].is_array() { a[0].as_array().unwrap().iter().collect() } else { a.iter().collect() };
            let mut best: Option<f64> = None;
            for v in items {
                let x = f(v)?;
                best = Some(match best { None => x, Some(c) => if name == "min" { c.min(x) } else { c.max(x) } });
            }
            best.map(num).ok_or_else(|| ExprError(format!("{name}() of nothing")))
        }
        "len" => {
            need(1)?;
            match &a[0] {
                Value::String(x) => Ok(json!(x.chars().count())),
                Value::Array(x) => Ok(json!(x.len())),
                Value::Object(x) => Ok(json!(x.len())),
                v => err(format!("len() of {}", kind_of(v))),
            }
        }
        "coalesce" => Ok(a.iter().find(|v| !v.is_null()).cloned().unwrap_or(Value::Null)),
        // a plain mail address (not `Name <address>`, not a list)
        "is_email" => Ok(json!(a[0].as_str().is_some_and(|x| !x.contains('<') && address(x).is_some()))),
        "labelled" => match (&a[0], &a[1], &a[2]) {
            (Value::Null, _, _) => Ok(Value::Null),
            (Value::String(text), Value::String(label), Value::Array(labels)) => {
                let labels: Vec<String> = labels.iter().filter_map(|l| l.as_str()).map(|l| l.trim().to_lowercase()).collect();
                Ok(labelled(text, label, &labels).map(|v| json!(v)).unwrap_or(Value::Null))
            }
            _ => err("labelled(text, label, labels): text, a label, and the list of the form's labels"),
        },
        // the domain of an address, lower-cased; '' for anything that is not one
        "domain" => match &a[0] {
            Value::Null => Ok(json!("")),
            Value::String(x) => Ok(json!(address(x).and_then(|t| t.split_once('@').map(|(_, d)| d.to_string())).unwrap_or_default())),
            v => err(format!("domain() of {}", kind_of(v))),
        },
        // the addresses in a list written with commas or semicolons, each once, lower-cased
        "addresses" => match &a[0] {
            Value::Null => Ok(json!([])),
            Value::String(x) => {
                let mut out: Vec<String> = vec![];
                for t in x.split([',', ';']).filter_map(address) {
                    if !out.contains(&t) {
                        out.push(t);
                    }
                }
                Ok(json!(out))
            }
            v => err(format!("addresses() of {}", kind_of(v))),
        },
        "trim" => { need(1)?; if a[0].is_null() { Ok(json!("")) } else { Ok(json!(s(0)?.trim())) } }
        "lower" => { need(1)?; Ok(json!(s(0)?.to_lowercase())) }
        "upper" => { need(1)?; Ok(json!(s(0)?.to_uppercase())) }
        "starts_with" => { need(2)?; Ok(json!(s(0)?.starts_with(s(1)?))) }
        "contains" => {
            need(2)?;
            match &a[0] {
                Value::Array(l) => Ok(json!(l.iter().any(|y| equal(&a[1], y)))),
                Value::String(x) => Ok(json!(x.contains(s(1)?))),
                v => err(format!("contains() on {}", kind_of(v))),
            }
        }
        "matches" => {
            need(2)?;
            match (&a[0], &a[1]) {
                (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                (Value::String(text), Value::String(p)) => pattern::is_match(p, text).map(Value::Bool),
                (Value::String(_), v) => err(format!("matches(): the pattern must be text, not {}", kind_of(v))),
                (v, _) => err(format!("matches(): argument 1 must be text, not {}", kind_of(v))),
            }
        }
        _ => err(format!("unknown function '{name}'")),
    }
}

/// `matches(text, pattern)`: regular expressions, each compiled once per
/// thread. The engine (`regex-lite`) never backtracks, so any pattern runs in
/// time linear in the text; patterns are also capped in length and size.
pub mod pattern {
    use super::{err, ExprError};
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// The longest pattern accepted, in characters.
    pub const MAX_LEN: usize = 500;
    /// How many compiled patterns are kept per thread before the cache starts over.
    const CACHE: usize = 256;

    type Compiled = Result<regex_lite::Regex, String>;

    thread_local! {
        static COMPILED: RefCell<HashMap<String, Compiled>> = RefCell::new(HashMap::new());
    }

    fn compile(p: &str) -> Compiled {
        if p.chars().count() > MAX_LEN {
            return Err(format!("a pattern may be at most {MAX_LEN} characters"));
        }
        if p.chars().any(char::is_control) {
            // usually a double-quoted YAML string turned `\b` into a backspace
            return Err("it contains a control character; in a double-quoted YAML string write each backslash twice (\"\\\\b\" for \\b)".to_string());
        }
        regex_lite::RegexBuilder::new(p).size_limit(1 << 18).nest_limit(64).build().map_err(|e| e.to_string())
    }

    fn with<T>(p: &str, f: impl FnOnce(&Compiled) -> T) -> T {
        COMPILED.with(|c| {
            let mut c = c.borrow_mut();
            if !c.contains_key(p) {
                if c.len() >= CACHE {
                    c.clear();
                }
                c.insert(p.to_string(), compile(p));
            }
            f(&c[p])
        })
    }

    /// Is this a pattern `matches()` accepts? For a pattern written in a rule,
    /// so the message may quote it: it is the contract's own text.
    pub fn check(p: &str) -> Result<(), ExprError> {
        with(p, |r| match r {
            Ok(_) => Ok(()),
            Err(e) => err(format!("matches(): the pattern is not valid: {}", e)),
        })
    }

    /// Does the pattern match somewhere in `text`? A pattern read from a
    /// record that is not valid is an error naming neither it nor the text.
    pub fn is_match(p: &str, text: &str) -> Result<bool, ExprError> {
        with(p, |r| match r {
            Ok(re) => Ok(re.is_match(text)),
            Err(_) => err("matches(): the pattern is not a valid pattern"),
        })
    }
}

pub mod time;
pub use time::{normalize_datetime, parse_offset, Clock, CLOCK_KEY};

#[cfg(test)]
mod tests {
    use super::*;
    fn run(s: &str) -> Value {
        eval(&parse(s).unwrap(), &json!({"deal": {"amount": 1500, "name": "Acme"}, "n": 3})).unwrap()
    }
    #[test]
    fn arithmetic_precedence() {
        assert_eq!(run("1 + 2 * 3"), json!(7));
        assert_eq!(run("(1 + 2) * 3 % 4"), json!(1));
        assert_eq!(run("-n + 10"), json!(7));
    }
    #[test]
    fn paths_and_logic() {
        assert_eq!(run("deal.amount > 1000 && n == 3"), json!(true));
        assert_eq!(run("!(n < 2) || false"), json!(true));
        assert_eq!(run("n in [1, 2, 3]"), json!(true));
        assert_eq!(run("deal.name in ['x']"), json!(false));
    }
    #[test]
    fn functions() {
        assert_eq!(run("max(1, 5, 2)"), json!(5));
        assert_eq!(run("round(2.567, 2)"), json!(2.57));
        assert_eq!(run("upper(deal.name) + \"!\""), json!("ACME!"));
        assert_eq!(run("coalesce(null, 4)"), json!(4));
        assert_eq!(run("len('abc') + abs(-2)"), json!(5));
        assert_eq!(run("contains([1,2], 2) && contains('abc','b')"), json!(true));
    }
    #[test]
    fn errors() {
        assert!(parse("1 +").is_err());
        assert!(eval(&parse("nope").unwrap(), &json!({})).is_err());
        assert!(eval(&parse("1/0").unwrap(), &json!({})).is_err());
    }
    #[test]
    fn deep_nesting_is_refused_not_a_crash() {
        // run on a small stack, like a server worker thread, so a missing
        // limit shows as an abort here rather than only in production
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(|| {
                for src in [
                    format!("{}1{}", "(".repeat(1500), ")".repeat(1500)),
                    format!("{}1{}", "[".repeat(1500), "]".repeat(1500)),
                    format!("{}1{}", "abs(".repeat(800), ")".repeat(800)),
                    format!("{}true", "!".repeat(3000)),
                    format!("{}1", "-".repeat(3000)),
                ] {
                    let e = parse(&src).unwrap_err();
                    assert!(e.0.contains("nested"), "{src:.20}: {e}");
                }
                let ok = format!("{}1{}", "(".repeat(MAX_DEPTH - 1), ")".repeat(MAX_DEPTH - 1));
                assert_eq!(eval(&parse(&ok).unwrap(), &json!({})).unwrap(), json!(1));
            })
            .unwrap()
            .join()
            .unwrap();
    }
    #[test]
    fn trace() {
        let e = parse("deal.amount * 2 > 1000").unwrap();
        let (r, t) = eval_traced(&e, &json!({"deal": {"amount": 600}}));
        assert_eq!(r.unwrap(), json!(true));
        assert_eq!(t.last().unwrap().source, "deal.amount * 2 > 1000");
        assert!(t.iter().any(|s| s.source == "deal.amount" && s.value == json!(600)));
    }

    #[test]
    fn missing_values_propagate() {
        let b = json!({"a": null, "n": 5, "t": ""});
        let r = |x: &str| eval(&parse(x).unwrap(), &b).unwrap();
        assert_eq!(r("a > 0"), Value::Null);
        assert_eq!(r("a * n"), Value::Null);
        assert_eq!(r("a > 0 || n > 1"), json!(true));
        assert_eq!(r("a > 0 && n > 9"), json!(false));
        assert_eq!(r("a > 0 && n > 1"), Value::Null);
        assert_eq!(r("!(a > 0)"), Value::Null);
        assert_eq!(r("a == null"), json!(true));
        assert_eq!(r("t != ''"), json!(false));
        assert_eq!(r("trim('  x ') == 'x' && trim(a) == ''"), json!(true));
    }

    #[test]
    fn a_path_reads_through_links_and_errors_never_echo_a_value() {
        let b = json!({"customer": "c1", "user": {"name": "sam"}, "$links": {
            "customer": {"credit_limit": 500, "region": "r1", "name": "Acme"},
            "customer.region": {"code": "KL"}}});
        let r = |x: &str| eval(&parse(x).unwrap(), &b);
        assert_eq!(r("customer.credit_limit").unwrap(), json!(500));
        assert_eq!(r("customer.region.code").unwrap(), json!("KL"));
        assert_eq!(r("customer").unwrap(), json!("c1"), "the field itself is still the id");
        assert_eq!(r("user.name").unwrap(), json!("sam"), "not a link: read as before");
        assert!(r("customer.nope").is_err());
        let e = r("customer.name * 2").unwrap_err().0;
        assert!(!e.contains("Acme") && e.contains("text"), "{e}");
        assert_eq!(paths(&parse("a.b > c && a.b < d.e.f").unwrap()), vec![vec!["a", "b"], vec!["c"], vec!["d", "e", "f"]]);
    }

    #[test]
    fn matches_finds_a_pattern_on_word_boundaries() {
        let b = json!({"a": "Acme Sdn. Bhd.", "b": "Berhad Holdings", "c": "Hasdn Bhd Trading", "d": "ACME SDN BHD", "e": "Shubhda", "n": null, "x": 5, "p": "["});
        let r = |x: &str| eval(&parse(x).unwrap(), &b);
        // the backslash stays in the string, so `\b` and `\s` reach the pattern
        let rule = r"matches(lower(NAME), '\b(sdn\.?\s*bhd|berhad)\b')";
        assert_eq!(r(&rule.replace("NAME", "a")).unwrap(), json!(true));
        assert_eq!(r(&rule.replace("NAME", "b")).unwrap(), json!(true));
        assert_eq!(r(&rule.replace("NAME", "c")).unwrap(), json!(false), "`hasdn` is not the word `sdn`");
        assert_eq!(r(&rule.replace("NAME", "e")).unwrap(), json!(false), "`bhd` inside a word does not count");
        assert_eq!(r(r"matches(d, '(?i)\bsdn\s+bhd\b')").unwrap(), json!(true), "(?i) ignores case");
        assert_eq!(r(r"matches(d, '\bsdn\s+bhd\b')").unwrap(), json!(false));
        assert_eq!(r("matches(n, 'x')").unwrap(), Value::Null, "no value, no answer");
        assert!(r("matches(x, 'x')").is_err());
        // a pattern from a record that is not valid: an error that does not echo it
        let e = r("matches(a, p)").unwrap_err().0;
        assert!(!e.contains('[') && !e.contains("Acme"), "{e}");
        // quotes and backslashes still escape
        assert_eq!(r(r"'it\'s' + '\\'").unwrap(), json!("it's\\"));
        // a line break and a tab
        assert_eq!(r(r"'Hi\n\nBest regards,\tJoey'").unwrap(), json!("Hi\n\nBest regards,\tJoey"));
    }

    #[test]
    fn a_bad_pattern_in_a_rule_is_refused_when_it_parses() {
        assert!(parse("matches(a, '(unclosed')").unwrap_err().0.contains("not valid"));
        assert!(parse(&format!("matches(a, '{}')", "x".repeat(501))).unwrap_err().0.contains("at most 500"));
        assert!(parse("matches(a, '\u{8}sdn')").unwrap_err().0.contains("control character"));
        assert!(parse("matches(a)").unwrap_err().0.contains("takes 2 arguments"));
        assert!(parse("matches(a, b)").is_ok(), "a pattern from a field is checked when it is used");
        // a pattern that would backtrack badly elsewhere runs in linear time here
        let t = format!("{}!", "a".repeat(20_000));
        let v = eval(&parse("matches(t, '^(a+)+$')").unwrap(), &json!({"t": t})).unwrap();
        assert_eq!(v, json!(false));
    }

    #[test]
    fn the_largest_patterns_on_long_text_stay_fast_or_are_refused() {
        // measured: at most ~0.3 s on 120 KB of text (time grows with the text, never explodes)
        let text = format!("{}!", "ab ".repeat(40_000));
        for p in [r"(a|b|\s){1,100}x", r"((a|b)+\s*){1,50}!$", r"(?i)(\w{1,20}\s*){1,30}z", r"(.*.*.*.*.*.*.*.*){1,10}z", r"((((a{1,10}){1,10}){1,10}){1,10})"] {
            let t = std::time::Instant::now();
            let _ = eval(&parse("matches(t, p)").unwrap(), &json!({"t": text, "p": p}));
            assert!(t.elapsed() < std::time::Duration::from_secs(5), "{p} took {:?}", t.elapsed());
        }
        assert!(parse(r"matches(t, '((((a{1,10}){1,10}){1,10}){1,10})')").unwrap_err().0.contains("not valid"), "too large once compiled");
    }

    #[test]
    fn domain_and_addresses_read_mail_addresses() {
        let r = |x: &str| eval(&parse(x).unwrap(), &json!({"n": null, "x": 5}));
        assert_eq!(r("domain('Ana@Acme.COM')").unwrap(), json!("acme.com"));
        assert_eq!(r("domain(' Ana Lee <ana@mail.acme.com> ')").unwrap(), json!("mail.acme.com"));
        assert_eq!(r("domain('\"Lee, Ana\" <ana@acme.com>')").unwrap(), json!("acme.com"));
        for bad in ["ana", "ana@", "@acme.com", "ana@acme", "ana@.com", "ana@acme.", "ana@@acme.com", "a b@acme.com", "ana@acme..com", "", "<>"] {
            assert_eq!(r(&format!("domain('{bad}')")).unwrap(), json!(""), "{bad}");
        }
        assert_eq!(r("domain(n)").unwrap(), json!(""));
        assert!(r("domain(x)").is_err());
        assert_eq!(r("addresses('a@x.com, B <B@Y.com>; not one,, a@x.com ;c@z.org')").unwrap(), json!(["a@x.com", "b@y.com", "c@z.org"]));
        assert_eq!(r("addresses('')").unwrap(), json!([]));
        assert_eq!(r("addresses(n)").unwrap(), json!([]));
        assert_eq!(r("len(addresses('nobody, @x.com'))").unwrap(), json!(0));
        assert!(parse("domain()").unwrap_err().0.contains("takes 1 argument"));
    }

    struct Book;
    impl Finder for Book {
        fn find(&self, q: &Find) -> Result<Value, ExprError> {
            Ok(json!(format!("{}:{}:{}:{}:{}", q.count, q.entity, q.field, q.value, q.pick.unwrap_or("-"))))
        }
        fn taken(&self, _: &str, _: &str, values: &[String]) -> Result<Vec<String>, ExprError> {
            Ok(values.iter().filter(|v| ["AT", "AT2", "XX"].contains(&v.as_str())).cloned().collect())
        }
    }

    #[test]
    fn labelled_reads_a_value_under_its_label() {
        let body = "Name\nDana Example\n\nEmail\n  dana@example.test  \nCompany\nPlanned use\nexploring\nMessage\nA visitor shared their Name and Company";
        let b = json!({"body": body, "n": null});
        let l = "['Name', 'Email', 'Company', 'Phone', 'Planned use', 'Message']";
        let r = |label: &str| eval(&parse(&format!("labelled(body, '{label}', {l})")).unwrap(), &b).unwrap();
        assert_eq!(r("Name"), json!("Dana Example"));
        assert_eq!(r("Email"), json!("dana@example.test"), "spaces around a value go");
        assert_eq!(r("Company"), Value::Null, "empty: the next line is the next label");
        assert_eq!(r("Phone"), Value::Null, "not there");
        assert_eq!(r("  planned USE "), json!("exploring"), "case and spaces of the label");
        assert_eq!(r("Message"), json!("A visitor shared their Name and Company"), "the last label");
        assert_eq!(r("Visitor"), Value::Null, "a word inside a longer line is not a label");
        let last = json!({"body": "Name\nDana\nMessage\n"});
        assert_eq!(eval(&parse(&format!("labelled(body, 'Message', {l})")).unwrap(), &last).unwrap(), Value::Null, "the text ends");
        let twice = json!({"body": "Name\nFirst\nName\nSecond"});
        assert_eq!(eval(&parse(&format!("labelled(body, 'Name', {l})")).unwrap(), &twice).unwrap(), json!("First"), "only the first counts");
        assert_eq!(eval(&parse(&format!("labelled(n, 'Name', {l})")).unwrap(), &b).unwrap(), Value::Null);
        assert!(eval(&parse("labelled(body, 'Name', 'Name')").unwrap(), &b).is_err(), "the labels are a list");
    }

    #[test]
    fn is_email_is_one_plain_address() {
        let r = |x: &str| eval(&parse(&format!("is_email({x})")).unwrap(), &json!({})).unwrap();
        assert_eq!(r("'dana@example.test'"), json!(true));
        assert_eq!(r("' Dana@Example.test '"), json!(true));
        for bad in ["'dana'", "'dana@example'", "'Dana <dana@example.test>'", "'a@b.test, c@d.test'", "''", "null", "5"] {
            assert_eq!(r(bad), json!(false), "{bad}");
        }
    }

    #[test]
    fn exact_codes_are_always_the_length_and_leave_off_legal_words() {
        let drop: Vec<String> = ["SDN", "BHD", "BERHAD"].iter().map(|s| s.to_string()).collect();
        let c = |n: &str, len: usize| exact_code_candidates(n, len, &drop);
        assert_eq!(c("Silvindle Kestrel Nook Sdn Bhd", 3)[0], "SKN");
        assert_eq!(c("Silvindle Junewick Sdn. Bhd.", 3)[0], "SJI", "two initials: more of the first word");
        assert_eq!(c("Calvindle", 3)[0], "CAL");
        assert_eq!(c("PRAVINDLE HOLLOWBRIDGE BERHAD", 3)[0], "PHR");
        assert_eq!(c("Berhad", 3)[0], "BER", "a name that is only a legal word keeps it");
        assert_eq!(c("Tavindell Arc Research Institute of Applied Studies (TARI)", 3)[0], "TAR", "initials, cut to the length");
        assert_eq!(c("3Q", 3)[0], "3QX", "too few letters: X fills the rest");
        assert_eq!(c("A", 3)[0], "AXX");
        assert_eq!(c("星绒岬商行", 3)[0], "XXX");
        assert_eq!(c("Aqz", 4)[0], "AQZX");
        assert_eq!(&c("Calvindle", 3)[1..3], ["CA2", "CA3"]);
        assert_eq!(c("Calvindle", 3)[9], "C10");
        assert!(c("Calvindle", 3).iter().all(|x| x.len() == 3));
        assert_eq!(c("Calvindle", 2).len(), 9, "at 2 long: CA, then C2 to C9");
        assert_eq!(c("Acmewisp Ternwharf", 5)[0], "ATCME");
    }

    #[test]
    fn unique_code_comes_from_the_name_and_skips_codes_taken() {
        let c = |n: &str, max: usize| code_candidates(n, max);
        assert_eq!(c("Acme", 6)[0], "AC", "one word: its first letters, at least 2");
        assert_eq!(c("Dana Example", 6)[0], "DE");
        assert_eq!(c("Tan Ah Kow Trading Sdn Bhd Malaysia", 6)[0], "TAKTSB", "initials, at most the length");
        assert_eq!(c("3M company", 6)[0], "3C");
        assert_eq!(c("A", 6)[0], "XX", "too few letters: the fixed code");
        assert_eq!(c("陈氏贸易", 6)[0], "XX", "no Latin letters: the same");
        assert_eq!(c("", 6)[0], "XX");
        assert_eq!(c("陈 Trading", 6)[0], "TR");
        assert_eq!(&c("Tan Ah Kow Trading Sdn Bhd", 6)[1..3], ["TAKTS2", "TAKTS3"], "cut short to fit the number");
        assert_eq!(c("Acme", 3)[9], "A10");
        assert_eq!(c("Acme", 6), c("Acme", 6), "the same name, the same codes");
        let b = json!({"a": "Acme Trading", "z": "Zeta Trading", "cn": "陈氏贸易"});
        let r = |x: &str| eval_with(&parse(x).unwrap(), &b, &Book);
        assert_eq!(r("unique_code(z, Customer.customer_code, 6)").unwrap(), json!("ZT"));
        assert_eq!(r("unique_code(a, Customer.customer_code, 6)").unwrap(), json!("AT3"), "AT and AT2 are taken");
        assert_eq!(r("unique_code(cn, Customer.customer_code, 6)").unwrap(), json!("XX2"));
        assert!(r("unique_code(a, Customer.customer_code, 1)").is_err());
        assert!(parse("unique_code(a, customer_code, 6)").is_err());
        assert!(eval(&parse("unique_code(a, Customer.customer_code, 6)").unwrap(), &b).unwrap_err().0.contains("only in an automation"));
        assert_eq!(finds(&parse("unique_code(a, Customer.customer_code, 6)").unwrap())[0].1, "Customer");
    }

    #[test]
    fn find_and_count_name_an_entity_and_a_field_and_ask_the_host() {
        let b = json!({"sender": "a@x.com"});
        let r = |x: &str| eval_with(&parse(x).unwrap(), &b, &Book).unwrap();
        assert_eq!(r("find(Contact, email, sender)"), json!("false:Contact:email:\"a@x.com\":-"));
        assert_eq!(r("find(Contact, email, sender).customer"), json!("false:Contact:email:\"a@x.com\":customer"));
        assert_eq!(r("count('Contact', 'email', lower(sender))"), json!("true:Contact:email:\"a@x.com\":-"));
        // the names are not fields of the record
        let e = parse("find(Contact, email, sender).customer == null").unwrap();
        assert_eq!(references(&e).0, vec!["sender"]);
        assert_eq!(paths(&e), vec![vec!["sender"]]);
        assert_eq!(finds(&e), vec![("find".to_string(), "Contact".to_string(), "email".to_string(), Some("customer".to_string()))]);
        assert!(!FUNCTIONS.contains(&"find"), "only automations provide it");
        assert!(eval(&e, &b).unwrap_err().0.contains("only in an automation"));
        assert!(parse("find(Contact.x, email, sender)").unwrap_err().0.contains("must be the name of an entity"));
        assert!(parse("find(Contact, email, sender).a.b").unwrap_err().0.contains("one field"));
        assert!(parse("count(Contact, email, sender).a").is_err());
    }

    #[test]
    fn lists_what_it_references() {
        let (f, c) = references(&parse("status != 'Done' || len(trim(note.text)) > 0").unwrap());
        assert_eq!(f, vec!["status", "note"]);
        assert_eq!(c, vec!["len", "trim"]);
        assert!(c.iter().all(|x| FUNCTIONS.contains(&x.as_str())));
    }
}
