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
    /// `a TO b` inside function arguments; [`resolve`] expands it into the
    /// variables from `a` to `b` in dictionary order.
    VarRange(String, String),
    /// An element of a VECTOR: the member variables and the 1-based index.
    Vector(Vec<String>, Box<Expr>),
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
        } else if self.next_is_not_equal() {
            self.pos += 2;
            Some(1)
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
                // `'abc' + 'def'` joins two string literals into one, as
                // the SPSS and PSPP lexers do for long strings.
                left = match (left, right) {
                    (Expr::Str(a), Expr::Str(b)) => Expr::Str(a + &b),
                    (l, r) => Expr::Add(Box::new(l), Box::new(r)),
                };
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

    /// `~=`, which the tokenizer gives as `~` then `=`.
    fn next_is_not_equal(&self) -> bool {
        matches!(
            self.tokens.get(self.pos).map(|t| &t.kind),
            Some(TokenKind::Punct('~'))
        ) && matches!(
            self.tokens.get(self.pos + 1).map(|t| &t.kind),
            Some(TokenKind::Punct('='))
        )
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
                            // `MEAN(q1 TO q5)`: a variable range as arguments.
                            if let (
                                Some(Token {
                                    kind: TokenKind::Word(a),
                                    ..
                                }),
                                Some(to),
                                Some(Token {
                                    kind: TokenKind::Word(b),
                                    ..
                                }),
                            ) = (
                                self.tokens.get(self.pos),
                                self.tokens.get(self.pos + 1),
                                self.tokens.get(self.pos + 2),
                            ) && to.is_word("TO")
                            {
                                args.push(Expr::VarRange(a.clone(), b.clone()));
                                self.pos += 3;
                            } else {
                                args.push(self.parse_expr()?);
                            }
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
                // PSPP initializes a scratch variable to 0 for the first case.
                .unwrap_or(Val::Num(0.0)),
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
            // Unresolved ranges never reach evaluation on a checked path.
            Expr::VarRange(..) => Val::Sysmis,
            Expr::Vector(names, index) => {
                // PSPP truncates the index; outside 1..=n is system-missing.
                let i = self.eval(index).as_num();
                if i.is_nan() || i < 1.0 || i >= names.len() as f64 + 1.0 {
                    Val::Sysmis
                } else {
                    self.lookup(&names[i as usize - 1])
                }
            }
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
        // RECODE, COUNT and vectors name their variables, `#` ones too.
        if name.starts_with('#') {
            return self.eval(&Expr::Scratch(name.to_string()));
        }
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
        let (base, min_valid) = split_min_valid(name);
        let arg = |i: usize| args.get(i).map(|e| self.eval(e)).unwrap_or(Val::Sysmis);
        // Numeric arguments of an ordinary (non-absorbing) function: any
        // missing argument makes the result system-missing, as in PSPP.
        let nums = || -> Option<Vec<f64>> {
            let mut out = Vec::with_capacity(args.len());
            for e in args {
                let x = self.eval(e).as_num();
                if x.is_nan() {
                    return None;
                }
                out.push(x);
            }
            Some(out)
        };
        let num_fn = |f: &dyn Fn(&[f64]) -> f64| match nums() {
            Some(x) => Val::num(f(&x)),
            None => Val::Sysmis,
        };
        // EXP, LN, LG10 and TAN: an overflow or pole is system-missing.
        let checked = |f: fn(f64) -> f64| match nums() {
            Some(x) => {
                let y = f(x[0]);
                if y.is_finite() {
                    Val::Num(y)
                } else {
                    Val::Sysmis
                }
            }
            None => Val::Sysmis,
        };
        let str_arg = |i: usize| arg(i).as_str().to_string();
        // PSPP's integer arguments: system-missing becomes INT_MIN.
        let int_arg = |i: usize| {
            let x = arg(i).as_num();
            if x.is_nan() {
                i64::from(i32::MIN)
            } else {
                x.trunc() as i64
            }
        };
        match base {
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
            "VALUELABEL" => {
                if let Some(Expr::Var(name)) = args.first()
                    && let Some(idx) = self.data.dict.by_name(name)
                    && idx < self.data.columns.len()
                {
                    let var = &self.data.dict.vars[idx];
                    let label = match &self.data.columns[idx].values {
                        stubhead_core::ColumnValues::Num(v) => v.get(self.case).and_then(|x| {
                            var.value_labels.as_ref()?.get_num(*x).map(str::to_string)
                        }),
                        stubhead_core::ColumnValues::Str(v) => {
                            v.get(self.case).and_then(|s| s.clone()).and_then(|s| {
                                var.value_labels.as_ref()?.get_str(&s).map(str::to_string)
                            })
                        }
                    };
                    return Val::Str(label.unwrap_or_default());
                }
                Val::Str(String::new())
            }
            "SYSMIS" => Val::Num(if arg(0).is_sysmis() { 1.0 } else { 0.0 }),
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
                        _ => Val::Num(1.0),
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
            "SUM" | "MEAN" | "MIN" | "MAX" | "SD" | "VARIANCE" | "CFVAR" | "MEDIAN" => {
                let vals: Vec<Val> = args.iter().map(|e| self.eval(e)).collect();
                if matches!(base, "MIN" | "MAX") && vals.iter().any(|v| matches!(v, Val::Str(_))) {
                    let mut best = vals[0].as_str();
                    for v in &vals[1..] {
                        let o = cmp_padded(v.as_str(), best);
                        if (base == "MAX" && o.is_gt()) || (base == "MIN" && o.is_lt()) {
                            best = v.as_str();
                        }
                    }
                    return Val::Str(best.to_string());
                }
                let mut xs: Vec<f64> = vals
                    .iter()
                    .map(Val::as_num)
                    .filter(|x| !x.is_nan())
                    .collect();
                let need = min_valid.unwrap_or(default_min_valid(base));
                if xs.len() < need || xs.is_empty() {
                    return Val::Sysmis;
                }
                let n = xs.len() as f64;
                let mean = xs.iter().sum::<f64>() / n;
                // PSPP's two-pass moments (moments_of_doubles).
                let variance = || {
                    if xs.len() < 2 {
                        return f64::NAN;
                    }
                    let (d1, d2) = xs.iter().fold((0.0, 0.0), |(a, b), x| {
                        let d = x - mean;
                        (a + d, b + d * d)
                    });
                    (d2 - d1 * d1 / n) / (n - 1.0)
                };
                Val::num(match base {
                    "SUM" => xs.iter().sum(),
                    "MEAN" => mean,
                    "MIN" => xs.iter().copied().fold(f64::INFINITY, f64::min),
                    "MAX" => xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    "SD" => variance().sqrt(),
                    "VARIANCE" => variance(),
                    "CFVAR" => {
                        let v = variance();
                        if mean == 0.0 {
                            f64::NAN
                        } else {
                            v.sqrt() / mean
                        }
                    }
                    _ => {
                        xs.sort_by(|a, b| a.total_cmp(b));
                        let k = xs.len();
                        if k % 2 == 1 {
                            xs[k / 2]
                        } else {
                            (xs[k / 2 - 1] + xs[k / 2]) / 2.0
                        }
                    }
                })
            }
            "ANY" => {
                let x = arg(0);
                if let Val::Str(xs) = &x {
                    let hit = (1..args.len())
                        .any(|i| matches!(arg(i), Val::Str(a) if cmp_padded(xs, &a).is_eq()));
                    return Val::Num(if hit { 1.0 } else { 0.0 });
                }
                let xv = x.as_num();
                if xv.is_nan() {
                    return Val::Sysmis;
                }
                let mut ret = Val::Sysmis;
                for i in 1..args.len() {
                    let a = arg(i).as_num();
                    if a == xv {
                        return Val::Num(1.0);
                    } else if !a.is_nan() {
                        ret = Val::Num(0.0);
                    }
                }
                ret
            }
            "RANGE" => {
                let x = arg(0);
                if let Val::Str(xs) = &x {
                    let mut found = false;
                    for i in (1..args.len()).step_by(2) {
                        let (w, y) = (str_arg(i), str_arg(i + 1));
                        if cmp_padded(&w, xs).is_le() && cmp_padded(xs, &y).is_le() {
                            found = true;
                        } else if cmp_padded(&w, &y).is_gt() {
                            return Val::Sysmis;
                        }
                    }
                    return Val::Num(if found { 1.0 } else { 0.0 });
                }
                let xv = x.as_num();
                if xv.is_nan() {
                    return Val::Sysmis;
                }
                let (mut found, mut valid) = (false, false);
                for i in (1..args.len()).step_by(2) {
                    let (w, y) = (arg(i).as_num(), arg(i + 1).as_num());
                    if !w.is_nan() && !y.is_nan() {
                        if w <= xv && xv <= y {
                            found = true;
                        } else if w <= y {
                            valid = true;
                        } else {
                            return Val::Sysmis;
                        }
                    }
                }
                if found {
                    Val::Num(1.0)
                } else if valid {
                    Val::Num(0.0)
                } else {
                    Val::Sysmis
                }
            }
            "ABS" => num_fn(&|x| x[0].abs()),
            "SQRT" => num_fn(&|x| if x[0] >= 0.0 { x[0].sqrt() } else { f64::NAN }),
            "EXP" => checked(f64::exp),
            "LN" => checked(f64::ln),
            "LG10" => checked(f64::log10),
            "TAN" => checked(f64::tan),
            "SIN" => num_fn(&|x| x[0].sin()),
            "COS" => num_fn(&|x| x[0].cos()),
            "ASIN" | "ARSIN" => num_fn(&|x| x[0].asin()),
            "ACOS" | "ARCOS" => num_fn(&|x| x[0].acos()),
            "ATAN" | "ARTAN" => num_fn(&|x| x[0].atan()),
            "MOD10" => num_fn(&|x| x[0] % 10.0),
            "RND" | "TRUNC" => num_fn(&|x| {
                let mult = x.get(1).copied().unwrap_or(1.0);
                let fuzz = x.get(2).copied().unwrap_or(0.0);
                if mult == 0.0 || fuzz < 0.0 {
                    return f64::NAN;
                }
                round_pspp(x[0], mult, fuzz, if base == "RND" { 0.5 } else { 0.0 })
            }),
            "MOD" => {
                let (n, d) = (arg(0).as_num(), arg(1).as_num());
                if !d.is_nan() {
                    if n.is_nan() {
                        Val::Sysmis
                    } else {
                        Val::num(n % d)
                    }
                } else if n != 0.0 {
                    Val::Sysmis
                } else {
                    Val::Num(0.0)
                }
            }
            "CDFNORM" => num_fn(&|x| dist::norm_cdf(x[0])),
            "CDF.NORMAL" => num_fn(&|x| {
                if x[2] > 0.0 {
                    dist::norm_cdf((x[0] - x[1]) / x[2])
                } else {
                    f64::NAN
                }
            }),
            "PDF.NORMAL" => num_fn(&|x| {
                if x[2] > 0.0 {
                    let z = (x[0] - x[1]) / x[2];
                    (-0.5 * z * z).exp() / (2.0 * std::f64::consts::PI).sqrt() / x[2]
                } else {
                    f64::NAN
                }
            }),
            "PROBIT" => num_fn(&|x| norm_inv(x[0])),
            "IDF.NORMAL" => num_fn(&|x| {
                if x[2] > 0.0 {
                    x[1] + x[2] * norm_inv(x[0])
                } else {
                    f64::NAN
                }
            }),
            "CDF.CHISQ" => num_fn(&|x| {
                if x[0] >= 0.0 && x[1] > 0.0 {
                    dist::gammainc(x[1] / 2.0, x[0] / 2.0)
                } else {
                    f64::NAN
                }
            }),
            "SIG.CHISQ" => num_fn(&|x| {
                if x[0] >= 0.0 && x[1] > 0.0 {
                    dist::chi2_sf(x[0], x[1])
                } else {
                    f64::NAN
                }
            }),
            "CDF.F" => num_fn(&|x| {
                if x[0] >= 0.0 && x[1] > 0.0 && x[2] > 0.0 {
                    if x[0] == 0.0 {
                        0.0
                    } else {
                        dist::betai(x[1] / 2.0, x[2] / 2.0, x[1] * x[0] / (x[1] * x[0] + x[2]))
                    }
                } else {
                    f64::NAN
                }
            }),
            "SIG.F" => num_fn(&|x| {
                if x[0] >= 0.0 && x[1] > 0.0 && x[2] > 0.0 {
                    dist::f_sf(x[0], x[1], x[2])
                } else {
                    f64::NAN
                }
            }),
            "CDF.T" => num_fn(&|x| {
                let (t, df) = (x[0], x[1]);
                if df <= 0.0 {
                    return f64::NAN;
                }
                let tail = 0.5 * dist::betai(df / 2.0, 0.5, df / (df + t * t));
                if t >= 0.0 { 1.0 - tail } else { tail }
            }),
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
            "LTRIM" | "RTRIM" => {
                let s = str_arg(0);
                let c = if args.len() > 1 {
                    str_arg(1)
                } else {
                    " ".to_string()
                };
                let mut t = s.as_str();
                if !c.is_empty() {
                    if base == "LTRIM" {
                        while let Some(rest) = t.strip_prefix(c.as_str()) {
                            t = rest;
                        }
                    } else {
                        while let Some(rest) = t.strip_suffix(c.as_str()) {
                            t = rest;
                        }
                    }
                }
                Val::Str(t.to_string())
            }
            "CONCAT" => {
                let mut s = String::new();
                for e in args {
                    s.push_str(self.eval(e).as_str());
                }
                Val::Str(s)
            }
            "SUBSTR" => {
                let chars: Vec<char> = str_arg(0).chars().collect();
                let ofs = int_arg(1);
                let len = if args.len() > 2 { int_arg(2) } else { i64::MAX };
                if ofs < 1 || len < 1 || (args.len() == 2 && ofs as usize > chars.len()) {
                    return Val::Str(String::new());
                }
                let start = (ofs as usize - 1).min(chars.len());
                let end = start
                    .saturating_add(len.min(i64::from(u32::MAX)) as usize)
                    .min(chars.len());
                Val::Str(chars[start..end].iter().collect())
            }
            "STRUNC" => {
                let s = str_arg(0);
                let n = int_arg(1);
                if n < 1 {
                    return Val::Str(if n == i64::from(i32::MIN) {
                        s
                    } else {
                        String::new()
                    });
                }
                let t: String = s.chars().take(n as usize).collect();
                Val::Str(t.trim_end_matches(' ').to_string())
            }
            "INDEX" | "RINDEX" => {
                let hay: Vec<char> = str_arg(0).chars().collect();
                let needles: Vec<char> = str_arg(1).chars().collect();
                let len = if args.len() > 2 {
                    let l = int_arg(2);
                    if l <= 0 || !needles.len().is_multiple_of(l as usize) {
                        return Val::Sysmis;
                    }
                    l as usize
                } else {
                    needles.len()
                };
                if hay.len() < len {
                    return Val::Num(0.0);
                }
                let limit = hay.len() - len + 1;
                let hit = |i: usize| {
                    if len == 0 {
                        return true;
                    }
                    needles.chunks(len).any(|n| hay[i - 1..i - 1 + len] == *n)
                };
                let pos = if base == "INDEX" {
                    (1..=limit).find(|&i| hit(i))
                } else {
                    (1..=limit).rev().find(|&i| hit(i))
                };
                Val::Num(pos.unwrap_or(0) as f64)
            }
            "REPLACE" => {
                let hay = str_arg(0);
                let needle = str_arg(1);
                let rep = str_arg(2);
                let n = if args.len() > 3 { int_arg(3) } else { i64::MAX };
                if needle.is_empty() || hay.len() < needle.len() || n <= 0 {
                    return Val::Str(hay);
                }
                Val::Str(hay.replacen(needle.as_str(), &rep, n.min(i64::from(u32::MAX)) as usize))
            }
            "LPAD" | "RPAD" => {
                let s = str_arg(0);
                let n = int_arg(1);
                let c = if args.len() > 2 {
                    str_arg(2)
                } else {
                    " ".to_string()
                };
                let len = s.chars().count() as i64;
                if !(0..=32767).contains(&n) || len >= n || c.is_empty() {
                    return Val::Str(s);
                }
                let copies = ((n - len) as usize) / c.chars().count();
                let pad = c.repeat(copies);
                Val::Str(if base == "LPAD" { pad + &s } else { s + &pad })
            }
            _ => Val::Sysmis,
        }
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

use stubhead_stats::dist;

/// `MEAN.2` → (`MEAN`, Some(2)); names without a numeric suffix pass through.
fn split_min_valid(name: &str) -> (&str, Option<usize>) {
    if let Some((base, n)) = name.rsplit_once('.')
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
    {
        return (base, n.parse().ok());
    }
    (name, None)
}

/// PSPP's default minimum number of valid arguments (`array_min_elems`).
fn default_min_valid(base: &str) -> usize {
    match base {
        "SD" | "VARIANCE" | "CFVAR" => 2,
        _ => 1,
    }
}

/// PSPP's `compare_string_3way`: the shorter string is padded with spaces.
fn cmp_padded(a: &str, b: &str) -> std::cmp::Ordering {
    a.trim_end_matches(' ').cmp(b.trim_end_matches(' '))
}

/// PSPP's `round__`: RND rounds half away from zero, TRUNC toward zero, both
/// after adding `2^(fuzzbits - 53)` so that values a hair below a boundary
/// (such as 2.9999999999999996) land on it. Fuzzbits 0 means the SET default, 6.
fn round_pspp(x: f64, mult: f64, fuzzbits: f64, adjustment: f64) -> f64 {
    let fuzzbits = if fuzzbits <= 0.0 { 6.0 } else { fuzzbits };
    let adj = adjustment + (fuzzbits - 53.0).exp2();
    let y = x / mult;
    let y = if y >= 0.0 {
        (y + adj).floor()
    } else {
        -(-y + adj).floor()
    };
    y * mult
}

/// Inverse standard normal CDF.
fn norm_inv(p: f64) -> f64 {
    if !(p > 0.0 && p < 1.0) {
        return f64::NAN;
    }
    if p == 0.5 {
        0.0
    } else if p < 0.5 {
        -dist::norm_quantile_two_tail(2.0 * p)
    } else {
        dist::norm_quantile_two_tail(2.0 * (1.0 - p))
    }
}

/// Arity of an implemented function: (min args, max args, takes `.n`).
fn arity(base: &str) -> Option<(usize, usize, bool)> {
    const MANY: usize = usize::MAX;
    Some(match base {
        "ABS" | "ACOS" | "ARCOS" | "ASIN" | "ARSIN" | "ATAN" | "ARTAN" | "COS" | "SIN" | "EXP"
        | "LG10" | "LN" | "TAN" | "SQRT" | "MOD10" | "CDFNORM" | "PROBIT" | "SYSMIS"
        | "MISSING" | "VALUE" | "VALUELABEL" | "LENGTH" | "LOWER" | "UPCASE" => (1, 1, false),
        "RND" | "TRUNC" => (1, 3, false),
        "MOD" | "CDF.CHISQ" | "SIG.CHISQ" | "CDF.T" | "STRUNC" => (2, 2, false),
        "CDF.NORMAL" | "PDF.NORMAL" | "IDF.NORMAL" | "CDF.F" | "SIG.F" | "REPLACE" => {
            if base == "REPLACE" {
                (3, 4, false)
            } else {
                (3, 3, false)
            }
        }
        "ANY" => (2, MANY, false),
        "RANGE" => (3, MANY, false),
        "SD" | "VARIANCE" | "CFVAR" => (2, MANY, true),
        "SUM" | "MEAN" | "MIN" | "MAX" | "MEDIAN" => (1, MANY, true),
        "NMISS" | "NVALID" | "CONCAT" => (1, MANY, false),
        "LAG" | "LTRIM" | "RTRIM" => (1, 2, false),
        "INDEX" | "RINDEX" | "LPAD" | "RPAD" | "SUBSTR" => (2, 3, false),
        _ => return None,
    })
}

/// Functions PSPP and SPSS define that Stubhead does not evaluate yet.
const NOT_YET: &[&str] = &[
    "CDF.BERNOULLI",
    "CDF.BETA",
    "CDF.BINOM",
    "CDF.BVNOR",
    "CDF.CAUCHY",
    "CDF.EXP",
    "CDF.GAMMA",
    "CDF.GEOM",
    "CDF.HALFNRM",
    "CDF.HYPER",
    "CDF.IGAUSS",
    "CDF.LAPLACE",
    "CDF.LNORMAL",
    "CDF.LOGISTIC",
    "CDF.NEGBIN",
    "CDF.PARETO",
    "CDF.POISSON",
    "CDF.RAYLEIGH",
    "CDF.SMOD",
    "CDF.SRANGE",
    "CDF.T1G",
    "CDF.T2G",
    "CDF.UNIFORM",
    "CDF.WEIBULL",
    "CTIME.DAYS",
    "CTIME.HOURS",
    "CTIME.MINUTES",
    "CTIME.SECONDS",
    "DATEDIFF",
    "DATE.DMY",
    "DATE.MDY",
    "DATE.MOYR",
    "DATE.QYR",
    "DATESUM",
    "DATE.WKYR",
    "DATE.YRDAY",
    "IDF.BETA",
    "IDF.CAUCHY",
    "IDF.CHISQ",
    "IDF.EXP",
    "IDF.F",
    "IDF.GAMMA",
    "IDF.HALFNRM",
    "IDF.IGAUSS",
    "IDF.LAPLACE",
    "IDF.LNORMAL",
    "IDF.LOGISTIC",
    "IDF.PARETO",
    "IDF.RAYLEIGH",
    "IDF.SMOD",
    "IDF.SRANGE",
    "IDF.T",
    "IDF.T1G",
    "IDF.T2G",
    "IDF.UNIFORM",
    "IDF.WEIBULL",
    "LNGAMMA",
    "MBLEN.BYTE",
    "NCDF.BETA",
    "NCDF.CHISQ",
    "NCDF.F",
    "NCDF.T",
    "NORMAL",
    "NPDF.BETA",
    "NPDF.CHISQ",
    "NPDF.F",
    "NPDF.T",
    "NUMBER",
    "PDF.BERNOULLI",
    "PDF.BETA",
    "PDF.BINOM",
    "PDF.BVNOR",
    "PDF.CAUCHY",
    "PDF.CHISQ",
    "PDF.EXP",
    "PDF.F",
    "PDF.GAMMA",
    "PDF.GEOM",
    "PDF.HALFNRM",
    "PDF.HYPER",
    "PDF.IGAUSS",
    "PDF.LANDAU",
    "PDF.LAPLACE",
    "PDF.LNORMAL",
    "PDF.LOG",
    "PDF.LOGISTIC",
    "PDF.NEGBIN",
    "PDF.NTAIL",
    "PDF.PARETO",
    "PDF.POISSON",
    "PDF.RAYLEIGH",
    "PDF.RTAIL",
    "PDF.T",
    "PDF.T1G",
    "PDF.T2G",
    "PDF.UNIFORM",
    "PDF.WEIBULL",
    "PDF.XPOWER",
    "RV.BERNOULLI",
    "RV.BETA",
    "RV.BINOM",
    "RV.CAUCHY",
    "RV.CHISQ",
    "RV.EXP",
    "RV.F",
    "RV.GAMMA",
    "RV.GEOM",
    "RV.HALFNRM",
    "RV.HYPER",
    "RV.IGAUSS",
    "RV.LANDAU",
    "RV.LAPLACE",
    "RV.LEVY",
    "RV.LNORMAL",
    "RV.LOG",
    "RV.LOGISTIC",
    "RV.LVSKEW",
    "RV.NEGBIN",
    "RV.NORMAL",
    "RV.NTAIL",
    "RV.PARETO",
    "RV.POISSON",
    "RV.RAYLEIGH",
    "RV.RTAIL",
    "RV.T",
    "RV.T1G",
    "RV.T2G",
    "RV.UNIFORM",
    "RV.WEIBULL",
    "RV.XPOWER",
    "STRING",
    "TIME.DAYS",
    "TIME.HMS",
    "UNIFORM",
    "XDATE.DATE",
    "XDATE.HOUR",
    "XDATE.JDAY",
    "XDATE.MDAY",
    "XDATE.MINUTE",
    "XDATE.MONTH",
    "XDATE.QUARTER",
    "XDATE.SECOND",
    "XDATE.TDAY",
    "XDATE.TIME",
    "XDATE.WEEK",
    "XDATE.WKDAY",
    "XDATE.YEAR",
    "YRMODA",
];

/// What an expression may name: the active dictionary, the declared vectors
/// (upper-case name → member variables) and names the enclosing command is
/// about to create, such as a COMPUTE target.
pub struct Scope<'a> {
    pub data: &'a Dataset,
    pub vectors: &'a std::collections::HashMap<String, Vec<String>>,
    pub creating: &'a [String],
    /// Declared `#` variables.
    pub scratch: &'a [crate::transforms::ScratchVar],
}

impl Scope<'_> {
    fn scratch_var(&self, name: &str) -> Option<&crate::transforms::ScratchVar> {
        self.scratch
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    fn has_var(&self, name: &str) -> bool {
        self.data.dict.by_name(name).is_some()
            || self.scratch_var(name).is_some()
            || self.creating.iter().any(|c| c.eq_ignore_ascii_case(name))
    }

    /// The vector called `name`, if every member still exists.
    pub fn vector(&self, name: &str) -> Option<&Vec<String>> {
        self.vectors
            .get(&name.to_ascii_uppercase())
            .filter(|m| m.iter().all(|v| self.has_var(v)))
    }
}

/// Check every name in `expr` and rewrite what parsing could not decide:
/// `v(i)` becomes a vector element when `v` is a vector, and `a TO b` in
/// function arguments becomes the variables it spans. Unknown variables and
/// functions are errors, as in SPSS and PSPP; before this pass they evaluated
/// to system-missing without a word.
pub fn resolve(expr: &mut Expr, scope: &Scope) -> Result<()> {
    match expr {
        Expr::Var(name) => {
            if name.starts_with('$') {
                return Err(Error::semantic(format!(
                    "System variable {name} is not supported yet."
                )));
            }
            if !scope.has_var(name) {
                return Err(Error::semantic(format!("Unknown identifier {name}.")));
            }
            Ok(())
        }
        Expr::VarRange(a, b) => Err(Error::semantic(format!(
            "{a} TO {b} is allowed only in function arguments."
        ))),
        Expr::Scratch(name) if !scope.has_var(name) => {
            Err(Error::semantic(format!("Unknown identifier {name}.")))
        }
        Expr::Num(_) | Expr::Str(_) | Expr::Scratch(_) | Expr::CaseNum | Expr::Sysmis => Ok(()),
        Expr::Neg(e) | Expr::Not(e) => resolve(e, scope),
        Expr::Vector(_, e) => resolve(e, scope),
        Expr::Add(a, b)
        | Expr::Sub(a, b)
        | Expr::Mul(a, b)
        | Expr::Div(a, b)
        | Expr::Pow(a, b)
        | Expr::Eq(a, b)
        | Expr::Ne(a, b)
        | Expr::Lt(a, b)
        | Expr::Le(a, b)
        | Expr::Gt(a, b)
        | Expr::Ge(a, b)
        | Expr::And(a, b)
        | Expr::Or(a, b) => {
            resolve(a, scope)?;
            resolve(b, scope)
        }
        Expr::Func(name, args) => {
            if let Some(members) = scope.vector(name) {
                if args.len() != 1 {
                    return Err(Error::semantic(format!(
                        "Vector {name} takes exactly one index."
                    )));
                }
                let mut index = args.pop().expect("one index");
                resolve(&mut index, scope)?;
                *expr = Expr::Vector(members.clone(), Box::new(index));
                return Ok(());
            }
            // Expand `a TO b` arguments.
            let mut expanded = Vec::with_capacity(args.len());
            for a in args.drain(..) {
                if let Expr::VarRange(from, to) = &a {
                    let dict = &scope.data.dict;
                    let lo = dict.by_name(from).ok_or_else(|| {
                        Error::semantic(format!("{from} is not a variable name."))
                    })?;
                    let hi = dict
                        .by_name(to)
                        .ok_or_else(|| Error::semantic(format!("{to} is not a variable name.")))?;
                    if lo > hi {
                        return Err(Error::semantic(format!(
                            "{from} TO {to} is not valid syntax since {from} is after {to} in the dictionary."
                        )));
                    }
                    for i in lo..=hi {
                        expanded.push(Expr::Var(dict.vars[i].name.clone()));
                    }
                } else {
                    expanded.push(a);
                }
            }
            *args = expanded;
            let (base, min_valid) = split_min_valid(name);
            let Some((lo, hi, suffix_ok)) = arity(base) else {
                if NOT_YET.contains(&base) {
                    return Err(Error::semantic(format!(
                        "{base} is not supported yet, so the expression was not run."
                    )));
                }
                return Err(Error::semantic(format!(
                    "No function or vector named {name}."
                )));
            };
            let n = args.len();
            if n < lo || n > hi {
                let want = if hi == usize::MAX {
                    format!("at least {lo}")
                } else if lo == hi {
                    format!("{lo}")
                } else {
                    format!("{lo} to {hi}")
                };
                return Err(Error::semantic(format!(
                    "{base} takes {want} argument{}, not {n}.",
                    if want == "1" { "" } else { "s" }
                )));
            }
            if base == "RANGE" && n % 2 == 0 {
                return Err(Error::semantic(
                    "RANGE must have an odd number of arguments.".to_string(),
                ));
            }
            if let Some(mv) = min_valid {
                if !suffix_ok {
                    return Err(Error::semantic(format!(
                        "{base} function cannot accept suffix .{mv} to specify the minimum number of valid arguments."
                    )));
                }
                if mv == 0 || mv > n {
                    return Err(Error::semantic(format!(
                        "For {base} with {n} arguments, at most {n} (not {mv}) may be required to be valid."
                    )));
                }
            }
            if matches!(base, "VALUELABEL" | "LAG") && !matches!(args.first(), Some(Expr::Var(_))) {
                return Err(Error::semantic(format!(
                    "{base} needs a variable name as its first argument."
                )));
            }
            *name = match min_valid {
                Some(mv) => format!("{base}.{mv}"),
                None => base.to_string(),
            };
            for a in args.iter_mut() {
                resolve(a, scope)?;
            }
            Ok(())
        }
    }
}

/// The type an expression yields, as PSPP's `expr_node_returns` names it.
/// A boolean is accepted wherever a number is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Number,
    String,
    Boolean,
}

