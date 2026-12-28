//! The small language a diagram's conditions and numbers are written in:
//! `signed_in and agent == 'codex'`, `1000 / window`, `retries < 3 ? 1 : 0`.
//!
//! It can only work something out from the diagram's own controls and values.
//! There are no loops, no calls to anything outside, and no way to fail once
//! a formula has been checked, so a diagram from someone else's repository is
//! safe to run.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The longest formula, in characters.
pub const MAX_FORMULA: usize = 160;

/// What a control is set to, or a formula works out to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Switch(bool),
    Number(f64),
    Text(String),
}

impl Value {
    pub fn is_on(&self) -> bool {
        *self == Value::Switch(true)
    }

    /// Not a number for anything that isn't one.
    pub fn number(&self) -> f64 {
        match self {
            Value::Number(number) => *number,
            _ => f64::NAN,
        }
    }
}

/// What sort of value something is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Switch,
    Number,
    /// One of these.
    Choice(Vec<String>),
    /// Text written in the formula itself.
    Text(String),
}

impl Kind {
    fn name(&self) -> &'static str {
        match self {
            Kind::Switch => "yes or no",
            Kind::Number => "a number",
            Kind::Choice(_) => "a choice",
            Kind::Text(_) => "text",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Or,
    And,
    Equal,
    Differs,
    Less,
    AtMost,
    More,
    AtLeast,
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
}

impl Op {
    /// How tightly it binds: higher is tighter.
    fn strength(self) -> u8 {
        match self {
            Op::Or => 1,
            Op::And => 2,
            Op::Equal | Op::Differs | Op::Less | Op::AtMost | Op::More | Op::AtLeast => 3,
            Op::Add | Op::Subtract => 4,
            Op::Multiply | Op::Divide | Op::Remainder => 5,
        }
    }
}

/// The functions there are, and how many numbers each takes.
const FUNCTIONS: &[(&str, usize)] = &[
    ("min", 2),
    ("max", 2),
    ("pow", 2),
    ("round", 1),
    ("floor", 1),
    ("ceil", 1),
    ("abs", 1),
    ("sqrt", 1),
    ("log", 1),
];

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Value(Value),
    Name(String),
    Not(Box<Expr>),
    Negative(Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(&'static str, Vec<Expr>),
}

/// A formula that reads right. [`Formula::kind`] says whether it makes sense.
#[derive(Clone, Debug, PartialEq)]
pub struct Formula(Expr);

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64),
    Text(String),
    Word(String),
    Sign(&'static str),
}

/// Longer signs first, so `<=` isn't read as `<`.
const SIGNS: &[&str] = &[
    "==", "!=", "<=", ">=", "&&", "||", "<", ">", "+", "-", "*", "/", "%", "(", ")", ",", "?", ":",
    "!",
];

fn tokens(text: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut rest = text.trim_start();
    while let Some(first) = rest.chars().next() {
        let taken = if first.is_ascii_digit() || first == '.' {
            let end = rest
                .find(|c: char| !c.is_ascii_digit() && c != '.')
                .unwrap_or(rest.len());
            let number = rest[..end]
                .parse()
                .map_err(|_| format!("\"{}\" isn't a number", &rest[..end]))?;
            tokens.push(Token::Number(number));
            end
        } else if first.is_ascii_alphabetic() || first == '_' {
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            tokens.push(Token::Word(rest[..end].to_string()));
            end
        } else if first == '\'' || first == '"' {
            let end = rest[1..]
                .find(first)
                .ok_or_else(|| "a quote isn't closed".to_string())?;
            tokens.push(Token::Text(rest[1..1 + end].to_string()));
            end + 2
        } else if let Some(sign) = SIGNS.iter().find(|sign| rest.starts_with(**sign)) {
            tokens.push(Token::Sign(sign));
            sign.len()
        } else {
            return Err(format!("it can't have \"{first}\" in it"));
        };
        rest = rest[taken..].trim_start();
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn take(&mut self, sign: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Sign(next)) if *next == sign);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, sign: &str) -> Result<(), String> {
        if self.take(sign) {
            Ok(())
        } else {
            Err(format!("a \"{sign}\" is missing"))
        }
    }

