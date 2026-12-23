//! Subcommand grammar for the everyday procedures.
//!
//! The procedures parse their own subcommands by exact name, so before this
//! table `/STAT=SEM`, `/CRI=CI(.90)` or `/POS=TUK` were dropped without a word,
//! and a typo such as `/STATISITCS=ALL` ran the defaults. SPSS and PSPP accept
//! any keyword abbreviated to three or more letters and refuse words they don't
//! know, so this pass, run before a procedure sees its tokens:
//!
//! - rewrites an abbreviated subcommand or keyword to its full name, so every
//!   downstream parser sees the spelling it already matches;
//! - refuses an unknown subcommand, or an unknown keyword where the keyword set
//!   is closed, as SPSS does;
//! - warns when a documented SPSS subcommand or keyword is not implemented yet,
//!   so the output never pretends it was honoured.
//!
//! A keyword list entry `ALIAS=FULL` accepts the exact word `ALIAS` and
//! rewrites it to `FULL`; aliases are never abbreviation targets. An entry
//! starting with `~` is a documented keyword that is accepted but not computed.

use stubhead_core::{Command, Error, Result, Token, TokenKind};

use crate::commands::keyword_matches;

pub struct Sub {
    pub name: &'static str,
    /// Closed keyword set, or `None` when the subcommand takes variables,
    /// numbers or expressions.
    pub keywords: Option<&'static [&'static str]>,
    /// A documented SPSS subcommand the engine doesn't implement yet.
    pub ignored: bool,
    /// The subcommand takes a variable list: every word outside parentheses
    /// must be a variable or one of [`VAR_LIST_WORDS`].
    pub vars: bool,
}

/// Words a variable list may contain besides variable names.
const VAR_LIST_WORDS: &[&str] = &["BY", "WITH", "TO", "ALL"];
/// REGRESSION /METHOD names its method before the variables.
const METHOD_WORDS: &[&str] = &["ENTER", "REMOVE", "STEPWISE", "FORWARD", "BACKWARD", "TEST"];