impl Ty {
    pub fn name(self) -> &'static str {
        match self {
            Ty::Number => "number",
            Ty::String => "string",
            Ty::Boolean => "boolean",
        }
    }

    pub fn is_numeric(self) -> bool {
        self != Ty::String
    }

    /// The type as an argument prototype names it (a boolean is a number).
    fn proto(self) -> &'static str {
        if self.is_numeric() {
            "number"
        } else {
            "string"
        }
    }
}

/// Argument types each function takes by position, for the functions whose
/// arguments have one fixed type. `None` for functions that take either type
/// or are checked separately.
fn fixed_args(base: &str) -> Option<&'static [Ty]> {
    use Ty::{Number as N, String as S};
    Some(match base {
        "INDEX" | "RINDEX" => &[S, S, N],
        "LENGTH" | "LOWER" | "UPCASE" => &[S],
        "LPAD" | "RPAD" => &[S, N, S],
        "LTRIM" | "RTRIM" => &[S, S],
        "REPLACE" => &[S, S, S, N],
        "STRUNC" => &[S, N],
        "SUBSTR" => &[S, N, N],
        "ABS" | "ACOS" | "ARCOS" | "ASIN" | "ARSIN" | "ATAN" | "ARTAN" | "COS" | "SIN" | "EXP"
        | "LG10" | "LN" | "TAN" | "SQRT" | "MOD10" | "CDFNORM" | "PROBIT" | "RND" | "TRUNC"
        | "MOD" | "CDF.CHISQ" | "SIG.CHISQ" | "CDF.T" | "CDF.NORMAL" | "PDF.NORMAL"
        | "IDF.NORMAL" | "CDF.F" | "SIG.F" => &[N, N, N],
        _ => return None,
    })
}

