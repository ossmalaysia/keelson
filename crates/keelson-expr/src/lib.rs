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
                // `\'`, `\"` and `\\` stand for the character; any other backslash
                // is kept, so a pattern such as '\b' reaches matches() whole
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
}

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
    fn or(&mut self) -> Result<Expr, ExprError> {
        self.bin_level(&["||"], Self::and)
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
            let e = self.unary()?;
            return Ok(self.mk(Kind::Not(Box::new(e)), s));
        }
        if self.peek_op("-") {
            self.i += 1;
            let e = self.unary()?;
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

/// Every function the language provides.
pub const FUNCTIONS: [&str; 20] = [
    "abs", "round", "min", "max", "len", "coalesce", "trim", "lower", "upper", "starts_with", "contains", "matches",
    "if", "today", "now", "days_between", "hours_between", "add_days", "add_hours", "date",
];

/// Functions whose argument count is checked when the expression is parsed,
/// so a contract with a wrong count is refused when it loads.
fn fixed_arity(name: &str) -> Option<usize> {
    match name {
        "today" | "now" => Some(0),
        "days_between" | "hours_between" | "add_days" | "add_hours" | "date" | "matches" => Some(2),
        "if" => Some(3),
        _ => None,
    }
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
    let mut p = P { src: src.chars().collect(), t, i: 0, _s: src };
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
    ev(expr, b, &mut None)
}

pub fn eval_traced(expr: &Expr, b: &Value) -> (Result<Value, ExprError>, Vec<TraceStep>) {
    let mut t = Some(vec![]);
    let r = ev(expr, b, &mut t);
    (r, t.unwrap_or_default())
}

fn ev(e: &Expr, b: &Value, tr: &mut Option<Vec<TraceStep>>) -> Result<Value, ExprError> {
    let v = ev_inner(e, b, tr)?;
    if let Some(t) = tr {
        t.push(TraceStep { source: e.text.clone(), value: v.clone() });
    }
    Ok(v)
}

fn ev_inner(e: &Expr, b: &Value, tr: &mut Option<Vec<TraceStep>>) -> Result<Value, ExprError> {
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
    fn lists_what_it_references() {
        let (f, c) = references(&parse("status != 'Done' || len(trim(note.text)) > 0").unwrap());
        assert_eq!(f, vec!["status", "note"]);
        assert_eq!(c, vec!["len", "trim"]);
        assert!(c.iter().all(|x| FUNCTIONS.contains(&x.as_str())));
    }
}
