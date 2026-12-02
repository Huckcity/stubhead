//! Expression parsing and evaluation for COMPUTE, IF, RECODE, SELECT IF, ...

use stubhead_core::{Dataset, Error, Result, Token, TokenKind};

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Num(f64),
    Str(String),
    Var(String),
    Scratch(String),
    CaseNum,
    Sysmis,
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Add(Box<Expr>, Box<Expr>),
    Sub(Box<Expr>, Box<Expr>),
    Mul(Box<Expr>, Box<Expr>),
    Div(Box<Expr>, Box<Expr>),
    Pow(Box<Expr>, Box<Expr>),
    Eq(Box<Expr>, Box<Expr>),
    Ne(Box<Expr>, Box<Expr>),
    Lt(Box<Expr>, Box<Expr>),
    Le(Box<Expr>, Box<Expr>),
    Gt(Box<Expr>, Box<Expr>),
    Ge(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Func(String, Vec<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Num(f64),
    Str(String),
    /// The system-missing value, regardless of type.
    Sysmis,
}

impl Val {
    pub fn num(x: f64) -> Val {
        if x.is_nan() { Val::Sysmis } else { Val::Num(x) }
    }
    pub fn as_num(&self) -> f64 {
        match self {
            Val::Num(x) => *x,
            Val::Sysmis => f64::NAN,
            Val::Str(_) => f64::NAN,
        }
    }
    pub fn as_str(&self) -> &str {
        match self {
            Val::Str(s) => s,
            _ => "",
        }
    }
    pub fn is_sysmis(&self) -> bool {
        match self {
            Val::Sysmis => true,
            Val::Num(x) => x.is_nan(),
            Val::Str(_) => false,
        }
    }
}

/// A parsed expression together with the set of `#scratch` names it uses, so
/// the runtime can keep a scratch table per case.
pub struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    pub fn new(tokens: &'a [Token]) -> Self {
        Parser { tokens, pos: 0 }
    }

    pub fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    pub fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    pub fn next_token(&mut self) -> Option<&'a Token> {
        let t = self.tokens.get(self.pos);
        self.pos += 1;
        t
    }

    pub fn parse_expr(&mut self) -> Result<Expr> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr> {
        let mut left = self.parse_and()?;
        while self.match_word("OR") || self.match_punct('|') {
            let right = self.parse_and()?;
            left = Expr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr> {
        let mut left = self.parse_not()?;
        while self.match_word("AND") || self.match_punct('&') {
            let right = self.parse_not()?;
            left = Expr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr> {
        if self.match_word("NOT") {
            let inner = self.parse_not()?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        if self.match_punct('~') {
            let inner = self.parse_not()?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.parse_cmp()
    }

    fn parse_cmp(&mut self) -> Result<Expr> {
        let left = self.parse_add()?;
        let op = if self.match_word("EQ") {
            Some(0)
        } else if self.match_word("NE") {
            Some(1)
        } else if self.match_word("LT") {
            Some(2)
        } else if self.match_word("LE") {
            Some(3)
        } else if self.match_word("GT") {
            Some(4)
        } else if self.match_word("GE") {
            Some(5)
        } else if self.match_punct('=') {
            Some(0)
        } else if self.match_punct('<') {
            if self.match_punct('=') {
                Some(3)
            } else if self.match_punct('>') {
                Some(1)
            } else {
                Some(2)
            }
        } else if self.match_punct('>') {
            if self.match_punct('=') {
                Some(5)
            } else {
                Some(4)
            }
        } else {
            None
        };
        if let Some(op) = op {
            let right = self.parse_add()?;
            let (l, r) = (Box::new(left), Box::new(right));
            Ok(match op {
                0 => Expr::Eq(l, r),
                1 => Expr::Ne(l, r),
                2 => Expr::Lt(l, r),
                3 => Expr::Le(l, r),
                4 => Expr::Gt(l, r),
                _ => Expr::Ge(l, r),
            })
        } else {
            Ok(left)
        }
    }

    fn parse_add(&mut self) -> Result<Expr> {
        let mut left = self.parse_mul()?;
        loop {
            if self.match_punct('+') {
                let right = self.parse_mul()?;
                left = Expr::Add(Box::new(left), Box::new(right));
            } else if self.match_punct('-') {
                let right = self.parse_mul()?;
                left = Expr::Sub(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            if self.next_is_power() {
                break;
            } else if self.match_punct('*') {
                let right = self.parse_unary()?;
                left = Expr::Mul(Box::new(left), Box::new(right));
            } else if self.match_punct('/') {
                let right = self.parse_unary()?;
                left = Expr::Div(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        if self.match_punct('-') {
            let inner = self.parse_unary()?;
            return Ok(Expr::Neg(Box::new(inner)));
        }
        if self.match_punct('+') {
            return self.parse_unary();
        }
        self.parse_pow()
    }

    fn parse_pow(&mut self) -> Result<Expr> {
        let base = self.parse_atom()?;
        if self.next_is_power() {
            self.pos += 2;
            let exp = self.parse_unary()?;
            return Ok(Expr::Pow(Box::new(base), Box::new(exp)));
        }
        Ok(base)
    }

    fn next_is_power(&self) -> bool {
        matches!(
            self.tokens.get(self.pos).map(|t| &t.kind),
            Some(TokenKind::Punct('*'))
        ) && matches!(
            self.tokens.get(self.pos + 1).map(|t| &t.kind),
            Some(TokenKind::Punct('*'))
        )
    }

    fn parse_atom(&mut self) -> Result<Expr> {
        let token = self
            .next_token()
            .ok_or_else(|| Error::semantic("expression expected".to_string()))?
            .clone();
        match token.kind {
            TokenKind::Number(n) => Ok(Expr::Num(n)),
            TokenKind::Str(s) => Ok(Expr::Str(s)),
            TokenKind::Punct('(') => {
                let expr = self.parse_expr()?;
                self.expect_punct(')')?;
                Ok(expr)
            }
            TokenKind::Word(w) => {
                let upper = w.to_ascii_uppercase();
                if self.match_punct('(') {
                    let mut args = Vec::new();
                    if !self.match_punct(')') {
                        loop {
                            args.push(self.parse_expr()?);
                            if self.match_punct(',') {
                                continue;
                            }
                            self.expect_punct(')')?;
                            break;
                        }
                    }
                    Ok(Expr::Func(upper, args))
                } else if upper == "$CASENUM" {
                    Ok(Expr::CaseNum)
                } else if upper == "$SYSMIS" {
                    Ok(Expr::Sysmis)
                } else if w.starts_with('#') {
                    Ok(Expr::Scratch(w))
                } else {
                    Ok(Expr::Var(w))
                }
            }
            other => Err(Error::semantic(format!(
                "unexpected token in expression: {other:?}"
            ))),
        }
    }

    fn match_word(&mut self, word: &str) -> bool {
        if let Some(t) = self.tokens.get(self.pos)
            && t.is_word(word)
        {
            self.pos += 1;
            return true;
        }
        false
    }

    fn match_punct(&mut self, c: char) -> bool {
        if let Some(Token {
            kind: TokenKind::Punct(p),
            ..
        }) = self.tokens.get(self.pos)
            && *p == c
        {
            self.pos += 1;
            return true;
        }
        false
    }

    fn expect_punct(&mut self, c: char) -> Result<()> {
        if self.match_punct(c) {
            Ok(())
        } else {
            Err(Error::semantic(format!("expected `{c}`")))
        }
    }
}

pub fn parse(tokens: &[Token]) -> Result<Expr> {
    let mut p = Parser::new(tokens);
    let expr = p.parse_expr()?;
    if !p.at_end() {
        return Err(Error::semantic("trailing tokens in expression".to_string()));
    }
    Ok(expr)
}

/// Evaluation context: the data plus per-case scratch values.
pub struct Eval<'a> {
    pub data: &'a Dataset,
    pub case: usize,
    pub scratch: &'a std::collections::HashMap<String, Val>,
    /// Values from the case before the current one, for LAG().
    pub lag: Option<&'a Dataset>,
    /// System-missing filter for system variables.
    pub filter_missing: bool,
}

impl<'a> Eval<'a> {
    pub fn new(
        data: &'a Dataset,
        case: usize,
        scratch: &'a std::collections::HashMap<String, Val>,
    ) -> Self {
        Eval {
            data,
            case,
            scratch,
            lag: None,
            filter_missing: false,
        }
    }

    pub fn eval(&self, expr: &Expr) -> Val {
        match expr {
            Expr::Num(n) => Val::num(*n),
            Expr::Str(s) => Val::Str(s.clone()),
            Expr::Sysmis => Val::Sysmis,
            Expr::CaseNum => Val::Num(self.case as f64 + 1.0),
            Expr::Scratch(name) => self
                .scratch
                .get(name)
                .or_else(|| self.scratch.get(&name.to_ascii_lowercase()))
                .cloned()
                .unwrap_or(Val::Sysmis),
            Expr::Var(name) => self.lookup(name),
            Expr::Neg(e) => match self.eval(e) {
                Val::Sysmis => Val::Sysmis,
                Val::Num(x) => Val::num(-x),
                Val::Str(_) => Val::Sysmis,
            },
            Expr::Not(e) => match self.eval(e) {
                Val::Sysmis => Val::Sysmis,
                v => Val::Num(if truthy(&v) { 0.0 } else { 1.0 }),
            },
            Expr::Add(a, b) => match (self.eval(a), self.eval(b)) {
                (Val::Str(x), Val::Str(y)) => Val::Str(format!("{x}{y}")),
                (Val::Str(x), Val::Sysmis) => Val::Str(x),
                (Val::Sysmis, Val::Str(y)) => Val::Str(y),
                (x, y) => numeric2(&x, &y, |a, b| a + b),
            },
            Expr::Sub(a, b) => numeric2(&self.eval(a), &self.eval(b), |a, b| a - b),
            Expr::Mul(a, b) => numeric2(&self.eval(a), &self.eval(b), |a, b| a * b),
            Expr::Div(a, b) => numeric2(&self.eval(a), &self.eval(b), |a, b| a / b),
            Expr::Pow(a, b) => numeric2(&self.eval(a), &self.eval(b), |a, b| a.powf(b)),
            Expr::Eq(a, b) => self.compare(a, b, |o| o == std::cmp::Ordering::Equal),
            Expr::Ne(a, b) => self.compare(a, b, |o| o != std::cmp::Ordering::Equal),
            Expr::Lt(a, b) => self.compare(a, b, |o| o == std::cmp::Ordering::Less),
            Expr::Le(a, b) => self.compare(a, b, |o| o != std::cmp::Ordering::Greater),
            Expr::Gt(a, b) => self.compare(a, b, |o| o == std::cmp::Ordering::Greater),
            Expr::Ge(a, b) => self.compare(a, b, |o| o != std::cmp::Ordering::Less),
            Expr::And(a, b) => {
                let (x, y) = (self.eval(a), self.eval(b));
                if (!truthy(&x) && !x.is_sysmis()) || (!truthy(&y) && !y.is_sysmis()) {
                    Val::Num(0.0)
                } else if x.is_sysmis() || y.is_sysmis() {
                    Val::Sysmis
                } else {
                    Val::Num(1.0)
                }
            }
            Expr::Or(a, b) => {
                let (x, y) = (self.eval(a), self.eval(b));
                if truthy(&x) || truthy(&y) {
                    Val::Num(1.0)
                } else if x.is_sysmis() || y.is_sysmis() {
                    Val::Sysmis
                } else {
                    Val::Num(0.0)
                }
            }
            Expr::Func(name, args) => self.call(name, args),
        }
    }

    fn compare(&self, a: &Expr, b: &Expr, pred: impl Fn(std::cmp::Ordering) -> bool) -> Val {
        let (x, y) = (self.eval(a), self.eval(b));
        if x.is_sysmis() || y.is_sysmis() {
            return Val::Sysmis;
        }
        let ord = match (&x, &y) {
            (Val::Str(s), Val::Str(t)) => s.cmp(t),
            (Val::Num(s), Val::Num(t)) => {
                if s.is_nan() || t.is_nan() {
                    return Val::Sysmis;
                }
                s.partial_cmp(t).unwrap_or(std::cmp::Ordering::Equal)
            }
            _ => return Val::Sysmis,
        };
        Val::Num(if pred(ord) { 1.0 } else { 0.0 })
    }

    fn lookup(&self, name: &str) -> Val {
        match self.data.dict.by_name(name) {
            Some(idx) => {
                if idx >= self.data.columns.len() {
                    return Val::Sysmis;
                }
                match &self.data.columns[idx].values {
                    stubhead_core::ColumnValues::Num(v) => {
                        let value = v.get(self.case).copied().unwrap_or(f64::NAN);
                        if self.filter_missing
                            && self.data.dict.vars[idx].missing.is_missing_num(value)
                        {
                            return Val::Sysmis;
                        }
                        Val::num(value)
                    }
                    stubhead_core::ColumnValues::Str(v) => {
                        let s = v.get(self.case).and_then(|s| s.clone());
                        if self.filter_missing
                            && let Some(text) = &s
                            && self.data.dict.vars[idx].missing.is_missing_str(text)
                        {
                            return Val::Sysmis;
                        }
                        s.map(Val::Str).unwrap_or(Val::Sysmis)
                    }
                }
            }
            None => Val::Sysmis,
        }
    }

    /// Look up the previous case's value for LAG.
    fn lag_lookup(&self, name: &str, offset: usize) -> Val {
        let lag = match self.lag {
            Some(d) => d,
            None => return Val::Sysmis,
        };
        if self.case < offset {
            return Val::Sysmis;
        }
        if let Some(idx) = lag.dict.by_name(name) {
            if idx >= lag.columns.len() {
                return Val::Sysmis;
            }
            match &lag.columns[idx].values {
                stubhead_core::ColumnValues::Num(v) => v
                    .get(self.case - offset)
                    .map(|x| Val::num(*x))
                    .unwrap_or(Val::Sysmis),
                stubhead_core::ColumnValues::Str(v) => v
                    .get(self.case - offset)
                    .and_then(|s| s.clone())
                    .map(Val::Str)
                    .unwrap_or(Val::Sysmis),
            }
        } else {
            Val::Sysmis
        }
    }

    fn call(&self, name: &str, args: &[Expr]) -> Val {
        let arg = |i: usize| args.get(i).map(|e| self.eval(e)).unwrap_or(Val::Sysmis);
        match name {
            "VALUE" => {
                if let Some(Expr::Var(name)) = args.first()
                    && let Some(idx) = self.data.dict.by_name(name)
                    && idx < self.data.columns.len()
                {
                    return match &self.data.columns[idx].values {
                        stubhead_core::ColumnValues::Num(v) => v
                            .get(self.case)
                            .map(|x| Val::num(*x))
                            .unwrap_or(Val::Sysmis),
                        stubhead_core::ColumnValues::Str(v) => v
                            .get(self.case)
                            .and_then(|s| s.clone())
                            .map(Val::Str)
                            .unwrap_or(Val::Sysmis),
                    };
                }
                arg(0)
            }
            "SYSMIS" => {
                if args.is_empty() {
                    Val::Num(1.0)
                } else {
                    Val::Num(if arg(0).is_sysmis() { 1.0 } else { 0.0 })
                }
            }
            "MISSING" => {
                if let Some(Expr::Var(vname)) = args.first() {
                    let idx = self.data.dict.by_name(vname);
                    match (idx, self.lookup(vname)) {
                        (Some(i), Val::Num(x)) => {
                            let m = self.data.dict.vars[i].missing.is_missing_num(x);
                            Val::Num(if m { 1.0 } else { 0.0 })
                        }
                        (Some(i), Val::Str(s)) => {
                            let m = self.data.dict.vars[i].missing.is_missing_str(&s);
                            Val::Num(if m { 1.0 } else { 0.0 })
                        }
                        _ => Val::Num(0.0),
                    }
                } else {
                    Val::Num(if arg(0).is_sysmis() { 1.0 } else { 0.0 })
                }
            }
            "NMISS" => {
                let n = args.iter().filter(|e| self.eval(e).is_sysmis()).count();
                Val::Num(n as f64)
            }
            "NVALID" => {
                let n = args.iter().filter(|e| !self.eval(e).is_sysmis()).count();
                Val::Num(n as f64)
            }
            "SUM" => {
                let mut total = 0.0;
                let mut any = false;
                for e in args {
                    if let Val::Num(x) = self.eval(e) {
                        total += x;
                        any = true;
                    }
                }
                if any { Val::Num(total) } else { Val::Sysmis }
            }
            "MEAN" => {
                let mut total = 0.0;
                let mut n = 0usize;
                for e in args {
                    if let Val::Num(x) = self.eval(e) {
                        total += x;
                        n += 1;
                    }
                }
                if n > 0 {
                    Val::Num(total / n as f64)
                } else {
                    Val::Sysmis
                }
            }
            "MIN" | "MAX" => {
                let mut best: Option<f64> = None;
                for e in args {
                    if let Val::Num(x) = self.eval(e) {
                        best = Some(match best {
                            None => x,
                            Some(b) => {
                                if name == "MIN" {
                                    b.min(x)
                                } else {
                                    b.max(x)
                                }
                            }
                        });
                    }
                }
                best.map(Val::Num).unwrap_or(Val::Sysmis)
            }
            "ABS" => num1(&arg(0), f64::abs),
            "SQRT" => num1(&arg(0), f64::sqrt),
            "EXP" => num1(&arg(0), f64::exp),
            "LN" => num1(&arg(0), f64::ln),
            "LG10" => num1(&arg(0), f64::log10),
            "TRUNC" => num1(&arg(0), f64::trunc),
            "RND" => num1(&arg(0), |x| (x + 0.5 * x.signum()).trunc()),
            "SIN" => num1(&arg(0), f64::sin),
            "COS" => num1(&arg(0), f64::cos),
            "TAN" => num1(&arg(0), f64::tan),
            "ARSIN" => num1(&arg(0), f64::asin),
            "ARTAN" => num1(&arg(0), f64::atan),
            "MOD" => {
                let a = arg(0);
                let b = arg(1);
                if a.is_sysmis() || b.is_sysmis() {
                    Val::Sysmis
                } else {
                    let (x, y) = (a.as_num(), b.as_num());
                    if y == 0.0 {
                        Val::Sysmis
                    } else {
                        Val::num(x - y * (x / y).trunc())
                    }
                }
            }
            "LAG" => {
                let offset = if args.len() > 1 {
                    arg(1).as_num() as usize
                } else {
                    1
                };
                if let Some(Expr::Var(vname)) = args.first() {
                    self.lag_lookup(vname, offset.max(1))
                } else {
                    Val::Sysmis
                }
            }
            "LENGTH" => {
                let v = arg(0);
                if v.is_sysmis() {
                    Val::Num(0.0)
                } else {
                    Val::Num(v.as_str().chars().count() as f64)
                }
            }
            "UPCASE" => Val::Str(arg(0).as_str().to_uppercase()),
            "LOWER" => Val::Str(arg(0).as_str().to_lowercase()),
            "LTRIM" => Val::Str(arg(0).as_str().trim_start().to_string()),
            "RTRIM" => Val::Str(arg(0).as_str().trim_end().to_string()),
            "CONCAT" => {
                let mut s = String::new();
                for e in args {
                    s.push_str(self.eval(e).as_str());
                }
                Val::Str(s)
            }
            "SUBSTR" => {
                let s = arg(0);
                let start = arg(1).as_num();
                let len = arg(2).as_num();
                if s.is_sysmis() || start.is_nan() || len.is_nan() {
                    Val::Sysmis
                } else {
                    let chars: Vec<char> = s.as_str().chars().collect();
                    let start = (start as usize).saturating_sub(1).min(chars.len());
                    let end = (start + len as usize).min(chars.len());
                    Val::Str(chars[start..end].iter().collect())
                }
            }
            "LPAD" | "RPAD" => {
                let s = arg(0);
                let width = arg(1).as_num() as usize;
                let pad = if args.len() > 2 {
                    let p = arg(2);
                    p.as_str().chars().next().unwrap_or(' ')
                } else {
                    ' '
                };
                if s.is_sysmis() || width == 0 {
                    Val::Sysmis
                } else {
                    let mut text = s.as_str().to_string();
                    while text.chars().count() < width {
                        if name == "LPAD" {
                            text.insert(0, pad);
                        } else {
                            text.push(pad);
                        }
                    }
                    Val::Str(text)
                }
            }
            _ => Val::Sysmis,
        }
    }
}

fn num1(v: &Val, f: impl Fn(f64) -> f64) -> Val {
    match v {
        Val::Num(x) => Val::num(f(*x)),
        _ => Val::Sysmis,
    }
}

fn numeric2(a: &Val, b: &Val, f: impl Fn(f64, f64) -> f64) -> Val {
    match (a, b) {
        (Val::Num(x), Val::Num(y)) => Val::num(f(*x, *y)),
        (Val::Sysmis, _) | (_, Val::Sysmis) => Val::Sysmis,
        _ => Val::Sysmis,
    }
}

pub fn truthy(v: &Val) -> bool {
    match v {
        Val::Num(x) => *x != 0.0 && !x.is_nan(),
        Val::Str(s) => !s.is_empty(),
        Val::Sysmis => false,
    }
}
