//! `RANK`, following PSPP's `rank.c` (the oracle is `rank.at`).
//!
//! Until 26 Dec 2026 `/FRACTION` was skipped, `SPLIT FILE` and `FILTER` were
//! ignored, `RANK a b (D)` ranked only `b` downwards, weights below 1 got the
//! ranks meant for whole cases, and a misspelt subcommand or `/TIES` value
//! was passed over. None of it gave an error.

use std::cmp::Ordering;

use stubhead_core::{
    Cell as OutCell, ColumnValues, Command, Error, Format, FormatKind, Measure, OutputItem, Result,
    Table, VarType, Variable,
};

use crate::Runtime;
use crate::aggregate::{Cell, cell, key_cmp};
use crate::commands::{Cur, parse_var_list};
use crate::impls::inv_normal_cdf;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Func {
    Rank,
    Normal,
    Percent,
    Rfraction,
    Proportion,
    N,
    Ntiles(u32),
    Savage,
}

impl Func {
    fn name(self) -> &'static str {
        match self {
            Func::Rank => "RANK",
            Func::Normal => "NORMAL",
            Func::Percent => "PERCENT",
            Func::Rfraction => "RFRACTION",
            Func::Proportion => "PROPORTION",
            Func::N => "N",
            Func::Ntiles(_) => "NTILES",
            Func::Savage => "SAVAGE",
        }
    }
    fn format(self) -> Format {
        let (w, d) = match self {
            Func::Rank => (9, 3),
            Func::Percent => (6, 2),
            Func::N => (6, 0),
            Func::Ntiles(_) => (3, 0),
            Func::Savage => (8, 4),
            Func::Normal | Func::Rfraction | Func::Proportion => (6, 4),
        };
        Format::new(FormatKind::F, w, d)
    }
}

#[derive(Clone, Copy)]
enum Ties {
    Mean,
    Low,
    High,
    Condense,
}

#[derive(Clone, Copy)]
enum Fraction {
    Blom,
    Tukey,
    Vw,
    Rankit,
}

impl Fraction {
    fn name(self) -> &'static str {
        match self {
            Fraction::Blom => "BLOM",
            Fraction::Tukey => "TUKEY",
            Fraction::Vw => "VW",
            Fraction::Rankit => "RANKIT",
        }
    }
}

/// One group of tied cases: weight `c`, cumulative weight `cc` including it
/// and `cc_1` before it, the group's number `i`, and `w`, the total weight.
struct Tie {
    c: f64,
    cc: f64,
    cc_1: f64,
    i: f64,
    w: f64,
}

impl Tie {
    /// With a tie weight below 1 there is no whole case to rank, so the `+ 1`
    /// goes (PSPP's `rank_rank`).
    fn rank(&self, ties: Ties) -> f64 {
        let one = if self.c >= 1.0 { 1.0 } else { 0.0 };
        match ties {
            Ties::Low => self.cc_1 + one,
            Ties::High => self.cc,
            Ties::Mean => self.cc_1 + (self.c + one) / 2.0,
            Ties::Condense => self.i,
        }
    }

    /// NaN when the estimate is not positive, as PSPP gives system-missing.
    fn proportion(&self, ties: Ties, fraction: Fraction) -> f64 {
        let (r, w) = (self.rank(ties), self.w);
        let f = match fraction {
            Fraction::Blom => (r - 3.0 / 8.0) / (w + 0.25),
            Fraction::Rankit => (r - 0.5) / w,
            Fraction::Tukey => (r - 1.0 / 3.0) / (w + 1.0 / 3.0),
            Fraction::Vw => r / (w + 1.0),
        };
        if f > 0.0 { f } else { f64::NAN }
    }
}

/// Expected values of exponential order statistics. The tie groups ask for
/// them in rising order, so one running sum covers the whole file.
struct Savage {
    w_star: f64,
    j: u64,
    sum: f64,
}

impl Savage {
    fn new(w: f64) -> Self {
        Savage {
            w_star: w.ceil(),
            j: 0,
            sum: 0.0,
        }
    }
    fn ee(&mut self, j: u64) -> f64 {
        while self.j < j {
            self.j += 1;
            self.sum += 1.0 / (self.w_star + 1.0 - self.j as f64);
        }
        self.sum
    }
    fn score(&mut self, t: &Tie) -> f64 {
        let (i_1, i_2) = (t.cc_1.floor(), t.cc.floor());
        let (g_1, g_2) = (t.cc_1 - i_1, t.cc - i_2);
        let (i_1, i_2) = (i_1 as u64, i_2 as u64);
        let first = self.ee(i_1 + 1);
        if i_1 == i_2 {
            return first - 1.0;
        }
        let mut total = (1.0 - g_1) * first;
        for j in i_1 + 2..=i_2 {
            total += self.ee(j);
        }
        // The last term is infinite when its factor is zero.
        if g_2 != 0.0 {
            total += g_2 * self.ee(i_2 + 1);
        }
        total / t.c - 1.0
    }
}

