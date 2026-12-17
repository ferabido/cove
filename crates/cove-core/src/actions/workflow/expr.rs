//! The expression language of workflows (`${{ ... }}` and `if:`), as GitHub Actions and Gitea define it.
//!
//! Values are JSON values. Supported: the literals `null`, `true`, `false`, numbers (decimal, hexadecimal,
//! exponent) and strings in single quotes (`''` is a quote); `( )`, `!`, `< <= > >=`, `== !=`, `&&`, `||`
//! (they return an operand, as in GitHub's), property access `a.b` and `a['b']` and `a[0]`, the object
//! filter `a.*.b`, and the functions `contains`, `startsWith`, `endsWith`, `format`, `join`, `toJSON`,
//! `fromJSON` and `hashFiles` (not decidable on the server).
//!
//! Comparison follows GitHub's coercion: different types compare as numbers (null 0, true 1, a string by
//! its number, anything else NaN), strings compare without regard to case, objects and arrays are never
//! equal.
//!
//! The server knows only some contexts when it plans (`github`, `gitea`, `vars`, `inputs`, `matrix`,
//! `strategy`). A name outside the [`Env`], a status function (`success()`, `failure()`, `always()`,
//! `cancelled()`) or `hashFiles` is [`ExprError::Unavailable`]: the caller leaves the expression to the
//! runner, which knows the rest.

use std::collections::BTreeMap;

use serde_json::{Number, Value};

/// Why an expression has no value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExprError {
    /// The text is not an expression.
    #[error("syntax error: {0}")]
    Syntax(String),
    /// The expression needs something only the runner knows.
    #[error("not decidable on the server: {0}")]
    Unavailable(String),
    /// A function got arguments it cannot work with.
    #[error("{0}")]
    Value(String),
}

/// The contexts an expression sees.
#[derive(Clone, Debug, Default)]
pub struct Env {
    contexts: BTreeMap<String, Value>,
}

impl Env {
    /// No contexts.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a context (`github`, `vars`, `matrix` ...).
    #[must_use]
    pub fn with(mut self, name: &str, value: Value) -> Self {
        self.contexts.insert(name.to_ascii_lowercase(), value);
        self
    }

    /// The same contexts with `name` set.
    #[must_use]
    pub fn extended(&self, name: &str, value: Value) -> Self {
        self.clone().with(name, value)
    }
}

// ---- tokens ----

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Comma,
    Star,
    Not,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
    Minus,
}

fn tokenize(text: &str) -> Result<Vec<Tok>, ExprError> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let syntax = |m: &str| ExprError::Syntax(m.to_owned());
    while i < chars.len() {
        let c = chars[i];
        match c {
            c if c.is_whitespace() => i += 1,
            '(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            '[' => {
                out.push(Tok::LBracket);
                i += 1;
            }
            ']' => {
                out.push(Tok::RBracket);
                i += 1;
            }
            ',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            '*' => {
                out.push(Tok::Star);
                i += 1;
            }
            '-' => {
                out.push(Tok::Minus);
                i += 1;
            }
            '.' if chars.get(i + 1).is_some_and(char::is_ascii_digit)
                && !matches!(out.last(), Some(Tok::Ident(_) | Tok::RBracket | Tok::RParen)) =>
            {
                let (n, next) = number(&chars, i)?;
                out.push(Tok::Num(n));
                i = next;
            }
            '.' => {
                out.push(Tok::Dot);
                i += 1;
            }
            '!' if chars.get(i + 1) == Some(&'=') => {
                out.push(Tok::Ne);
                i += 2;
            }
            '!' => {
                out.push(Tok::Not);
                i += 1;
            }
            '<' if chars.get(i + 1) == Some(&'=') => {
                out.push(Tok::Le);
                i += 2;
            }
            '<' => {
                out.push(Tok::Lt);
                i += 1;
            }
            '>' if chars.get(i + 1) == Some(&'=') => {
                out.push(Tok::Ge);
                i += 2;
            }
            '>' => {
                out.push(Tok::Gt);
                i += 1;
            }
            '=' if chars.get(i + 1) == Some(&'=') => {
                out.push(Tok::Eq);
                i += 2;
            }
            '&' if chars.get(i + 1) == Some(&'&') => {
                out.push(Tok::And);
                i += 2;
            }
            '|' if chars.get(i + 1) == Some(&'|') => {
                out.push(Tok::Or);
                i += 2;
            }
            '\'' => {
                let mut s = String::new();
                i += 1;
                loop {
                    match chars.get(i) {
                        None => return Err(syntax("unterminated string")),
                        Some('\'') if chars.get(i + 1) == Some(&'\'') => {
                            s.push('\'');
                            i += 2;
                        }
                        Some('\'') => {
                            i += 1;
                            break;
                        }
                        Some(c) => {
                            s.push(*c);
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Str(s));
            }
            c if c.is_ascii_digit() => {
                let (n, next) = number(&chars, i)?;
                out.push(Tok::Num(n));
                i = next;
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '-')
                {
                    i += 1;
                }
                out.push(Tok::Ident(chars[start..i].iter().collect()));
            }
            other => return Err(syntax(&format!("unexpected character `{other}`"))),
        }
    }
    Ok(out)
}

