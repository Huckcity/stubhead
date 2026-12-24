//! `COUNT`, `RECODE`, `MISSING VALUES`, `WEIGHT` and `FILTER`, following
//! PSPP's `count.c`, `recode.c`, `missing-values.c` and `value-parser.c`,
//! plus the scratch (`#name`) variables transformations share.
//!
//! Until v0.5.1 these skipped whatever they did not recognise, without a
//! word: `COUNT n = q1 TO q10 (1)` tallied q1 and q10 only, a second criteria
//! group (`a (1) b (9)`) was dropped, `(90 THRU HI)` meant nothing to COUNT
//! and MISSING VALUES, `RECODE a (1=2) / b (3=4)` stopped at the slash, and
//! `WEIGHT BY` a mistyped name ran unweighted. Everything here either follows
//! PSPP or stops with an error.

use std::collections::HashMap;

use stubhead_core::{
    Command, Error, Format, MissingRules, Result, Token, TokenKind, Value, VarType, Variable,
};

use crate::commands::{Cur, range_names};
use crate::expr::Val;
use crate::format::parse_date_string;
use crate::{CountPat, Instr, RecodeCmd, RecodeFrom, RecodeSpec, RecodeTo, Runtime, add_variable};

/// A `#name` variable: usable by transformations, never part of the file.
#[derive(Clone, Debug)]
pub struct ScratchVar {
    pub name: String,
    pub var_type: VarType,
    pub format: Format,
}

impl ScratchVar {
    /// The value before the first case: 0, or blanks for a string.
    pub fn initial(&self) -> Val {
        match self.var_type {
            VarType::Numeric => Val::Num(0.0),
            VarType::String(_) => Val::Str(String::new()),
        }
    }
}

pub fn is_scratch(name: &str) -> bool {
    name.starts_with('#')
}

fn err(msg: String) -> Error {
    Error::semantic(msg)
}

/// One value or `x THRU y`, with `LO`/`LOWEST` and `HI`/`HIGHEST`
/// (PSPP `parse_num_range`). `date` also accepts quoted values, read with the
/// variable's format as MISSING VALUES does.
fn num_range(
    rt: &mut Runtime,
    cur: &mut Cur,
    cmd: &Command,
    name: &str,
    quoted: Option<Format>,
) -> Result<(f64, f64)> {
    let low_open = cur.match_id("LO") || cur.match_kw("LOWEST");
    let x = if low_open {
        f64::NEG_INFINITY
    } else {
        number(cur, name, quoted)?
    };
    if !cur.match_id("THRU") {
        if low_open {
            return Err(err(format!(
                "{name}: LO or LOWEST must be part of a range."
            )));
        }
        return Ok((x, x));
    }
    let y = if cur.match_id("HI") || cur.match_kw("HIGHEST") {
        f64::INFINITY
    } else {
        number(cur, name, quoted)?
    };
    if y < x {
        rt.emit_diag(
            cmd.line,
            "warning",
            &format!(
                "{name}: The high end of the range ({y}) is below the low end ({x}).  The range will be treated as if reversed."
            ),
        );
        return Ok((y, x));
    }
    Ok((x, y))
}

fn number(cur: &mut Cur, name: &str, quoted: Option<Format>) -> Result<f64> {
    if let Some(format) = quoted
        && let Some(s) = cur.string()
    {
        return s
            .trim()
            .parse::<f64>()
            .ok()
            .or_else(|| parse_date_string(s, format.kind))
            .ok_or_else(|| err(format!("{name}: '{s}' is not a valid value here.")));
    }
    let sign = if cur.match_punct('-') {
        -1.0
    } else {
        cur.match_punct('+');
        1.0
    };
    cur.number()
        .map(|n| sign * n)
        .ok_or_else(|| err(format!("{name}: Syntax error expecting number.")))
}

fn expect(cur: &mut Cur, name: &str, c: char) -> Result<()> {
    if cur.match_punct(c) {
        Ok(())
    } else {
        Err(err(format!("{name}: Syntax error expecting `{c}'.")))
    }
}

/// The `(CONVERT)` mapping reads string input as numbers.
fn output_is_string(to: &RecodeTo, source_is_string: bool) -> bool {
    match to {
        RecodeTo::Value(Value::Str(_)) => true,
        RecodeTo::Copy => source_is_string,
        _ => false,
    }
}