    fn whole(&mut self) -> Result<Expr, String> {
        let condition = self.binary(1)?;
        if !self.take("?") {
            return Ok(condition);
        }
        let yes = self.whole()?;
        self.expect(":")?;
        let no = self.whole()?;
        Ok(Expr::If(condition.into(), yes.into(), no.into()))
    }

    fn operator(&self) -> Option<Op> {
        Some(match self.peek()? {
            Token::Word(word) if word == "or" => Op::Or,
            Token::Word(word) if word == "and" => Op::And,
            Token::Sign(sign) => match *sign {
                "||" => Op::Or,
                "&&" => Op::And,
                "==" => Op::Equal,
                "!=" => Op::Differs,
                "<" => Op::Less,
                "<=" => Op::AtMost,
                ">" => Op::More,
                ">=" => Op::AtLeast,
                "+" => Op::Add,
                "-" => Op::Subtract,
                "*" => Op::Multiply,
                "/" => Op::Divide,
                "%" => Op::Remainder,
                _ => return None,
            },
            _ => return None,
        })
    }

    fn binary(&mut self, weakest: u8) -> Result<Expr, String> {
        let mut left = self.single()?;
        while let Some(op) = self.operator().filter(|op| op.strength() >= weakest) {
            self.at += 1;
            let right = self.binary(op.strength() + 1)?;
            left = Expr::Binary(op, left.into(), right.into());
        }
        Ok(left)
    }

    fn single(&mut self) -> Result<Expr, String> {
        if self.take("!") {
            return Ok(Expr::Not(self.single()?.into()));
        }
        if self.take("-") {
            return Ok(Expr::Negative(self.single()?.into()));
        }
        if self.take("(") {
            let inner = self.whole()?;
            self.expect(")")?;
            return Ok(inner);
        }
        let token = self.peek().cloned().ok_or("it stops too soon")?;
        self.at += 1;
        match token {
            Token::Number(number) => Ok(Expr::Value(Value::Number(number))),
            Token::Text(text) => Ok(Expr::Value(Value::Text(text))),
            Token::Sign(sign) => Err(format!("\"{sign}\" is out of place")),
            Token::Word(word) => match word.as_str() {
                "true" => Ok(Expr::Value(Value::Switch(true))),
                "false" => Ok(Expr::Value(Value::Switch(false))),
                // Looser than a comparison: `not a == b` is `not (a == b)`.
                "not" => Ok(Expr::Not(self.binary(3)?.into())),
                "and" | "or" => Err(format!("\"{word}\" is out of place")),
                _ if self.take("(") => self.call(&word),
                _ => Ok(Expr::Name(word)),
            },
        }
    }

    fn call(&mut self, name: &str) -> Result<Expr, String> {
        let (name, count) = FUNCTIONS
            .iter()
            .find(|(known, _)| *known == name)
            .copied()
            .ok_or_else(|| {
                let known: Vec<&str> = FUNCTIONS.iter().map(|(name, _)| *name).collect();
                format!("there's no {name}(); there's {}", known.join(", "))
            })?;
        let mut arguments = vec![self.whole()?];
        while self.take(",") {
            arguments.push(self.whole()?);
        }
        self.expect(")")?;
        if arguments.len() != count {
            return Err(format!("{name}() takes {count}, not {}", arguments.len()));
        }
        Ok(Expr::Call(name, arguments))
    }
}