struct Spec {
    func: Func,
    names: Vec<String>,
}

fn fail<T>(msg: impl std::fmt::Display) -> Result<T> {
    Err(Error::semantic(format!("RANK: {msg}")))
}

fn expect_eq(cur: &mut Cur) -> Result<()> {
    if cur.match_assign() {
        Ok(())
    } else {
        fail("Syntax error expecting `='.")
    }
}

/// Consume the first of `words` (which may be abbreviated) that matches.
fn choice(cur: &mut Cur, words: &[&str], list: &str) -> Result<usize> {
    match words.iter().position(|w| cur.match_kw(w)) {
        Some(i) => Ok(i),
        None => fail(format!("Syntax error expecting {list}.")),
    }
}

/// `R` + the variable's first 7 characters, then `RAN001`…, then `RNKRA01`….
fn choose_name(func: &str, src: &str, used: &[String]) -> Result<String> {
    let first = src.chars().take(7).collect::<String>();
    std::iter::once(format!("{}{first}", &func[..1]))
        .chain((1..=999).map(|i| format!("{}{i:03}", &func[..func.len().min(3)])))
        .chain((1..=99).map(|i| format!("RNK{}{i:02}", &func[..func.len().min(2)])))
        .find(|c| !is_used(used, c))
        .ok_or_else(|| {
            Error::semantic(format!(
                "RANK: Cannot generate variable name for ranking {src} with {func}.  All candidates in use."
            ))
        })
}

fn is_used(used: &[String], name: &str) -> bool {
    used.iter().any(|u| u.eq_ignore_ascii_case(name))
}