const fn open(name: &'static str) -> Sub {
    Sub {
        name,
        keywords: None,
        ignored: false,
        vars: false,
    }
}
/// A subcommand that takes a variable list.
const fn vl(name: &'static str) -> Sub {
    Sub {
        name,
        keywords: None,
        ignored: false,
        vars: true,
    }
}
const fn kw(name: &'static str, keywords: &'static [&'static str]) -> Sub {
    Sub {
        name,
        keywords: Some(keywords),
        ignored: false,
        vars: false,
    }
}
const fn ign(name: &'static str) -> Sub {
    Sub {
        name,
        keywords: None,
        ignored: true,
        vars: false,
    }
}

/// Exact-only spellings of subcommand names that are not abbreviations.
const NAME_ALIASES: &[(&str, &str)] = &[
    ("STATS", "STATISTICS"),
    ("VARS", "VARIABLES"),
    ("FMT", "FORMAT"),
];

const DESC_STATS: &[&str] = &[
    "MEAN",
    "SEMEAN",
    "STDDEV",
    "VARIANCE",
    "KURTOSIS",
    "SEKURT",
    "SKEWNESS",
    "SESKEW",
    "RANGE",
    "MINIMUM",
    "MAXIMUM",
    "SUM",
    "DEFAULT",
    "ALL",
    "NONE",
    "SE=SEMEAN",
];
const MISSING_VLI: &[&str] = &["VARIABLE", "LISTWISE", "INCLUDE", "EXCLUDE"];

const DESCRIPTIVES: &[Sub] = &[
    vl("VARIABLES"),
    kw("STATISTICS", DESC_STATS),
    kw("MISSING", MISSING_VLI),
    kw(
        "FORMAT",
        &["LABELS", "NOLABELS", "INDEX", "NOINDEX", "LINE", "SERIAL"],
    ),
    open("SAVE"),
    ign("SORT"),
];

const FREQUENCIES: &[Sub] = &[
    vl("VARIABLES"),
    kw(
        "FORMAT",
        &[
            "TABLE", "NOTABLE", "LIMIT", "AVALUE", "~DVALUE", "~AFREQ", "~DFREQ", "CONDENSE",
            "ONEPAGE", "NEWPAGE", "DOUBLE", "INDEX", "NOINDEX", "LABELS", "NOLABELS", "STANDARD",
            "WRITE",
        ],
    ),
    kw(
        "STATISTICS",
        &[
            "MEAN",
            "SEMEAN",
            "MEDIAN",
            "MODE",
            "STDDEV",
            "VARIANCE",
            "SKEWNESS",
            "SESKEW",
            "KURTOSIS",
            "SEKURT",
            "RANGE",
            "MINIMUM",
            "MAXIMUM",
            "SUM",
            "DEFAULT",
            "ALL",
            "NONE",
            "SE=SEMEAN",
        ],
    ),
    open("PERCENTILES"),
    open("NTILES"),
    open("HISTOGRAM"),
    open("BARCHART"),
    open("ALGORITHM"),
    kw("MISSING", &["INCLUDE", "EXCLUDE"]),
    // Layout only; PSPP accepts it and prints the same tables either way.
    kw("ORDER", &["ANALYSIS", "VARIABLE"]),
    ign("PIECHART"),
    ign("GROUPED"),
];

const CROSSTABS: &[Sub] = &[
    vl("TABLES"),
    vl("VARIABLES"),
    kw(
        "CELLS",
        &[
            "COUNT", "ROW", "COLUMN", "TOTAL", "EXPECTED", "RESID", "SRESID", "ASRESID", "ALL",
            "NONE", "~PROP", "~BPROP",
        ],
    ),
    kw(
        "STATISTICS",
        &[
            "CHISQ", "PHI", "CC", "LAMBDA", "UC", "BTAU", "CTAU", "GAMMA", "D", "ETA", "CORR",
            "KAPPA", "~RISK", "MCNEMAR", "~CMH", "ALL", "NONE",
        ],
    ),
    kw(
        "FORMAT",
        &[
            "AVALUE", "~DVALUE", "TABLES", "NOTABLES", "PIVOT", "NOPIVOT", "BOX", "NOBOX", "INDEX",
            "NOINDEX", "LABELS", "NOLABELS",
        ],
    ),
    kw("MISSING", &["TABLE", "INCLUDE", "REPORT"]),
    kw("COUNT", &["ASIS", "CASE", "CELL", "ROUND", "TRUNCATE"]),
    open("WRITE"),
    ign("METHOD"),
    ign("BARCHART"),
    ign("HIDESMALLCOUNTS"),
    ign("SHOWDIM"),
];

const MEANS: &[Sub] = &[
    vl("TABLES"),
    kw(
        "CELLS",
        &[
            "MEAN",
            "COUNT",
            "STDDEV",
            "MEDIAN",
            "~GMEDIAN",
            "SEMEAN",
            "SUM",
            "MINIMUM",
            "MAXIMUM",
            "RANGE",
            "VARIANCE",
            "KURTOSIS",
            "SEKURT",
            "SKEWNESS",
            "SESKEW",
            "FIRST",
            "LAST",
            "~NPCT",
            "~SPCT",
            "HARMONIC",
            "GEOMETRIC",
            "DEFAULT",
            "ALL",
            "NONE",
            "N",
        ],
    ),
    kw("STATISTICS", &["ANOVA", "LINEARITY", "ALL", "NONE"]),
    kw("MISSING", &["TABLE", "INCLUDE", "DEPENDENT"]),
];

const MISSING_ALI: &[&str] = &["ANALYSIS", "LISTWISE", "INCLUDE", "EXCLUDE"];

const T_TEST: &[Sub] = &[
    vl("GROUPS"),
    open("TESTVAL"),
    vl("VARIABLES"),
    vl("PAIRS"),
    kw("MISSING", MISSING_ALI),
    kw("CRITERIA", &["CI", "CIN"]),
    ign("ES"),
];

const ONEWAY: &[Sub] = &[
    vl("VARIABLES"),
    kw(
        "STATISTICS",
        &[
            "NONE",
            "DESCRIPTIVES",
            "~EFFECTS",
            "HOMOGENEITY",
            "~BROWNFORSYTHE",
            "WELCH",
            "ALL",
        ],
    ),
    kw(
        "POSTHOC",
        &[
            "LSD",
            "SIDAK",
            "BONFERRONI",
            "GH",
            "~T2",
            "~T3",
            "~C",
            "~DUNNETT",
            "~DUNNETTL",
            "~DUNNETTR",
            "~SNK",
            "TUKEY",
            "~BTUKEY",
            "~DUNCAN",
            "SCHEFFE",
            "~GT2",
            "~GABRIEL",
            "~FREGW",
            "~QREGW",
            "~WALLER",
            "ALPHA",
            "GAMESHOWELL=GH",
            "TUKEYHSD=TUKEY",
        ],
    ),
    kw("MISSING", MISSING_ALI),
    open("CONTRAST"),
    open("CRITERIA"),
    ign("POLYNOMIAL"),
    ign("PLOT"),
    ign("RANGES"),
    ign("MATRIX"),
    ign("TEMPLATE"),
    ign("ES"),
];

const CORRELATIONS: &[Sub] = &[
    vl("VARIABLES"),
    kw(
        "PRINT",
        &[
            "TWOTAIL", "ONETAIL", "SIG", "NOSIG", "LOWER", "FULL", "PEARSON", "SPEARMAN",
        ],
    ),
    kw("STATISTICS", &["DESCRIPTIVES", "XPROD", "ALL", "NONE"]),
    kw("MISSING", &["PAIRWISE", "LISTWISE", "INCLUDE", "EXCLUDE"]),
    ign("MATRIX"),
    ign("CI"),
];

const REGRESSION: &[Sub] = &[
    vl("VARIABLES"),
    vl("DEPENDENT"),
    vl("METHOD"),
    kw(
        "STATISTICS",
        &[
            "DEFAULTS",
            "R",
            "COEFF",
            "ANOVA",
            "CI",
            "BCOV",
            "TOL",
            "ALL",
            "~OUTS",
            "~ZPP",
            "~CHANGE",
            "~SES",
            "~XTX",
            "~COLLIN",
            "~F",
            "~LINE",
            "~HISTORY",
            "~END",
            "~SELECTION",
            "DEFAULT=DEFAULTS",
            "TOLERANCE=TOL",
        ],
    ),
    open("ORIGIN"),
    open("NOORIGIN"),
    kw(
        "SAVE",
        &[
            "PRED",
            "~ZPRED",
            "~ADJPRED",
            "~MCIN",
            "~ICIN",
            "RESID",
            "~ZRESID",
            "~SRESID",
            "~DRESID",
            "~SDRESID",
            "~MAHAL",
            "~COOK",
            "~LEVER",
            "~DFBETA",
            "~SDBETA",
            "~DFFIT",
            "~SDFIT",
            "~COVRATIO",
            "~SEPRED",
        ],
    ),
    open("RESIDUALS"),
    open("CRITERIA"),
    kw(
        "MISSING",
        &["LISTWISE", "PAIRWISE", "MEANSUBSTITUTION", "INCLUDE"],
    ),
    ign("DESCRIPTIVES"),
    ign("SELECT"),
    ign("REGWGT"),
    ign("CASEWISE"),
    ign("SCATTERPLOT"),
    ign("PARTIALPLOT"),
    ign("MATRIX"),
    ign("OUTFILE"),
    ign("WIDTH"),
    ign("TEMPLATE"),
];

const EXAMINE: &[Sub] = &[
    vl("VARIABLES"),
    kw("COMPARE", &["GROUPS", "VARIABLES"]),
    open("TOTAL"),
    open("NOTOTAL"),
    vl("ID"),
    kw(
        "PERCENTILES",
        &[
            "HAVERAGE",
            "WAVERAGE",
            "ROUND",
            "AEMPIRICAL",
            "EMPIRICAL",
            "~TUKEY",
            "NONE",
        ],
    ),
    kw(
        "PLOT",
        &[
            "BOXPLOT",
            "~STEMLEAF",
            "~HISTOGRAM",
            "~SPREADLEVEL",
            "NPPLOT",
            "ALL",
            "NONE",
            "NORMAL=NPPLOT",
            "QQPLOT=NPPLOT",
        ],
    ),
    kw("STATISTICS", &["DESCRIPTIVES", "EXTREME", "ALL", "NONE"]),
    open("CINTERVAL"),
    kw(
        "MISSING",
        &[
            "LISTWISE", "PAIRWISE", "REPORT", "NOREPORT", "INCLUDE", "EXCLUDE",
        ],
    ),
    ign("MESTIMATORS"),
];

const RELIABILITY: &[Sub] = &[
    vl("VARIABLES"),
    vl("SCALE"),
    kw(
        "MODEL",
        &["ALPHA", "SPLIT", "~GUTTMAN", "~PARALLEL", "~STRICTPARALLEL"],
    ),
    kw(
        "STATISTICS",
        &[
            "DESCRIPTIVE",
            "SCALE",
            "CORRELATIONS",
            "COVARIANCES",
            "~TUKEY",
            "~HOTELLING",
            "~FRIEDMAN",
            "~COCHRAN",
            "~ANOVA",
            "ALL",
            "NONE",
            "DESCRIPTIVES=DESCRIPTIVE",
            "CORR=CORRELATIONS",
            "COV=COVARIANCES",
        ],
    ),
    kw(
        "SUMMARY",
        &[
            "MEANS",
            "VARIANCES",
            "COVARIANCES",
            "CORRELATIONS",
            "TOTAL",
            "ALL",
            "NONE",
            "CORR=CORRELATIONS",
            "COV=COVARIANCES",
        ],
    ),
    open("ICC"),
    kw("MISSING", &["EXCLUDE", "INCLUDE"]),
    ign("METHOD"),
    ign("FORMAT"),
    ign("MATRIX"),
];

/// The grammar for `command` (its canonical name), if it has one.
pub fn grammar_for(command: &str) -> Option<&'static [Sub]> {
    Some(match command {
        "DESCRIPTIVES" => DESCRIPTIVES,
        "FREQUENCIES" => FREQUENCIES,
        "CROSSTABS" => CROSSTABS,
        "MEANS" => MEANS,
        "T-TEST" => T_TEST,
        "ONEWAY" => ONEWAY,
        "CORRELATIONS" => CORRELATIONS,
        "REGRESSION" => REGRESSION,
        "EXAMINE" => EXAMINE,
        "RELIABILITY" => RELIABILITY,
        _ => return None,
    })
}