fn number(chars: &[char], start: usize) -> Result<(f64, usize), ExprError> {
    let mut i = start;
    if chars[i] == '0' && matches!(chars.get(i + 1), Some('x' | 'X')) {
        i += 2;
        let digits_from = i;
        while i < chars.len() && chars[i].is_ascii_hexdigit() {
            i += 1;
        }
        let text: String = chars[digits_from..i].iter().collect();
        let value =
            i64::from_str_radix(&text, 16).map_err(|_| ExprError::Syntax("bad hexadecimal number".into()))?;
        return Ok((value as f64, i));
    }
    while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
        i += 1;
    }
    if matches!(chars.get(i), Some('e' | 'E')) {
        let mut j = i + 1;
        if matches!(chars.get(j), Some('+' | '-')) {
            j += 1;
        }
        if chars.get(j).is_some_and(char::is_ascii_digit) {
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    let text: String = chars[start..i].iter().collect();
    text.parse::<f64>()
        .map(|n| (n, i))
        .map_err(|_| ExprError::Syntax(format!("bad number `{text}`")))
}

// ---- syntax tree ----

#[derive(Clone, Debug)]
enum Ast {
    Literal(Value),
    Context(String),
    Prop(Box<Ast>, String),
    Index(Box<Ast>, Box<Ast>),
    /// `.*` or `[*]`: the elements (the values of an object).
    Star(Box<Ast>),
    Not(Box<Ast>),
    Neg(Box<Ast>),
    Bin(Op, Box<Ast>, Box<Ast>),
    Call(String, Vec<Ast>),
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn eat(&mut self, tok: &Tok) -> bool {
        if self.peek() == Some(tok) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, tok: &Tok, what: &str) -> Result<(), ExprError> {
        if self.eat(tok) {
            Ok(())
        } else {
            Err(ExprError::Syntax(format!("expected {what}")))
        }
    }

    fn or(&mut self) -> Result<Ast, ExprError> {
        let mut left = self.and()?;
        while self.eat(&Tok::Or) {
            left = Ast::Bin(Op::Or, Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Ast, ExprError> {
        let mut left = self.equality()?;
        while self.eat(&Tok::And) {
            left = Ast::Bin(Op::And, Box::new(left), Box::new(self.equality()?));
        }
        Ok(left)
    }

    fn equality(&mut self) -> Result<Ast, ExprError> {
        let mut left = self.comparison()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Eq) => Op::Eq,
                Some(Tok::Ne) => Op::Ne,
                _ => return Ok(left),
            };
            self.at += 1;
            left = Ast::Bin(op, Box::new(left), Box::new(self.comparison()?));
        }
    }

    fn comparison(&mut self) -> Result<Ast, ExprError> {
        let mut left = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Lt) => Op::Lt,
                Some(Tok::Le) => Op::Le,
                Some(Tok::Gt) => Op::Gt,
                Some(Tok::Ge) => Op::Ge,
                _ => return Ok(left),
            };
            self.at += 1;
            left = Ast::Bin(op, Box::new(left), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Ast, ExprError> {
        if self.eat(&Tok::Not) {
            return Ok(Ast::Not(Box::new(self.unary()?)));
        }
        if self.eat(&Tok::Minus) {
            return Ok(Ast::Neg(Box::new(self.unary()?)));
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Ast, ExprError> {
        let mut node = self.primary()?;
        loop {
            if self.eat(&Tok::Dot) {
                match self.peek().cloned() {
                    Some(Tok::Star) => {
                        self.at += 1;
                        node = Ast::Star(Box::new(node));
                    }
                    Some(Tok::Ident(name)) => {
                        self.at += 1;
                        node = Ast::Prop(Box::new(node), name);
                    }
                    Some(Tok::Num(n)) => {
                        // `a.0`: not valid GitHub syntax, but harmless to accept as an index.
                        self.at += 1;
                        node = Ast::Index(Box::new(node), Box::new(Ast::Literal(num(n))));
                    }
                    _ => return Err(ExprError::Syntax("expected a property name after `.`".into())),
                }
            } else if self.eat(&Tok::LBracket) {
                if self.eat(&Tok::Star) {
                    node = Ast::Star(Box::new(node));
                } else {
                    let index = self.or()?;
                    node = Ast::Index(Box::new(node), Box::new(index));
                }
                self.expect(&Tok::RBracket, "`]`")?;
            } else {
                return Ok(node);
            }
        }
    }

    fn primary(&mut self) -> Result<Ast, ExprError> {
        match self.peek().cloned() {
            Some(Tok::LParen) => {
                self.at += 1;
                let inner = self.or()?;
                self.expect(&Tok::RParen, "`)`")?;
                Ok(inner)
            }
            Some(Tok::Num(n)) => {
                self.at += 1;
                Ok(Ast::Literal(num(n)))
            }
            Some(Tok::Str(s)) => {
                self.at += 1;
                Ok(Ast::Literal(Value::String(s)))
            }
            Some(Tok::Ident(name)) => {
                self.at += 1;
                match name.as_str() {
                    "true" => return Ok(Ast::Literal(Value::Bool(true))),
                    "false" => return Ok(Ast::Literal(Value::Bool(false))),
                    "null" => return Ok(Ast::Literal(Value::Null)),
                    _ => {}
                }
                if self.eat(&Tok::LParen) {
                    let mut args = Vec::new();
                    if !self.eat(&Tok::RParen) {
                        loop {
                            args.push(self.or()?);
                            if self.eat(&Tok::RParen) {
                                break;
                            }
                            self.expect(&Tok::Comma, "`,` or `)`")?;
                        }
                    }
                    Ok(Ast::Call(name.to_ascii_lowercase(), args))
                } else {
                    Ok(Ast::Context(name.to_ascii_lowercase()))
                }
            }
            _ => Err(ExprError::Syntax("expected a value".into())),
        }
    }
}

fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        Value::Number(Number::from(n as i64))
    } else {
        Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

fn parse(text: &str) -> Result<Ast, ExprError> {
    let toks = tokenize(text)?;
    if toks.is_empty() {
        return Err(ExprError::Syntax("empty expression".into()));
    }
    let mut parser = Parser { toks, at: 0 };
    let ast = parser.or()?;
    if parser.at != parser.toks.len() {
        return Err(ExprError::Syntax("unexpected text after the expression".into()));
    }
    Ok(ast)
}

// ---- values ----

/// Whether a value counts as true.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn to_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                0.0
            } else if let Some(hex) = s.strip_prefix("0x") {
                i64::from_str_radix(hex, 16).map_or(f64::NAN, |n| n as f64)
            } else {
                s.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

/// The text of a value the way `${{ }}` and `format` write it.
pub fn stringify(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => (f as i64).to_string(),
            Some(f) => f.to_string(),
            None => n.to_string(),
        },
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string_pretty(value).unwrap_or_default(),
    }
}

fn loose_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x.to_lowercase() == y.to_lowercase(),
        (Value::Number(_), Value::Number(_)) => to_number(a) == to_number(b),
        (Value::Array(_) | Value::Object(_), _) | (_, Value::Array(_) | Value::Object(_)) => false,
        _ => to_number(a) == to_number(b),
    }
}