fn invocation(name: &str, tys: &[Ty]) -> String {
    let args: Vec<&str> = tys.iter().map(|t| t.proto()).collect();
    format!("{name}({})", args.join(", "))
}

fn func_type(name: &str, args: &[Ty]) -> Result<Ty> {
    let (base, _) = split_min_valid(name);
    let n = args.len();
    if let Some(want) = fixed_args(base) {
        let want = &want[..n.min(want.len())];
        let ok = want
            .iter()
            .zip(args)
            .all(|(w, a)| w.is_numeric() == a.is_numeric());
        if !ok {
            let (lo, hi, _) = arity(base).unwrap_or((n, n, false));
            let full = fixed_args(base).unwrap_or(&[]);
            let candidates: Vec<String> = (lo..=hi.min(full.len()))
                .map(|k| invocation(base, &full[..k]))
                .collect();
            return Err(Error::semantic(if candidates.len() == 1 {
                format!(
                    "Type mismatch invoking {} as {}.",
                    candidates[0],
                    invocation(base, args)
                )
            } else {
                format!(
                    "Function invocation {} does not match any known function.  Candidates are:\n{}.",
                    invocation(base, args),
                    candidates.join("\n")
                )
            }));
        }
    }
    let same_type = |what: &str| -> Result<Ty> {
        let first = args.first().copied().unwrap_or(Ty::Number);
        if args.iter().any(|a| a.is_numeric() != first.is_numeric()) {
            return Err(Error::semantic(format!(
                "Function invocation {} does not match any known function.  The arguments to {base} must all be {what}.",
                invocation(base, args)
            )));
        }
        Ok(if first.is_numeric() {
            Ty::Number
        } else {
            Ty::String
        })
    };
    Ok(match base {
        "LOWER" | "UPCASE" | "LPAD" | "RPAD" | "LTRIM" | "RTRIM" | "REPLACE" | "STRUNC"
        | "SUBSTR" | "VALUELABEL" => Ty::String,
        "CONCAT" => {
            if let Some(bad) = args.iter().find(|a| a.is_numeric()) {
                return Err(Error::semantic(format!(
                    "Type mismatch invoking CONCAT(string[, string]...) as {}. This argument has type '{}' but 'string' is required.",
                    invocation(base, args),
                    bad.proto()
                )));
            }
            Ty::String
        }
        "SUM" | "MEAN" | "MEDIAN" | "SD" | "VARIANCE" | "CFVAR" => {
            if args.iter().any(|a| !a.is_numeric()) {
                return Err(Error::semantic(format!(
                    "Type mismatch invoking {base}(number[, number]...) as {}.",
                    invocation(base, args)
                )));
            }
            Ty::Number
        }
        "MIN" | "MAX" => same_type("numbers or all strings")?,
        "ANY" | "RANGE" => {
            same_type("numbers or all strings")?;
            Ty::Boolean
        }
        "MISSING" | "SYSMIS" => Ty::Boolean,
        "VALUE" | "LAG" => match args.first() {
            Some(Ty::String) => Ty::String,
            _ => Ty::Number,
        },
        _ => Ty::Number,
    })
}

