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
                if c[i] == '\\' && i + 1 < c.len() {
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
    v.as_f64().ok_or_else(|| ExprError(format!("expected number, got {v}")))
}
fn truthy(v: &Value) -> Result<bool, ExprError> {
    v.as_bool().ok_or_else(|| ExprError(format!("expected bool, got {v}")))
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
            for k in p {
                cur = match cur.get(k) {
                    Some(v) => v,
                    None if cur.is_null() || cur.is_object() => return err(format!("unknown field '{}'", p.join("."))),
                    None => return err(format!("cannot traverse '{}'", p.join("."))),
                };
            }
            Ok(cur.clone())
        }
        Kind::List(items) => Ok(Value::Array(items.iter().map(|i| ev(i, b, tr)).collect::<Result<_, _>>()?)),
        Kind::Not(x) => Ok(Value::Bool(!truthy(&ev(x, b, tr)?)?)),
        Kind::Neg(x) => Ok(num(-f(&ev(x, b, tr)?)?)),
        Kind::In(x, l) => {
            let x = ev(x, b, tr)?;
            match ev(l, b, tr)? {
                Value::Array(a) => Ok(Value::Bool(a.iter().any(|y| equal(&x, y)))),
                v => err(format!("'in' needs a list, got {v}")),
            }
        }
        Kind::Bin(op, l, r) => {
            if op == "&&" || op == "||" {
                let lv = truthy(&ev(l, b, tr)?)?;
                if (op == "&&" && !lv) || (op == "||" && lv) {
                    return Ok(Value::Bool(lv));
                }
                return Ok(Value::Bool(truthy(&ev(r, b, tr)?)?));
            }
            let (x, y) = (ev(l, b, tr)?, ev(r, b, tr)?);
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
        Kind::Call(name, args) => {
            let a: Vec<Value> = args.iter().map(|x| ev(x, b, tr)).collect::<Result<_, _>>()?;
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
                v => err(format!("len() of {v}")),
            }
        }
        "coalesce" => Ok(a.iter().find(|v| !v.is_null()).cloned().unwrap_or(Value::Null)),
        "lower" => { need(1)?; Ok(json!(s(0)?.to_lowercase())) }
        "upper" => { need(1)?; Ok(json!(s(0)?.to_uppercase())) }
        "starts_with" => { need(2)?; Ok(json!(s(0)?.starts_with(s(1)?))) }
        "contains" => {
            need(2)?;
            match &a[0] {
                Value::Array(l) => Ok(json!(l.iter().any(|y| equal(&a[1], y)))),
                Value::String(x) => Ok(json!(x.contains(s(1)?))),
                v => err(format!("contains() on {v}")),
            }
        }
        _ => err(format!("unknown function '{name}'")),
    }
}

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
}