impl Formula {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.chars().count() > MAX_FORMULA {
            return Err(format!("it's longer than {MAX_FORMULA} characters"));
        }
        let mut parser = Parser {
            tokens: tokens(text)?,
            at: 0,
        };
        if parser.tokens.is_empty() {
            return Err("it's empty".into());
        }
        let expr = parser.whole()?;
        match parser.peek() {
            None => Ok(Self(expr)),
            Some(Token::Word(word)) => Err(format!("\"{word}\" is out of place")),
            Some(_) => Err("there's something left over at the end".into()),
        }
    }

    /// The name it is, when it's nothing more.
    pub fn as_name(&self) -> Option<&str> {
        match &self.0 {
            Expr::Name(name) => Some(name),
            _ => None,
        }
    }

    /// The controls and values it uses.
    pub fn names(&self) -> BTreeSet<&str> {
        fn walk<'a>(expr: &'a Expr, names: &mut BTreeSet<&'a str>) {
            match expr {
                Expr::Value(_) => {}
                Expr::Name(name) => {
                    names.insert(name);
                }
                Expr::Not(inner) | Expr::Negative(inner) => walk(inner, names),
                Expr::Binary(_, a, b) => [a, b].into_iter().for_each(|expr| walk(expr, names)),
                Expr::If(a, b, c) => [a, b, c].into_iter().for_each(|expr| walk(expr, names)),
                Expr::Call(_, all) => all.iter().for_each(|expr| walk(expr, names)),
            }
        }
        let mut names = BTreeSet::new();
        walk(&self.0, &mut names);
        names
    }

    /// What it works out to be, or why it makes no sense. One that passes
    /// always works out.
    pub fn kind(&self, known: &dyn Fn(&str) -> Option<Kind>) -> Result<Kind, String> {
        check(&self.0, known)
    }

    pub fn value(&self, of: &dyn Fn(&str) -> Option<Value>) -> Value {
        work_out(&self.0, of)
    }
}

fn check(expr: &Expr, known: &dyn Fn(&str) -> Option<Kind>) -> Result<Kind, String> {
    let needs = |expr: &Expr, kind: Kind| -> Result<(), String> {
        let found = check(expr, known)?;
        if found == kind {
            Ok(())
        } else {
            Err(format!(
                "it needs {} where it has {}",
                kind.name(),
                found.name()
            ))
        }
    };
    match expr {
        Expr::Value(Value::Switch(_)) => Ok(Kind::Switch),
        Expr::Value(Value::Number(_)) => Ok(Kind::Number),
        Expr::Value(Value::Text(text)) => Ok(Kind::Text(text.clone())),
        Expr::Name(name) => {
            known(name).ok_or_else(|| format!("there's no control or value called {name}"))
        }
        Expr::Not(inner) => needs(inner, Kind::Switch).map(|()| Kind::Switch),
        Expr::Negative(inner) => needs(inner, Kind::Number).map(|()| Kind::Number),
        Expr::Binary(Op::And | Op::Or, a, b) => {
            needs(a, Kind::Switch)?;
            needs(b, Kind::Switch)?;
            Ok(Kind::Switch)
        }
        Expr::Binary(Op::Equal | Op::Differs, a, b) => match (check(a, known)?, check(b, known)?) {
            (Kind::Choice(options), Kind::Text(text))
            | (Kind::Text(text), Kind::Choice(options)) => {
                if options.contains(&text) {
                    Ok(Kind::Switch)
                } else {
                    Err(format!(
                        "'{text}' isn't one of the options ({})",
                        options.join(", ")
                    ))
                }
            }
            (Kind::Choice(_), Kind::Choice(_))
            | (Kind::Switch, Kind::Switch)
            | (Kind::Number, Kind::Number) => Ok(Kind::Switch),
            (a, b) => Err(format!("it compares {} with {}", a.name(), b.name())),
        },
        Expr::Binary(op, a, b) => {
            needs(a, Kind::Number)?;
            needs(b, Kind::Number)?;
            Ok(match op {
                Op::Less | Op::AtMost | Op::More | Op::AtLeast => Kind::Switch,
                _ => Kind::Number,
            })
        }
        Expr::If(condition, yes, no) => {
            needs(condition, Kind::Switch)?;
            let kind = check(yes, known)?;
            match (&kind, check(no, known)?) {
                (Kind::Number, Kind::Number) | (Kind::Switch, Kind::Switch) => Ok(kind),
                (Kind::Text(_), Kind::Text(_)) => Ok(kind),
                (a, b) => Err(format!(
                    "one side of the ? is {}, the other {}",
                    a.name(),
                    b.name()
                )),
            }
        }
        Expr::Call(_, arguments) => {
            for argument in arguments {
                needs(argument, Kind::Number)?;
            }
            Ok(Kind::Number)
        }
    }
}