impl Runtime<'_> {
    pub fn scratch_var(&self, name: &str) -> Option<&ScratchVar> {
        self.scratch_vars
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Record a scratch variable; a name already declared keeps its type.
    pub fn declare_scratch(&mut self, name: &str, var_type: VarType, format: Format) {
        if self.scratch_var(name).is_none() {
            self.scratch_vars.push(ScratchVar {
                name: name.to_string(),
                var_type,
                format,
            });
        }
    }

    /// Create the numeric variable a transformation assigns to, unless it
    /// exists. `initial` fills a new file variable before the command runs.
    pub fn ensure_target(&mut self, name: &str, initial: Val) {
        if is_scratch(name) {
            self.declare_scratch(name, VarType::Numeric, Format::f8_2());
        } else if self.data().dict.by_name(name).is_none() {
            let mut var = Variable::new(name, VarType::Numeric);
            var.print_format = Format::f8_2();
            var.write_format = var.print_format;
            add_variable(self.data_mut(), var, Some(initial));
        }
    }

    /// The type of a file or scratch variable, or `None` if there is none.
    pub fn var_type_of(&self, name: &str) -> Option<VarType> {
        if is_scratch(name) {
            return self.scratch_var(name).map(|s| s.var_type.clone());
        }
        let dict = &self.data().dict;
        dict.by_name(name).map(|i| dict.vars[i].var_type.clone())
    }

    /// Store a transformation's result in a file or scratch variable.
    pub fn assign_target(
        &mut self,
        name: &str,
        case: usize,
        value: Val,
        scratch: &mut HashMap<String, Val>,
    ) -> Result<()> {
        if !is_scratch(name) {
            return self.assign_case(name, case, value);
        }
        let value = match (self.scratch_var(name).map(|s| &s.var_type), value) {
            (Some(VarType::String(w)), Val::Str(s)) => {
                Val::Str(s.chars().take(*w as usize).collect())
            }
            (Some(VarType::String(_)), _) => Val::Str(String::new()),
            (_, v) => v,
        };
        scratch.insert(name.to_ascii_lowercase(), value);
        Ok(())
    }

    /// Existing variables up to `(`, in dictionary order for `a TO b`
    /// (PSPP `parse_variables`), with whether they are strings.
    fn source_vars(
        &self,
        cur: &mut Cur,
        command: &str,
        same_type: bool,
    ) -> Result<Vec<(String, bool)>> {
        let mut out: Vec<(String, bool)> = Vec::new();
        while let Some(w) = cur.peek_word() {
            let word = w.to_string();
            cur.next();
            let dict = &self.data().dict;
            if is_scratch(&word) {
                let t = self
                    .var_type_of(&word)
                    .ok_or_else(|| err(format!("{command}: {word} is not a variable name.")))?;
                out.push((word, t.is_string()));
            } else if word.eq_ignore_ascii_case("ALL") {
                out.extend(
                    dict.vars
                        .iter()
                        .map(|v| (v.name.clone(), v.var_type.is_string())),
                );
            } else {
                let start = dict
                    .by_name(&word)
                    .ok_or_else(|| err(format!("{command}: {word} is not a variable name.")))?;
                let mut end = start;
                if cur.match_id("TO") {
                    let end_w = cur.word().ok_or_else(|| {
                        err(format!("{command}: expecting a variable name after TO."))
                    })?;
                    end = dict.by_name(end_w).ok_or_else(|| {
                        err(format!("{command}: {end_w} is not a variable name."))
                    })?;
                    if start > end {
                        return Err(err(format!(
                            "{command}: {word} TO {end_w} is not valid syntax since {word} is after {end_w} in the dictionary."
                        )));
                    }
                }
                out.extend(
                    dict.vars[start..=end]
                        .iter()
                        .map(|v| (v.name.clone(), v.var_type.is_string())),
                );
            }
            cur.match_punct(',');
        }
        let Some((first, first_is_string)) = out.first() else {
            return Err(err(format!(
                "{command}: Syntax error expecting variable name."
            )));
        };
        if same_type && let Some((other, _)) = out.iter().find(|(_, s)| s != first_is_string) {
            return Err(err(format!(
                "{command}: {first} and {other} are not the same type.  All variables in this variable list must be of the same type."
            )));
        }
        Ok(out)
    }

    /// `COUNT target = vars (criteria) [vars (criteria)…] [/ target = …]`.
    pub fn count(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        loop {
            let target = cur
                .word()
                .ok_or_else(|| err("COUNT: Syntax error expecting identifier.".to_string()))?
                .to_string();
            if self.var_type_of(&target).is_some_and(|t| t.is_string()) {
                return Err(err(
                    "COUNT: Destination cannot be a string variable.".to_string()
                ));
            }
            expect(&mut cur, "COUNT", '=')?;
            let mut groups: Vec<(Vec<String>, Vec<CountPat>)> = Vec::new();
            loop {
                let vars = self.source_vars(&mut cur, "COUNT", true)?;
                let string = vars[0].1;
                expect(&mut cur, "COUNT", '(')?;
                let mut patterns = Vec::new();
                loop {
                    if cur.match_kw("MISSING") {
                        patterns.push(CountPat::Missing);
                    } else if string {
                        let s = cur.string().ok_or_else(|| {
                            err("COUNT: Syntax error expecting string.".to_string())
                        })?;
                        patterns.push(CountPat::Value(Value::Str(s.to_string())));
                    } else if cur.match_kw("SYSMIS") {
                        patterns.push(CountPat::Sysmis);
                    } else {
                        let (lo, hi) = num_range(self, &mut cur, cmd, "COUNT", None)?;
                        patterns.push(CountPat::Range(lo, hi));
                    }
                    cur.match_punct(',');
                    if cur.match_punct(')') {
                        break;
                    }
                }
                groups.push((vars.into_iter().map(|v| v.0).collect(), patterns));
                if cur.at_end() || cur.peek_punct('/') {
                    break;
                }
            }
            self.ensure_target(&target, Val::Num(0.0));
            self.instrs.push(Instr::Count { target, groups });
            if cur.at_end() {
                return Ok(());
            }
            expect(&mut cur, "COUNT", '/')?;
        }
    }

    /// `RECODE vars (in=out)… [INTO vars] [/ vars …]`.
    pub fn recode(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        loop {
            self.recode_one(cmd, &mut cur)?;
            if cur.at_end() {
                return Ok(());
            }
            expect(&mut cur, "RECODE", '/')?;
        }
    }

    fn recode_one(&mut self, cmd: &Command, cur: &mut Cur) -> Result<()> {
        let sources = self.source_vars(cur, "RECODE", true)?;
        let string_in = sources[0].1;
        let sources: Vec<String> = sources.into_iter().map(|v| v.0).collect();

        let mut specs: Vec<RecodeSpec> = Vec::new();
        let mut string_out: Option<bool> = None;
        expect(cur, "RECODE", '(')?;
        loop {
            let first = specs.len();
            if cur.match_kw("CONVERT") {
                if !string_in {
                    return Err(err(
                        "RECODE: CONVERT requires string input values.".to_string()
                    ));
                }
                specs.push(RecodeSpec {
                    from: RecodeFrom::Convert,
                    to: RecodeTo::Convert,
                });
            } else {
                let mut froms = Vec::new();
                loop {
                    froms.push(self.recode_from(cmd, cur, string_in)?);
                    cur.match_punct(',');
                    if cur.match_punct('=') {
                        break;
                    }
                }
                let to = recode_to(cur)?;
                specs.extend(froms.into_iter().map(|from| RecodeSpec {
                    from,
                    to: to.clone(),
                }));
            }
            let out = output_is_string(&specs[first].to, string_in);
            if string_out.is_some_and(|prev| prev != out) {
                return Err(err(
                    "RECODE: Output values must be all numeric or all string.".to_string(),
                ));
            }
            string_out = Some(out);
            expect(cur, "RECODE", ')')?;
            if !cur.match_punct('(') {
                break;
            }
        }
        let string_out = string_out.unwrap_or(false);

        let targets = if cur.match_id("INTO") {
            let mut list: Vec<String> = Vec::new();
            while let Some(w) = cur.word() {
                if cur.match_id("TO") {
                    let end = cur.word().ok_or_else(|| {
                        err("RECODE: expecting a variable name after TO.".to_string())
                    })?;
                    let dict = &self.data().dict;
                    match (dict.by_name(w), dict.by_name(end)) {
                        (Some(a), Some(b)) if a <= b => {
                            list.extend(dict.vars[a..=b].iter().map(|v| v.name.clone()));
                        }
                        _ => list.extend(range_names(w, end)),
                    }
                } else {
                    list.push(w.to_string());
                }
                cur.match_punct(',');
            }
            if list.len() != sources.len() {
                return Err(err(format!(
                    "RECODE: Source and target variable counts must match.  There {} and {}.",
                    plural(sources.len(), "source variable"),
                    count_of(list.len(), "target variable"),
                )));
            }
            Some(list)
        } else {
            if string_in != string_out {
                let (i, o) = if string_out {
                    ("numeric", "string")
                } else {
                    ("string", "numeric")
                };
                return Err(err(format!(
                    "RECODE: INTO is required with {i} input values and {o} output values."
                )));
            }
            None
        };

        let widest = specs
            .iter()
            .filter_map(|s| match &s.to {
                RecodeTo::Value(Value::Str(s)) => Some(s.len().max(1)),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        for name in targets.as_ref().unwrap_or(&sources) {
            match self.var_type_of(name) {
                None if string_out => {
                    return Err(err(format!(
                        "RECODE: All string variables specified on INTO must already exist.  (Use the STRING command to create a string variable.)  There is no variable named {name}."
                    )));
                }
                None => {}
                Some(VarType::Numeric) if string_out => {
                    return Err(err(format!(
                        "RECODE: Type mismatch: cannot store string data in numeric variable {name}."
                    )));
                }
                Some(VarType::String(_)) if !string_out => {
                    return Err(err(format!(
                        "RECODE: Type mismatch: cannot store numeric data in string variable {name}."
                    )));
                }
                Some(VarType::String(w)) if widest > w as usize => {
                    return Err(err(format!(
                        "RECODE: At least one target variable is too narrow for the output values.  An output value has width {widest}, but target variable {name} only has width {w}."
                    )));
                }
                Some(_) => {}
            }
        }
        for name in targets.iter().flatten() {
            self.ensure_target(name, Val::Sysmis);
        }
        self.instrs.push(Instr::Recode(RecodeCmd {
            sources,
            targets,
            specs,
            string_out,
        }));
        Ok(())
    }

    fn recode_from(&mut self, cmd: &Command, cur: &mut Cur, string_in: bool) -> Result<RecodeFrom> {
        if cur.match_kw("ELSE") {
            return Ok(RecodeFrom::Else);
        }
        if cur.match_kw("MISSING") {
            return Ok(RecodeFrom::Missing);
        }
        if string_in {
            let s = cur
                .string()
                .ok_or_else(|| err("RECODE: Syntax error expecting string.".to_string()))?;
            if cur.match_id("THRU") {
                return Err(err(
                    "RECODE: THRU is not allowed with string variables.".to_string()
                ));
            }
            return Ok(RecodeFrom::Value(Value::Str(s.to_string())));
        }
        if cur.match_kw("SYSMIS") {
            return Ok(RecodeFrom::Sysmis);
        }
        let (lo, hi) = num_range(self, cur, cmd, "RECODE", None)?;
        Ok(RecodeFrom::Range(lo, hi))
    }

    /// `MISSING VALUES vars (values) [/ vars (values)]…`.
    pub fn missing_values(&mut self, cmd: &Command) -> Result<()> {
        const NAME: &str = "MISSING VALUES";
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_kw("VALUES");
        while !cur.at_end() {
            if cur.match_punct('/') {
                continue;
            }
            let vars = self.source_vars(&mut cur, NAME, false)?;
            if let Some((name, _)) = vars.iter().find(|v| is_scratch(&v.0)) {
                return Err(err(format!(
                    "{NAME}: scratch variable {name} not allowed here."
                )));
            }
            expect(&mut cur, NAME, '(')?;
            let rules = if vars[0].1 {
                let mut list: Vec<String> = Vec::new();
                while !cur.match_punct(')') {
                    let s = cur
                        .string()
                        .ok_or_else(|| err(format!("{NAME}: Syntax error expecting string.")))?;
                    list.push(s.to_string());
                    cur.match_punct(',');
                }
                if list.len() > 3 {
                    return Err(err(format!(
                        "{NAME}: Too many string missing values.  At most three individual values are allowed."
                    )));
                }
                if list.is_empty() {
                    MissingRules::None
                } else {
                    MissingRules::Strings(list)
                }
            } else {
                let format = {
                    let dict = &self.data().dict;
                    dict.by_name(&vars[0].0).map(|i| dict.vars[i].print_format)
                };
                let mut single: Vec<f64> = Vec::new();
                let mut range: Option<(f64, f64)> = None;
                let mut too_many = false;
                while !cur.match_punct(')') {
                    let (lo, hi) = num_range(self, &mut cur, cmd, NAME, format)?;
                    if lo == hi {
                        single.push(lo);
                    } else {
                        too_many |= range.is_some();
                        range = Some((lo, hi));
                    }
                    cur.match_punct(',');
                }
                if too_many || single.len() > if range.is_some() { 1 } else { 3 } {
                    return Err(err(format!(
                        "{NAME}: Too many numeric missing values.  At most three individual values or one value and one range are allowed."
                    )));
                }
                match (range, single.as_slice()) {
                    (None, []) => MissingRules::None,
                    (None, [x]) => MissingRules::One(*x),
                    (None, _) => MissingRules::Discrete(single),
                    (Some((lo, hi)), []) => MissingRules::Range(lo, hi),
                    (Some((lo, hi)), [x, ..]) => MissingRules::RangePlus {
                        lo,
                        hi,
                        discrete: *x,
                    },
                }
            };
            for (name, is_string) in &vars {
                match &rules {
                    MissingRules::None => {}
                    MissingRules::Strings(list) => {
                        let Some(VarType::String(w)) = self.var_type_of(name) else {
                            return Err(err(format!(
                                "{NAME}: Cannot assign string missing values to numeric variable {name}."
                            )));
                        };
                        if list.iter().any(|s| s.trim_end().len() > w as usize) {
                            return Err(err(format!(
                                "{NAME}: Missing values are too long to assign to variable {name} with width {w}."
                            )));
                        }
                    }
                    _ if *is_string => {
                        return Err(err(format!(
                            "{NAME}: Cannot assign numeric missing values to string variable {name}."
                        )));
                    }
                    _ => {}
                }
            }
            for (name, _) in &vars {
                if let Some(i) = self.data().dict.by_name(name) {
                    self.data_mut().dict.vars[i].missing = rules.clone();
                }
            }
        }
        Ok(())
    }

    /// The numeric variable after `WEIGHT BY` / `FILTER BY`, or `None` for
    /// `OFF`. An unknown name used to switch weighting or filtering off.
    fn by_variable(&self, cmd: &Command, command: &str) -> Result<Option<usize>> {
        let mut cur = Cur::new(&cmd.tokens);
        if cur.match_id("OFF") {
            return end_of(&cur, command).map(|()| None);
        }
        cur.match_id("BY");
        let word = cur
            .word()
            .ok_or_else(|| err(format!("{command}: Syntax error expecting OFF or BY.")))?;
        let dict = &self.data().dict;
        let Some(idx) = dict.by_name(word) else {
            // `WEIGHT BY OFF.` has always been accepted here.
            if word.eq_ignore_ascii_case("OFF") {
                return Ok(None);
            }
            return Err(err(format!("{command}: {word} is not a variable name.")));
        };
        if dict.vars[idx].var_type.is_string() {
            return Err(err(format!(
                "{command}: The {} variable must be numeric.",
                if command == "WEIGHT" {
                    "weighting"
                } else {
                    "filter"
                }
            )));
        }
        end_of(&cur, command).map(|()| Some(idx))
    }

    pub fn weight(&mut self, cmd: &Command) -> Result<()> {
        let idx = self.by_variable(cmd, "WEIGHT")?;
        self.data_mut().dict.weight = idx;
        Ok(())
    }

    pub fn filter(&mut self, cmd: &Command) -> Result<()> {
        let idx = self.by_variable(cmd, "FILTER")?;
        self.data_mut().dict.filter = idx;
        Ok(())
    }
}

fn end_of(cur: &Cur, command: &str) -> Result<()> {
    if cur.at_end() {
        Ok(())
    } else {
        Err(err(format!(
            "{command}: Syntax error expecting end of command."
        )))
    }
}

fn recode_to(cur: &mut Cur) -> Result<RecodeTo> {
    if cur.match_kw("COPY") {
        return Ok(RecodeTo::Copy);
    }
    if cur.match_kw("SYSMIS") {
        return Ok(RecodeTo::Sysmis);
    }
    if let Some(s) = cur.string() {
        return Ok(RecodeTo::Value(Value::Str(s.to_string())));
    }
    let is_number = |t: Option<&Token>| matches!(t.map(|t| &t.kind), Some(TokenKind::Number(_)));
    if is_number(cur.peek())
        || ((cur.peek_punct('-') || cur.peek_punct('+')) && is_number(cur.peek_at(1)))
    {
        return number(cur, "RECODE", None).map(|n| RecodeTo::Value(Value::Num(n)));
    }
    Err(err(
        "RECODE: Syntax error expecting output value.".to_string()
    ))
}

fn count_of(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn plural(n: usize, what: &str) -> String {
    format!(
        "{} {}",
        if n == 1 { "is" } else { "are" },
        count_of(n, what)
    )
}