fn word_token(tok: &Token, word: &str) -> Token {
    Token {
        kind: TokenKind::Word(word.to_string()),
        line: tok.line,
    }
}

enum Resolved<'a> {
    Full(&'a str),
    Ambiguous(Vec<&'a str>),
    Unknown,
}

/// Resolve `word` against full names (abbreviable) and `ALIAS=FULL` entries
/// (exact only). A leading `~` is ignored here.
fn resolve<'a>(word: &str, entries: impl Iterator<Item = &'a str> + Clone) -> Resolved<'a> {
    let full = |e: &'a str| e.trim_start_matches('~');
    for e in entries.clone() {
        if let Some((alias, target)) = e.split_once('=') {
            if alias.eq_ignore_ascii_case(word) {
                return Resolved::Full(target);
            }
        } else if full(e).eq_ignore_ascii_case(word) {
            return Resolved::Full(full(e));
        }
    }
    let hits: Vec<&'a str> = entries
        .filter(|e| !e.contains('='))
        .map(full)
        .filter(|e| keyword_matches(word, e))
        .collect();
    match hits.len() {
        0 => Resolved::Unknown,
        1 => Resolved::Full(hits[0]),
        _ => Resolved::Ambiguous(hits),
    }
}

fn names(grammar: &[Sub]) -> String {
    grammar
        .iter()
        .map(|s| s.name)
        .collect::<Vec<_>>()
        .join(", ")
}