fn work_out(expr: &Expr, of: &dyn Fn(&str) -> Option<Value>) -> Value {
    let on = |expr: &Expr| work_out(expr, of).is_on();
    let number = |expr: &Expr| work_out(expr, of).number();
    match expr {
        Expr::Value(value) => value.clone(),
        Expr::Name(name) => of(name).unwrap_or(Value::Number(f64::NAN)),
        Expr::Not(inner) => Value::Switch(!on(inner)),
        Expr::Negative(inner) => Value::Number(-number(inner)),
        Expr::If(condition, yes, no) => work_out(if on(condition) { yes } else { no }, of),
        Expr::Binary(op, a, b) => match op {
            Op::Or => Value::Switch(on(a) || on(b)),
            Op::And => Value::Switch(on(a) && on(b)),
            Op::Equal => Value::Switch(same(&work_out(a, of), &work_out(b, of))),
            Op::Differs => Value::Switch(!same(&work_out(a, of), &work_out(b, of))),
            Op::Less => Value::Switch(number(a) < number(b)),
            Op::AtMost => Value::Switch(number(a) <= number(b)),
            Op::More => Value::Switch(number(a) > number(b)),
            Op::AtLeast => Value::Switch(number(a) >= number(b)),
            Op::Add => Value::Number(number(a) + number(b)),
            Op::Subtract => Value::Number(number(a) - number(b)),
            Op::Multiply => Value::Number(number(a) * number(b)),
            Op::Divide => Value::Number(number(a) / number(b)),
            Op::Remainder => Value::Number(number(a) % number(b)),
        },
        Expr::Call(name, arguments) => {
            let first = number(&arguments[0]);
            let second = arguments.get(1).map_or(f64::NAN, number);
            Value::Number(match *name {
                "min" => first.min(second),
                "max" => first.max(second),
                "pow" => first.powf(second),
                "round" => first.round(),
                "floor" => first.floor(),
                "ceil" => first.ceil(),
                "abs" => first.abs(),
                "sqrt" => first.sqrt(),
                "log" => first.ln(),
                _ => f64::NAN,
            })
        }
    }
}

/// Equal, allowing for how a slider's steps add up.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => (a - b).abs() < 1e-9,
        (a, b) => a == b,
    }
}

/// Text with formulas in it: `Commits {writes} times a second`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Template(Vec<Piece>);

#[derive(Clone, Debug, PartialEq)]
enum Piece {
    Words(String),
    Formula(Formula),
}

impl Template {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut pieces = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let close = rest[open..].find('}').ok_or("a { isn't closed")? + open;
            if open > 0 {
                pieces.push(Piece::Words(rest[..open].to_string()));
            }
            let formula = Formula::parse(&rest[open + 1..close])
                .map_err(|error| format!("in {}, {error}", &rest[open..=close]))?;
            pieces.push(Piece::Formula(formula));
            rest = &rest[close + 1..];
        }
        if !rest.is_empty() {
            pieces.push(Piece::Words(rest.to_string()));
        }
        Ok(Self(pieces))
    }

    pub fn formulas(&self) -> impl Iterator<Item = &Formula> {
        self.0.iter().filter_map(|piece| match piece {
            Piece::Formula(formula) => Some(formula),
            Piece::Words(_) => None,
        })
    }

    /// The text, with each formula put as `say` says it.
    pub fn fill(&self, say: impl Fn(&Formula) -> String) -> String {
        self.0
            .iter()
            .map(|piece| match piece {
                Piece::Words(words) => words.clone(),
                Piece::Formula(formula) => say(formula),
            })
            .collect()
    }
}