impl Runtime<'_> {
    pub fn rank(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        let at = cur.save();
        if cur.match_kw("VARIABLES") && !cur.match_assign() {
            // A variable may itself be called `var`.
            cur.restore(at);
            if cur
                .peek_word()
                .is_some_and(|w| w.eq_ignore_ascii_case("VARIABLES"))
            {
                return fail("Syntax error expecting `='.");
            }
        }

        // The variables. A direction covers every variable listed since the
        // one before it: `RANK a b (D)` ranks both downwards.
        let mut vars: Vec<(usize, bool)> = Vec::new();
        while !cur.at_end() && !cur.peek_punct('/') {
            if cur.match_punct(',') {
                continue;
            }
            if cur
                .peek_word()
                .is_some_and(|w| w.eq_ignore_ascii_case("BY"))
            {
                break;
            }
            let start = cur.save();
            let mut end = start;
            while cur.peek().is_some()
                && !['/', '(', ')', '='].iter().any(|&c| cur.peek_punct(c))
                && !cur
                    .peek_word()
                    .is_some_and(|w| w.eq_ignore_ascii_case("BY"))
            {
                cur.next();
                end = cur.save();
            }
            let mut names = Cur::new(&cmd.tokens[start..end]);
            let listed = parse_var_list(self.data(), &mut names, true)
                .map_err(|e| Error::semantic(format!("RANK: {e}")))?;
            if listed.is_empty() || !names.at_end() {
                return fail("Syntax error expecting variable name.");
            }
            let mut down = false;
            if cur.match_punct('(') {
                down = match cur.word().map(str::to_ascii_uppercase).as_deref() {
                    Some("A" | "UP" | "ASCENDING") => false,
                    Some("D" | "DOWN" | "DESCENDING") => true,
                    _ => return fail("Syntax error expecting A or D."),
                };
                if !cur.match_punct(')') {
                    return fail("Syntax error expecting `)'.");
                }
            }
            let all = cmd.tokens[start..end].iter().any(|t| t.is_word("ALL"));
            for v in listed {
                let var = &self.data().dict.vars[v];
                if var.is_numeric() {
                    vars.push((v, down));
                } else if !all {
                    return fail(format!(
                        "{} is a string variable. Only numeric variables can be ranked.",
                        var.name
                    ));
                }
            }
        }
        if vars.is_empty() {
            return fail("Syntax error expecting variable name.");
        }
        let mut by: Vec<usize> = Vec::new();
        if cur.match_id("BY") {
            by = parse_var_list(self.data(), &mut cur, false)
                .map_err(|e| Error::semantic(format!("RANK: {e}")))?;
            if by.is_empty() {
                return fail("Syntax error expecting variable name.");
            }
        }

        // Every name in use, counting variables made after TEMPORARY.
        let mut used: Vec<String> = Vec::new();
        used.extend(self.data().dict.vars.iter().map(|v| v.name.clone()));
        if let Some(snap) = &self.temporary {
            used.extend(snap.data.dict.vars.iter().map(|v| v.name.clone()));
        }

        let mut specs: Vec<Spec> = Vec::new();
        let mut ties = Ties::Mean;
        let mut fraction = Fraction::Blom;
        let mut print = true;
        let mut include = self.session.settings.include_user_missing;
        while !cur.at_end() {
            if !cur.match_punct('/') {
                return fail("Syntax error expecting `/'.");
            }
            if cur.match_kw("TIES") {
                expect_eq(&mut cur)?;
                ties = [Ties::Mean, Ties::Low, Ties::High, Ties::Condense][choice(
                    &mut cur,
                    &["MEAN", "LOW", "HIGH", "CONDENSE"],
                    "MEAN, LOW, HIGH, or CONDENSE",
                )?];
                continue;
            }
            if cur.match_kw("FRACTION") {
                expect_eq(&mut cur)?;
                fraction = [
                    Fraction::Blom,
                    Fraction::Tukey,
                    Fraction::Vw,
                    Fraction::Rankit,
                ][choice(
                    &mut cur,
                    &["BLOM", "TUKEY", "VW", "RANKIT"],
                    "BLOM, TUKEY, VW, or RANKIT",
                )?];
                continue;
            }
            if cur.match_kw("PRINT") {
                expect_eq(&mut cur)?;
                print = choice(&mut cur, &["YES", "NO"], "YES or NO")? == 0;
                continue;
            }
            if cur.match_kw("MISSING") {
                expect_eq(&mut cur)?;
                include = choice(&mut cur, &["INCLUDE", "EXCLUDE"], "INCLUDE or EXCLUDE")? == 0;
                continue;
            }
            let func = match choice(
                &mut cur,
                &[
                    "RANK",
                    "NORMAL",
                    "RFRACTION",
                    "N",
                    "SAVAGE",
                    "PERCENT",
                    "PROPORTION",
                    "NTILES",
                ],
                "RANK, NORMAL, RFRACTION, N, SAVAGE, PERCENT, PROPORTION, or NTILES",
            )? {
                0 => Func::Rank,
                1 => Func::Normal,
                2 => Func::Rfraction,
                3 => Func::N,
                4 => Func::Savage,
                5 => Func::Percent,
                6 => Func::Proportion,
                _ => {
                    if !cur.match_punct('(') {
                        return fail("Syntax error expecting `('.");
                    }
                    let k = match cur.number() {
                        Some(k) if k >= 1.0 && k.fract() == 0.0 && k <= f64::from(i32::MAX) => {
                            k as u32
                        }
                        _ => {
                            return fail("Syntax error expecting positive integer for NTILES.");
                        }
                    };
                    if !cur.match_punct(')') {
                        return fail("Syntax error expecting `)'.");
                    }
                    Func::Ntiles(k)
                }
            };
            let mut names = Vec::new();
            if cur.match_id("INTO") {
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_punct(',') {
                        continue;
                    }
                    let Some(name) = cur.word().map(str::to_string) else {
                        return fail("Syntax error expecting variable name.");
                    };
                    if names.len() >= vars.len() {
                        return fail("Too many variables in INTO clause.");
                    }
                    if is_used(&used, &name) {
                        return fail(
                            if specs
                                .iter()
                                .flat_map(|s: &Spec| &s.names)
                                .chain(&names)
                                .any(|n| n.eq_ignore_ascii_case(&name))
                            {
                                format!("Duplicate variable name {name}.")
                            } else {
                                format!("Variable {name} already exists.")
                            },
                        );
                    }
                    used.push(name.clone());
                    names.push(name);
                }
            }
            specs.push(Spec { func, names });
        }
        if specs.is_empty() {
            specs.push(Spec {
                func: Func::Rank,
                names: Vec::new(),
            });
        }
        // Names are made up only once every INTO has been read.
        for spec in &mut specs {
            for &(v, _) in &vars[spec.names.len()..] {
                let src = &self.data().dict.vars[v].name;
                let name = choose_name(spec.func.name(), src, &used)?;
                used.push(name.clone());
                spec.names.push(name);
            }
        }

        let data = self.data();
        let by_names = by
            .iter()
            .map(|&g| data.dict.vars[g].name.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if print {
            let has_fraction = |f: Func| matches!(f, Func::Normal | Func::Proportion);
            let any_fraction = specs.iter().any(|s| has_fraction(s.func));
            let mut head: Vec<String> = vec![
                "Existing Variable".into(),
                "New Variable".into(),
                "Function".into(),
            ];
            if any_fraction {
                head.push("Fraction".into());
            }
            if !by.is_empty() {
                head.push("Grouping Variables".into());
            }
            let mut table = Table::new("Variables Created by RANK", head);
            for spec in &specs {
                for (&(v, _), name) in vars.iter().zip(&spec.names) {
                    let mut row = vec![
                        data.dict.vars[v].name.clone(),
                        name.clone(),
                        spec.func.name().to_string(),
                    ];
                    if any_fraction {
                        row.push(if has_fraction(spec.func) {
                            fraction.name().to_string()
                        } else {
                            String::new()
                        });
                    }
                    if !by.is_empty() {
                        row.push(by_names.clone());
                    }
                    table.push_row(row.into_iter().map(OutCell::Text).collect());
                }
            }
            self.session.emit(OutputItem::Table(table));
        }

        // The groups to rank within: SPLIT FILE groups are runs of cases, BY
        // groups are found wherever their cases sit.
        let data = self.data();
        let n = data.n_cases();
        let keep = self.case_keep(data.dict.filter);
        let weight = |case: usize| match data.dict.weight.map(|w| &data.columns[w].values) {
            Some(ColumnValues::Num(w)) => w.get(case).copied().unwrap_or(f64::NAN),
            _ => 1.0,
        };
        let key = |on: &[usize], case: usize| -> Vec<Cell> {
            on.iter().map(|&v| cell(data, v, case)).collect()
        };
        let cmp = |a: &[Cell], b: &[Cell]| {
            a.iter()
                .zip(b)
                .map(|(x, y)| key_cmp(x, y))
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        };
        let mut cases: Vec<(usize, Vec<Cell>, usize)> = Vec::new();
        let (mut run, mut last) = (0, None::<Vec<Cell>>);
        for case in (0..n).filter(|&c| keep[c] && weight(c) > 0.0) {
            let split = key(&data.dict.split, case);
            if last.as_ref().is_some_and(|l| cmp(l, &split).is_ne()) {
                run += 1;
            }
            last = Some(split);
            cases.push((run, key(&by, case), case));
        }
        cases.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| cmp(&a.1, &b.1)));
        let groups: Vec<Vec<usize>> = cases
            .chunk_by(|a, b| a.0 == b.0 && cmp(&a.1, &b.1).is_eq())
            .map(|g| g.iter().map(|c| c.2).collect())
            .collect();

        let mut created: Vec<(Variable, Vec<f64>)> = Vec::new();
        for (at, &(v, down)) in vars.iter().enumerate() {
            let src = &data.dict.vars[v];
            let mut out = vec![vec![f64::NAN; n]; specs.len()];
            for group in &groups {
                let mut items: Vec<(f64, f64, usize)> = group
                    .iter()
                    .filter_map(|&case| match cell(data, v, case) {
                        Cell::Num(x)
                            if !x.is_nan() && (include || !src.missing.is_missing_num(x)) =>
                        {
                            Some((x, weight(case), case))
                        }
                        _ => None,
                    })
                    .collect();
                items.sort_by(|a, b| {
                    let o = a.0.total_cmp(&b.0);
                    if down { o.reverse() } else { o }
                });
                let w: f64 = items.iter().map(|x| x.1).sum();
                let mut cc = 0.0;
                let mut savage = Savage::new(w);
                for (i, tied) in items.chunk_by(|a, b| a.0 == b.0).enumerate() {
                    let c: f64 = tied.iter().map(|x| x.1).sum();
                    let t = Tie {
                        c,
                        cc: cc + c,
                        cc_1: cc,
                        i: (i + 1) as f64,
                        w,
                    };
                    cc = t.cc;
                    let mut score = None;
                    for (spec, out) in specs.iter().zip(&mut out) {
                        let x = match spec.func {
                            Func::Rank => t.rank(ties),
                            Func::Rfraction => t.rank(ties) / w,
                            Func::Percent => t.rank(ties) * 100.0 / w,
                            Func::Proportion => t.proportion(ties, fraction),
                            Func::Normal => inv_normal_cdf(t.proportion(ties, fraction)),
                            Func::N => w,
                            Func::Ntiles(k) => {
                                (t.rank(ties) * f64::from(k) / (w + 1.0)).floor() + 1.0
                            }
                            Func::Savage => *score.get_or_insert_with(|| savage.score(&t)),
                        };
                        for item in tied {
                            out[item.2] = x;
                        }
                    }
                }
            }
            for (spec, out) in specs.iter().zip(out) {
                let mut var = Variable::new(spec.names[at].clone(), VarType::Numeric);
                var.print_format = spec.func.format();
                var.write_format = var.print_format;
                var.measure = if spec.func == Func::N {
                    Measure::Scale
                } else {
                    Measure::Ordinal
                };
                var.label = if by.is_empty() {
                    format!("{} of {}", spec.func.name(), src.name)
                } else {
                    format!("{} of {} by {by_names}", spec.func.name(), src.name)
                };
                created.push((var, out));
            }
        }
        for (var, values) in created {
            self.write_permanent_numeric_var(var, &values);
        }
        Ok(())
    }
}