fn compare(op: Op, a: &Value, b: &Value) -> bool {
    use std::cmp::Ordering;
    let ordering = match (a, b) {
        (Value::String(x), Value::String(y)) => Some(x.to_lowercase().cmp(&y.to_lowercase())),
        _ => to_number(a).partial_cmp(&to_number(b)),
    };
    match (op, ordering) {
        (_, None) => false,
        (Op::Lt, Some(o)) => o == Ordering::Less,
        (Op::Le, Some(o)) => o != Ordering::Greater,
        (Op::Gt, Some(o)) => o == Ordering::Greater,
        (Op::Ge, Some(o)) => o != Ordering::Less,
        _ => false,
    }
}

fn property(value: &Value, name: &str) -> Value {
    match value {
        Value::Object(map) => map
            .get(name)
            .or_else(|| {
                map.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v)
            })
            .cloned()
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn eval(ast: &Ast, env: &Env) -> Result<Value, ExprError> {
    Ok(match ast {
        Ast::Literal(v) => v.clone(),
        Ast::Context(name) => match env.contexts.get(name) {
            Some(v) => v.clone(),
            None => return Err(ExprError::Unavailable(format!("context `{name}`"))),
        },
        Ast::Prop(base, name) => {
            let base_value = eval(base, env)?;
            match base_value {
                // The properties after a `*` are read from every element.
                Value::Array(items) if is_filtered(base) => Value::Array(
                    items
                        .iter()
                        .map(|item| property(item, name))
                        .filter(|v| !v.is_null())
                        .collect(),
                ),
                other => property(&other, name),
            }
        }
        Ast::Index(base, index) => {
            let (base, index) = (eval(base, env)?, eval(index, env)?);
            match (&base, &index) {
                (Value::Array(items), n @ Value::Number(_)) => {
                    let at = to_number(n);
                    if at >= 0.0 && at.fract() == 0.0 {
                        items.get(at as usize).cloned().unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    }
                }
                (Value::Object(_), key) => property(&base, &stringify(key)),
                _ => Value::Null,
            }
        }
        Ast::Star(base) => {
            // `a.*.b`: the filter turns a collection into the array of its elements; the property accesses
            // after it are applied to every element by `Ast::Prop` below.
            match eval(base, env)? {
                Value::Array(items) => Value::Array(items),
                Value::Object(map) => Value::Array(map.into_values().collect()),
                _ => Value::Array(Vec::new()),
            }
        }
        Ast::Not(inner) => Value::Bool(!truthy(&eval(inner, env)?)),
        Ast::Neg(inner) => num(-to_number(&eval(inner, env)?)),
        Ast::Bin(Op::And, a, b) => {
            let left = eval(a, env)?;
            if truthy(&left) { eval(b, env)? } else { left }
        }
        Ast::Bin(Op::Or, a, b) => {
            let left = eval(a, env)?;
            if truthy(&left) { left } else { eval(b, env)? }
        }
        Ast::Bin(op, a, b) => {
            let (x, y) = (eval(a, env)?, eval(b, env)?);
            Value::Bool(match op {
                Op::Eq => loose_eq(&x, &y),
                Op::Ne => !loose_eq(&x, &y),
                _ => compare(*op, &x, &y),
            })
        }
        Ast::Call(name, args) => call(name, args, env)?,
    })
}

fn is_filtered(ast: &Ast) -> bool {
    match ast {
        Ast::Star(_) => true,
        Ast::Prop(base, _) | Ast::Index(base, _) => is_filtered(base),
        _ => false,
    }
}

fn call(name: &str, args: &[Ast], env: &Env) -> Result<Value, ExprError> {
    let values = args.iter().map(|a| eval(a, env)).collect::<Result<Vec<_>, _>>();
    let arity = |n: std::ops::RangeInclusive<usize>| {
        if n.contains(&args.len()) {
            Ok(())
        } else {
            Err(ExprError::Syntax(format!(
                "wrong number of arguments for `{name}`"
            )))
        }
    };
    match name {
        "success" | "failure" | "always" | "cancelled" => {
            return Err(ExprError::Unavailable(format!("status function `{name}()`")));
        }
        "hashfiles" => return Err(ExprError::Unavailable("`hashFiles` reads the workspace".into())),
        "contains" => {
            arity(2..=2)?;
            let v = values?;
            return Ok(Value::Bool(match &v[0] {
                Value::Array(items) => items.iter().any(|i| loose_eq(i, &v[1])),
                other => stringify(other)
                    .to_lowercase()
                    .contains(&stringify(&v[1]).to_lowercase()),
            }));
        }
        "startswith" => {
            arity(2..=2)?;
            let v = values?;
            return Ok(Value::Bool(
                stringify(&v[0])
                    .to_lowercase()
                    .starts_with(&stringify(&v[1]).to_lowercase()),
            ));
        }
        "endswith" => {
            arity(2..=2)?;
            let v = values?;
            return Ok(Value::Bool(
                stringify(&v[0])
                    .to_lowercase()
                    .ends_with(&stringify(&v[1]).to_lowercase()),
            ));
        }
        "format" => {
            arity(1..=64)?;
            let v = values?;
            return format_text(&stringify(&v[0]), &v[1..]).map(Value::String);
        }
        "join" => {
            arity(1..=2)?;
            let v = values?;
            let sep = v.get(1).map_or_else(|| ",".to_owned(), stringify);
            return Ok(Value::String(match &v[0] {
                Value::Array(items) => items.iter().map(stringify).collect::<Vec<_>>().join(&sep),
                other => stringify(other),
            }));
        }
        "tojson" => {
            arity(1..=1)?;
            let v = values?;
            return Ok(Value::String(
                serde_json::to_string_pretty(&v[0]).map_err(|e| ExprError::Value(e.to_string()))?,
            ));
        }
        "fromjson" => {
            arity(1..=1)?;
            let v = values?;
            return serde_json::from_str(&stringify(&v[0]))
                .map_err(|e| ExprError::Value(format!("fromJSON: {e}")));
        }
        _ => {}
    }
    Err(ExprError::Syntax(format!("unknown function `{name}`")))
}

fn format_text(template: &str, args: &[Value]) -> Result<String, ExprError> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '{' if chars.get(i + 1) == Some(&'{') => {
                out.push('{');
                i += 2;
            }
            '}' if chars.get(i + 1) == Some(&'}') => {
                out.push('}');
                i += 2;
            }
            '{' => {
                let end = chars[i..]
                    .iter()
                    .position(|c| *c == '}')
                    .ok_or_else(|| ExprError::Value("format: unclosed `{`".into()))?;
                let index: usize = chars[i + 1..i + end]
                    .iter()
                    .collect::<String>()
                    .parse()
                    .map_err(|_| ExprError::Value("format: bad placeholder".into()))?;
                let arg = args
                    .get(index)
                    .ok_or_else(|| ExprError::Value("format: placeholder without argument".into()))?;
                out.push_str(&stringify(arg));
                i += end + 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Evaluates an expression (without the `${{ }}`).
pub fn evaluate(text: &str, env: &Env) -> Result<Value, ExprError> {
    eval(&parse(text)?, env)
}

/// The expression of an `if:` text: `${{ expr }}` or the bare expression.
fn condition_text(text: &str) -> &str {
    let t = text.trim();
    t.strip_prefix("${{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .map_or(t, str::trim)
}

/// Evaluates an `if:` condition. An empty condition is true.
pub fn condition(text: &str, env: &Env) -> Result<bool, ExprError> {
    let text = condition_text(text);
    if text.is_empty() {
        return Ok(true);
    }
    Ok(truthy(&evaluate(text, env)?))
}

/// Finds the `${{ ... }}` parts of a string: `(start, end, expression)` over the byte positions of the
/// whole `${{ ... }}`.
fn parts(text: &str) -> Vec<(usize, usize, &str)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(start) = text[from..].find("${{") {
        let start = from + start;
        // The closing `}}` outside of a single-quoted string.
        let bytes = text.as_bytes();
        let mut i = start + 3;
        let mut quoted = false;
        let mut end = None;
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => quoted = !quoted,
                b'}' if !quoted && bytes.get(i + 1) == Some(&b'}') => {
                    end = Some(i + 2);
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        let Some(end) = end else { break };
        found.push((start, end, text[start + 3..end - 2].trim()));
        from = end;
    }
    found
}

/// Whether a string holds an expression.
pub fn has_expression(text: &str) -> bool {
    text.contains("${{")
}

/// Replaces every `${{ expr }}` of a string by its value as text. A string that is exactly one expression
/// keeps the type of the value (see [`interpolate_value`]).
pub fn interpolate(text: &str, env: &Env) -> Result<String, ExprError> {
    let mut out = String::new();
    let mut last = 0;
    for (start, end, expr) in parts(text) {
        out.push_str(&text[last..start]);
        out.push_str(&stringify(&evaluate(expr, env)?));
        last = end;
    }
    out.push_str(&text[last..]);
    Ok(out)
}

/// Like [`interpolate`], but a string that is exactly `${{ expr }}` gives the value itself.
pub fn interpolate_value(text: &str, env: &Env) -> Result<Value, ExprError> {
    let found = parts(text);
    if let [(0, end, expr)] = found.as_slice()
        && *end == text.trim_end().len()
    {
        return evaluate(expr, env);
    }
    interpolate(text, env).map(Value::String)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn env() -> Env {
        Env::new()
            .with(
                "github",
                json!({"event_name": "push", "ref": "refs/heads/main", "ref_name": "main",
                       "event": {"commits": [{"message": "one"}, {"message": "two"}], "n": 3},
                       "actor": "Alice"}),
            )
            .with("vars", json!({"MODE": "fast"}))
            .with("matrix", json!({"os": "linux", "node": 18}))
    }

    fn ev(text: &str) -> Value {
        evaluate(text, &env()).unwrap()
    }

    #[test]
    fn literals_and_operators() {
        assert_eq!(ev("1"), json!(1));
        assert_eq!(ev("'it''s'"), json!("it's"));
        assert_eq!(ev("0x10"), json!(16));
        assert_eq!(ev("1.5e1"), json!(15));
        assert_eq!(ev("-2"), json!(-2));
        assert_eq!(ev("null"), Value::Null);
        assert_eq!(ev("true && 'a'"), json!("a"));
        assert_eq!(ev("false || 'b'"), json!("b"));
        assert_eq!(ev("'' || 'c'"), json!("c"));
        assert_eq!(ev("!true"), json!(false));
        assert_eq!(ev("1 < 2 && 2 <= 2 && 3 > 2 && 3 >= 3"), json!(true));
        assert_eq!(ev("!(1 == 2)"), json!(true));
    }

    #[test]
    fn comparison_coerces_like_github() {
        assert_eq!(ev("'ABC' == 'abc'"), json!(true), "strings ignore case");
        assert_eq!(ev("1 == '1'"), json!(true));
        assert_eq!(ev("true == 1"), json!(true));
        assert_eq!(ev("null == 0"), json!(true));
        assert_eq!(ev("null == ''"), json!(true));
        assert_eq!(ev("'a' == 1"), json!(false), "NaN equals nothing");
        assert_eq!(ev("'a' < 'B'"), json!(true));
        assert_eq!(ev("github.event.commits == github.event.commits"), json!(false));
    }

    #[test]
    fn contexts_properties_and_filters() {
        assert_eq!(ev("github.event_name == 'push'"), json!(true));
        assert_eq!(ev("github['ref_name']"), json!("main"));
        assert_eq!(ev("GITHUB.Event_Name"), json!("push"), "names ignore case");
        assert_eq!(ev("github.missing.deeper"), Value::Null);
        assert_eq!(ev("github.event.commits[1].message"), json!("two"));
        assert_eq!(ev("github.event.commits.*.message"), json!(["one", "two"]));
        assert_eq!(ev("matrix.node >= 16"), json!(true));
        assert_eq!(ev("vars.MODE == 'fast'"), json!(true));
    }

    #[test]
    fn functions() {
        assert_eq!(ev("contains('Hello World', 'world')"), json!(true));
        assert_eq!(ev("contains(github.event.commits.*.message, 'two')"), json!(true));
        assert_eq!(ev("startsWith(github.ref, 'refs/heads/')"), json!(true));
        assert_eq!(ev("endsWith(github.ref, '/MAIN')"), json!(true));
        assert_eq!(ev("format('{0}-{1}-{{x}}', 'a', 2)"), json!("a-2-{x}"));
        assert_eq!(ev("join(github.event.commits.*.message, '+')"), json!("one+two"));
        assert_eq!(ev("join(github.event.commits.*.message)"), json!("one,two"));
        assert_eq!(ev("fromJSON('{\"a\": [1, 2]}').a[1]"), json!(2));
        assert_eq!(ev("fromJSON('[1,2]')[0]"), json!(1));
        assert_eq!(ev("toJSON(matrix.os)"), json!("\"linux\""));
        assert!(matches!(
            evaluate("fromJSON('{')", &env()),
            Err(ExprError::Value(_))
        ));
    }

    #[test]
    fn what_only_the_runner_knows_is_unavailable() {
        for text in [
            "success()",
            "failure()",
            "always()",
            "cancelled()",
            "needs.a.result",
            "hashFiles('**')",
            "steps.x.outputs.y",
            "secrets.A",
            "runner.os",
        ] {
            assert!(
                matches!(evaluate(text, &env()), Err(ExprError::Unavailable(_))),
                "{text}"
            );
        }
        assert!(matches!(evaluate("github.", &env()), Err(ExprError::Syntax(_))));
        assert!(matches!(evaluate("nofunc(1)", &env()), Err(ExprError::Syntax(_))));
        assert!(matches!(evaluate("1 2", &env()), Err(ExprError::Syntax(_))));
        assert!(matches!(evaluate("'x", &env()), Err(ExprError::Syntax(_))));
        assert!(matches!(
            evaluate("contains('a')", &env()),
            Err(ExprError::Syntax(_))
        ));
    }

    #[test]
    fn conditions_and_interpolation() {
        assert!(condition("", &env()).unwrap());
        assert!(condition("${{ github.event_name == 'push' }}", &env()).unwrap());
        assert!(
            condition("github.event_name != 'push'", &env())
                .map(|b| !b)
                .unwrap()
        );
        assert_eq!(
            interpolate(
                "os=${{ matrix.os }} n=${{matrix.node}} {${{ vars.MODE }}}",
                &env()
            )
            .unwrap(),
            "os=linux n=18 {fast}"
        );
        assert_eq!(interpolate("no expression", &env()).unwrap(), "no expression");
        assert_eq!(interpolate("${{ format('}}') }}x", &env()).unwrap(), "}x");
        assert_eq!(
            interpolate_value("${{ fromJSON('[1,2]') }}", &env()).unwrap(),
            json!([1, 2])
        );
        assert_eq!(interpolate_value("a ${{ 1 }}", &env()).unwrap(), json!("a 1"));
        assert_eq!(interpolate("${{ '}}' }}", &env()).unwrap(), "}}");
    }
}