/// The type of a resolved expression, with PSPP's operand checks: arithmetic
/// and logical operators take numbers, comparisons take two operands of the
/// same type, and functions take the argument types they are defined with.
/// Before this check a type mismatch evaluated to system-missing in silence.
pub fn type_of(expr: &Expr, scope: &Scope) -> Result<Ty> {
    let var_ty = |name: &str| -> Ty {
        match scope.data.dict.by_name(name) {
            Some(i) if scope.data.dict.vars[i].var_type.is_string() => Ty::String,
            None if scope
                .scratch_var(name)
                .is_some_and(|s| s.var_type.is_string()) =>
            {
                Ty::String
            }
            _ => Ty::Number,
        }
    };
    let numeric_pair = |op: &str, a: &Expr, b: &Expr| -> Result<()> {
        let (ta, tb) = (type_of(a, scope)?, type_of(b, scope)?);
        if !ta.is_numeric() || !tb.is_numeric() {
            return Err(Error::semantic(format!(
                "Both operands of {op} must be numeric. The operands have types '{}' and '{}'.",
                ta.proto(),
                tb.proto()
            )));
        }
        Ok(())
    };
    let same_pair = |op: &str, a: &Expr, b: &Expr| -> Result<Ty> {
        let (ta, tb) = (type_of(a, scope)?, type_of(b, scope)?);
        if ta.is_numeric() != tb.is_numeric() {
            return Err(Error::semantic(format!(
                "Both operands of {op} must have the same type. The operands have types '{}' and '{}'.",
                ta.proto(),
                tb.proto()
            )));
        }
        Ok(Ty::Boolean)
    };
    Ok(match expr {
        Expr::Num(_) | Expr::Sysmis | Expr::CaseNum => Ty::Number,
        Expr::Str(_) => Ty::String,
        // A scratch variable is numeric unless STRING declared it.
        Expr::Var(name) | Expr::Scratch(name) => var_ty(name),
        Expr::VarRange(..) => Ty::Number,
        Expr::Vector(members, index) => {
            if !type_of(index, scope)?.is_numeric() {
                return Err(Error::semantic(
                    "A vector index must be numeric.".to_string(),
                ));
            }
            members.first().map(|m| var_ty(m)).unwrap_or(Ty::Number)
        }
        Expr::Neg(e) => {
            let t = type_of(e, scope)?;
            if !t.is_numeric() {
                return Err(Error::semantic(format!(
                    "The unary - operator requires a numeric operand. The operand of - has type '{}'.",
                    t.proto()
                )));
            }
            Ty::Number
        }
        Expr::Not(e) => {
            let t = type_of(e, scope)?;
            if !t.is_numeric() {
                return Err(Error::semantic(format!(
                    "The unary NOT operator requires a numeric operand. The operand of NOT has type '{}'.",
                    t.proto()
                )));
            }
            Ty::Boolean
        }
        Expr::Add(a, b) => {
            numeric_pair("+", a, b)?;
            Ty::Number
        }
        Expr::Sub(a, b) => {
            numeric_pair("-", a, b)?;
            Ty::Number
        }
        Expr::Mul(a, b) => {
            numeric_pair("*", a, b)?;
            Ty::Number
        }
        Expr::Div(a, b) => {
            numeric_pair("/", a, b)?;
            Ty::Number
        }
        Expr::Pow(a, b) => {
            numeric_pair("**", a, b)?;
            Ty::Number
        }
        Expr::And(a, b) => {
            numeric_pair("AND", a, b)?;
            Ty::Boolean
        }
        Expr::Or(a, b) => {
            numeric_pair("OR", a, b)?;
            Ty::Boolean
        }
        Expr::Eq(a, b) => same_pair("=", a, b)?,
        Expr::Ne(a, b) => same_pair("~=", a, b)?,
        Expr::Lt(a, b) => same_pair("<", a, b)?,
        Expr::Le(a, b) => same_pair("<=", a, b)?,
        Expr::Gt(a, b) => same_pair(">", a, b)?,
        Expr::Ge(a, b) => same_pair(">=", a, b)?,
        Expr::Func(name, args) => {
            let tys = args
                .iter()
                .map(|a| type_of(a, scope))
                .collect::<Result<Vec<_>>>()?;
            func_type(name, &tys)?
        }
    })
}