fn resolve_sub<'g>(cmd: &str, grammar: &'g [Sub], word: &str) -> Result<&'g Sub> {
    let alias = NAME_ALIASES
        .iter()
        .find(|(a, _)| a.eq_ignore_ascii_case(word))
        .map(|(_, full)| *full);
    let looked_up = alias.unwrap_or(word);
    match resolve(looked_up, grammar.iter().map(|s| s.name)) {
        Resolved::Full(name) => Ok(grammar
            .iter()
            .find(|s| s.name == name)
            .expect("name from grammar")),
        Resolved::Ambiguous(hits) => Err(Error::semantic(format!(
            "{cmd}: /{word} is ambiguous; it could be /{}",
            hits.join(" or /")
        ))),
        Resolved::Unknown => Err(Error::semantic(format!(
            "{cmd}: unknown subcommand /{word}; expecting one of {}",
            names(grammar)
        ))),
    }
}

/// Canonicalize one subcommand's keyword run in place (`toks` excludes the
/// subcommand name). Words inside parentheses are arguments and are skipped.
fn canon_keywords(
    cmd: &str,
    sub: &Sub,
    toks: &mut [Token],
    warnings: &mut Vec<String>,
) -> Result<()> {
    let Some(keywords) = sub.keywords else {
        return Ok(());
    };
    let mut depth = 0usize;
    for tok in toks.iter_mut() {
        match &tok.kind {
            TokenKind::Punct('(') => depth += 1,
            TokenKind::Punct(')') => depth = depth.saturating_sub(1),
            TokenKind::Word(w) if depth == 0 => {
                let w = w.clone();
                match resolve(&w, keywords.iter().copied()) {
                    Resolved::Full(full) => {
                        if keywords.contains(&format!("~{full}").as_str()) {
                            warnings.push(format!(
                                "{cmd}: {full} on /{} is not supported yet and was ignored.",
                                sub.name
                            ));
                        }
                        if !w.eq_ignore_ascii_case(full) {
                            *tok = word_token(tok, full);
                        }
                    }
                    Resolved::Ambiguous(hits) => {
                        return Err(Error::semantic(format!(
                            "{cmd}: {w} on /{} is ambiguous; it could be {}",
                            sub.name,
                            hits.join(" or ")
                        )));
                    }
                    Resolved::Unknown => {
                        let expected: Vec<&str> = keywords
                            .iter()
                            .filter(|k| !k.contains('=') && !k.starts_with('~'))
                            .copied()
                            .collect();
                        return Err(Error::semantic(format!(
                            "{cmd}: unknown keyword {w} on /{}; expecting one of {}",
                            sub.name,
                            expected.join(", ")
                        )));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Refuse a word in a variable list that is not a variable. Before this,
/// `FREQUENCIES age nosuchvar` ran on `age` alone without a word.
fn check_var_list(
    cmd: &str,
    toks: &[Token],
    is_var: &dyn Fn(&str) -> bool,
    method: bool,
) -> Result<()> {
    let mut depth = 0usize;
    for (i, tok) in toks.iter().enumerate() {
        match &tok.kind {
            TokenKind::Punct('(') => depth += 1,
            TokenKind::Punct(')') => depth = depth.saturating_sub(1),
            // `word =` starts a subcommand written without its slash
            // (`MEANS ... /y BY a cells = min`): the variable list ends here.
            TokenKind::Word(_)
                if depth == 0
                    && matches!(
                        toks.get(i + 1).map(|t| &t.kind),
                        Some(TokenKind::Punct('='))
                    ) =>
            {
                return Ok(());
            }
            TokenKind::Word(w) if depth == 0 => {
                let listed = VAR_LIST_WORDS.iter().any(|k| k.eq_ignore_ascii_case(w))
                    || (method && METHOD_WORDS.iter().any(|k| keyword_matches(w, k)));
                if !listed && !is_var(w) {
                    return Err(Error::semantic(format!(
                        "{cmd}: {w} is not a variable name."
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Rewrite `cmd`'s subcommand and keyword abbreviations to full names, refuse
/// unknown ones and unknown variables in variable lists, and return warnings
/// for documented features that are not implemented. Returns `None` for
/// commands without a grammar.
pub fn canonicalize(
    cmd: &Command,
    is_var: &dyn Fn(&str) -> bool,
) -> Result<Option<(Command, Vec<String>)>> {
    // The tokenizer splits `T-TEST` into `T`, `-`, `TEST`.
    let split_ttest = cmd.name.eq_ignore_ascii_case("T")
        && matches!(
            cmd.tokens.first().map(|t| &t.kind),
            Some(TokenKind::Punct('-'))
        )
        && cmd.tokens.get(1).is_some_and(|t| t.is_word("TEST"));
    let (name, skip) = if split_ttest {
        ("T-TEST", 2)
    } else {
        (cmd.name.as_str(), 0)
    };
    let Some(grammar) = grammar_for(name) else {
        return Ok(None);
    };
    let mut tokens = cmd.tokens.clone();
    let mut warnings = Vec::new();

    // Segment starts: the body, then every top-level `/`.
    let mut starts = vec![skip];
    let mut depth = 0usize;
    for (i, t) in tokens.iter().enumerate().skip(skip) {
        match t.kind {
            TokenKind::Punct('(') => depth += 1,
            TokenKind::Punct(')') => depth = depth.saturating_sub(1),
            TokenKind::Punct('/') if depth == 0 => starts.push(i),
            _ => {}
        }
    }
    starts.push(tokens.len());

    for (seg, pair) in starts.windows(2).enumerate() {
        let (start, end) = (pair[0], pair[1]);
        // The body names a subcommand only as `WORD =` (SPSS lets the first
        // subcommand drop its slash: `T-TEST GROUPS=g(1 2)`, `FREQ VAR=x`).
        let name_at = if seg == 0 {
            let is_kw = tokens.get(start).and_then(Token::word).is_some()
                && matches!(
                    tokens.get(start + 1).map(|t| &t.kind),
                    Some(TokenKind::Punct('='))
                );
            if !is_kw {
                // The body is a variable list (`FREQUENCIES a b`), possibly
                // after a subcommand name without `=` (`CROSSTABS TABLES x BY y`).
                let leading = tokens
                    .get(start)
                    .and_then(Token::word)
                    .filter(|w| !is_var(w))
                    .and_then(|w| resolve_sub(name, grammar, w).ok());
                match leading {
                    Some(sub) if sub.vars => {
                        check_var_list(name, &tokens[start + 1..end], is_var, false)?
                    }
                    Some(_) => {}
                    None => check_var_list(name, &tokens[start..end], is_var, false)?,
                }
                continue;
            }
            start
        } else {
            start + 1
        };
        if name_at >= end {
            continue; // an empty `/` (trailing or doubled) is harmless
        }
        let Some(word) = tokens[name_at].word().map(str::to_string) else {
            if seg == 0 {
                continue;
            }
            return Err(Error::semantic(format!(
                "{name}: expecting a subcommand name after /"
            )));
        };
        let sub = match resolve_sub(name, grammar, &word) {
            Ok(sub) => sub,
            // A body word that merely looks like `x =` is not ours to refuse.
            Err(_) if seg == 0 => continue,
            // MEANS takes further table lists as `/y BY a`; only `/word =`
            // there is certainly a subcommand.
            Err(_)
                if name == "MEANS"
                    && !matches!(
                        tokens.get(name_at + 1).map(|t| &t.kind),
                        Some(TokenKind::Punct('='))
                    ) =>
            {
                check_var_list(name, &tokens[name_at..end], is_var, false)?;
                continue;
            }
            Err(e) => return Err(e),
        };
        if !word.eq_ignore_ascii_case(sub.name) {
            tokens[name_at] = word_token(&tokens[name_at], sub.name);
        }
        if sub.ignored {
            warnings.push(format!(
                "{name}: /{} is not supported yet and was ignored.",
                sub.name
            ));
            continue;
        }
        canon_keywords(name, sub, &mut tokens[name_at + 1..end], &mut warnings)?;
        if sub.vars {
            check_var_list(
                name,
                &tokens[name_at + 1..end],
                is_var,
                sub.name == "METHOD",
            )?;
        }
    }

    Ok(Some((
        Command {
            name: cmd.name.clone(),
            tokens,
            line: cmd.line,
        },
        warnings,
    )))
}