/// What a command needs an expression to be.
#[derive(Clone, Copy, Debug)]
pub enum Want<'a> {
    /// A condition (IF, DO IF, SELECT IF, LOOP IF).
    Boolean,
    /// A value for an existing variable or scratch variable of this type.
    Value(Ty),
    /// A value for a variable the command creates, which is numeric.
    NewVariable(&'a str),
}

/// Check that `expr` has the type `want` asks for, with PSPP's messages.
pub fn check_type(expr: &Expr, scope: &Scope, want: Want) -> Result<()> {
    let t = type_of(expr, scope)?;
    match want {
        Want::Boolean if !t.is_numeric() => Err(Error::semantic(format!(
            "Type mismatch: expression has {} type, but a boolean value is required here.",
            t.name()
        ))),
        Want::Value(Ty::String) if t != Ty::String => Err(Error::semantic(format!(
            "Type mismatch: expression has type '{}', but a string value is required.",
            t.name()
        ))),
        Want::Value(w) if w.is_numeric() && !t.is_numeric() => Err(Error::semantic(format!(
            "Type mismatch: expression has type '{}', but a numeric value is required.",
            t.name()
        ))),
        Want::NewVariable(name) if !t.is_numeric() => Err(Error::semantic(format!(
            "This command tries to create a new variable {name} by assigning a string value to it, but this is not supported.  Use the STRING command to create the new variable with the correct width before assigning to it, e.g. STRING {name}(A20)."
        ))),
        _ => Ok(()),
    }
}

/// Parse the longest expression at the start of `tokens`, returning it and
/// how many tokens it used. IF uses this: its condition ends where the
/// target variable begins, with or without parentheses.
pub fn parse_prefix(tokens: &[Token]) -> Result<(Expr, usize)> {
    let mut p = Parser::new(tokens);
    let expr = p.parse_expr()?;
    Ok((expr, p.pos))
}
