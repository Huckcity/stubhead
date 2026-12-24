//! Recursive-descent parser for SPSS `CTABLES` syntax.

use stubhead_core::{
    Error, FormatKind, MrLabelSource, MrSet, MrSetKind, Result, Token, TokenKind, Value,
};

use crate::ast::*;

/// Parse the token stream of a `CTABLES` command (tokens after the command name).
pub fn parse(tokens: &[Token]) -> Result<CtablesSpec> {
    let mut spec = CtablesSpec::default();
    let chunks = split_subcommands_balanced(tokens);

    for (keyword, body) in chunks {
        match keyword.as_str() {
            "TABLE" => {
                let tbl = parse_table(&body)?;
                spec.tables.push(tbl);
            }
            "CATEGORIES" => {
                let cat = parse_categories(&body)?;
                spec.categories.push(cat);
            }
            "PCOMPUTE" => {
                let pc = parse_pcompute(&body)?;
                spec.pcomputes.push(pc);
            }
            "PPROPERTIES" => {
                let pp = parse_pproperties(&body)?;
                spec.pproperties.push(pp);
            }
            "SLABELS" => {
                parse_slabels(&body, &mut spec.slabels)?;
            }
            "CLABELS" => {
                parse_clabels(&body, &mut spec.clabels)?;
            }
            "VLABELS" => {
                let vl = parse_vlabels(&body)?;
                spec.vlabels.push(vl);
            }
            "TITLES" => {
                parse_titles(&body, &mut spec.titles)?;
            }
            "WEIGHT" => {
                spec.weight_var = parse_weight(&body)?;
            }
            "SMISSING" => {
                spec.smissing = parse_smissing(&body)?;
            }
            "HIDESMALLCOUNTS" => {
                spec.hide_small_counts = Some(parse_hide_small_counts(&body)?);
            }
            "COMPARETEST" | "SIGTEST" => {
                let ct = parse_compare_test(&body)?;
                spec.compare_test = Some(ct);
            }
            "FORMAT" => {
                parse_format_sub(&body, &mut spec.format)?;
            }
            "MRSETS" => {
                parse_mrsets_sub(&body, &mut spec.mrsets_count_duplicates)?;
            }
            "MDGROUP" => {
                let ms = parse_mdgroup(&body)?;
                spec.inline_mrsets.push(ms);
            }
            "MCGROUP" => {
                let ms = parse_mcgroup(&body)?;
                spec.inline_mrsets.push(ms);
            }
            // Recognized but non-blocking layout/options subcommands.
            "CRITERIA" | "OBSERVATION" => {}
            other => {
                return Err(Error::semantic(format!(
                    "CTABLES: unknown subcommand /{other}"
                )));
            }
        }
    }

    if spec.tables.is_empty() {
        return Err(Error::semantic("CTABLES requires at least one /TABLE"));
    }

    Ok(spec)
}

/// Split tokens on `/` only when outside `(...)` and `[...]`, so division in
/// `/PCOMPUTE &x = EXPR(a / b)` is never mistaken for a subcommand delimiter.
fn split_subcommands_balanced(tokens: &[Token]) -> Vec<(String, Vec<Token>)> {
    let mut parts: Vec<Vec<Token>> = vec![Vec::new()];
    let mut paren_depth: usize = 0;
    let mut bracket_depth: usize = 0;

    for tok in tokens {
        match tok.kind {
            TokenKind::Punct('(') => {
                paren_depth += 1;
                parts.last_mut().unwrap().push(tok.clone());
            }
            TokenKind::Punct(')') => {
                paren_depth = paren_depth.saturating_sub(1);
                parts.last_mut().unwrap().push(tok.clone());
            }
            TokenKind::Punct('[') => {
                bracket_depth += 1;
                parts.last_mut().unwrap().push(tok.clone());
            }
            TokenKind::Punct(']') => {
                bracket_depth = bracket_depth.saturating_sub(1);
                parts.last_mut().unwrap().push(tok.clone());
            }
            TokenKind::Punct('/') if paren_depth == 0 && bracket_depth == 0 => {
                parts.push(Vec::new());
            }
            _ => {
                parts.last_mut().unwrap().push(tok.clone());
            }
        }
    }

    let mut out = Vec::new();
    for mut part in parts {
        if part.is_empty() {
            continue;
        }
        if let TokenKind::Word(w) = &part[0].kind {
            let kw = w.to_ascii_uppercase();
            part.remove(0);
            out.push((kw, part));
        }
    }
    out
}

struct Cursor<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Cursor { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&'a Token> {
        self.tokens.get(self.pos + offset)
    }

    fn next(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn is_punct(&self, ch: char) -> bool {
        matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Punct(c)) if *c == ch)
    }

    fn eat_punct(&mut self, ch: char) -> bool {
        if self.is_punct(ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn is_word(&self, word: &str) -> bool {
        self.peek().is_some_and(|t| t.is_word(word))
    }

    fn eat_word(&mut self, word: &str) -> bool {
        if self.is_word(word) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn next_word(&mut self) -> Option<&'a str> {
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Word(w)) => {
                self.pos += 1;
                Some(w.as_str())
            }
            _ => None,
        }
    }

    fn next_str(&mut self) -> Option<String> {
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Str(s)) => {
                self.pos += 1;
                Some(s.clone())
            }
            _ => None,
        }
    }

    fn next_signed_number(&mut self) -> Option<f64> {
        if self.is_punct('-') {
            if let Some(TokenKind::Number(n)) = self.peek_at(1).map(|t| &t.kind) {
                self.pos += 2;
                return Some(-*n);
            }
        } else if self.is_punct('+') {
            if let Some(TokenKind::Number(n)) = self.peek_at(1).map(|t| &t.kind) {
                self.pos += 2;
                return Some(*n);
            }
        } else if let Some(TokenKind::Number(n)) = self.peek().map(|t| &t.kind) {
            self.pos += 1;
            return Some(*n);
        }
        None
    }

    fn parse_ampersand_name(&mut self) -> Option<String> {
        if self.is_punct('&') {
            if let Some(TokenKind::Word(w)) = self.peek_at(1).map(|t| &t.kind) {
                self.pos += 2;
                return Some(w.to_ascii_lowercase());
            }
        } else if let Some(TokenKind::Word(w)) = self.peek().map(|t| &t.kind)
            && let Some(rest) = w.strip_prefix('&')
            && !rest.is_empty()
        {
            self.pos += 1;
            return Some(rest.to_ascii_lowercase());
        }
        None
    }

    fn peek_var_or_mrset_name(&self) -> Option<(String, usize)> {
        if self.is_punct('$')
            && let Some(TokenKind::Word(w)) = self.peek_at(1).map(|t| &t.kind)
        {
            return Some((format!("${w}"), 2));
        }
        if let Some(TokenKind::Word(w)) = self.peek().map(|t| &t.kind) {
            return Some((w.clone(), 1));
        }
        None
    }

    fn next_var_or_mrset_name(&mut self) -> Option<String> {
        let (name, adv) = self.peek_var_or_mrset_name()?;
        self.pos += adv;
        Some(name)
    }
}

// ---------------------------------------------------------------------------
// /TABLE parsing

fn parse_table(tokens: &[Token]) -> Result<TableExpr> {
    let mut cur = Cursor::new(tokens);
    cur.eat_punct('=');

    // Split on top-level `BY` keywords.
    let mut dims: Vec<Option<DimExpr>> = Vec::new();
    let mut seg_start = cur.pos;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut slices: Vec<&[Token]> = Vec::new();

    for i in cur.pos..tokens.len() {
        match &tokens[i].kind {
            TokenKind::Punct('(') => paren += 1,
            TokenKind::Punct(')') => paren = paren.saturating_sub(1),
            TokenKind::Punct('[') => bracket += 1,
            TokenKind::Punct(']') => bracket = bracket.saturating_sub(1),
            TokenKind::Word(w) if paren == 0 && bracket == 0 && w.eq_ignore_ascii_case("BY") => {
                slices.push(&tokens[seg_start..i]);
                seg_start = i + 1;
            }
            _ => {}
        }
    }
    slices.push(&tokens[seg_start..]);

    if slices.len() > 3 {
        return Err(Error::semantic(
            "CTABLES /TABLE accepts at most 3 dimensions (rows BY cols BY layers)",
        ));
    }

    for slice in slices {
        if slice.is_empty() {
            dims.push(None);
        } else {
            let mut dcur = Cursor::new(slice);
            let expr = parse_dim_stack(&mut dcur)?;
            if !dcur.at_end() {
                return Err(Error::semantic(format!(
                    "CTABLES /TABLE: unexpected token {:?}",
                    dcur.peek()
                )));
            }
            dims.push(Some(expr));
        }
    }

    let rows = dims.first().cloned().flatten();
    let cols = dims.get(1).cloned().flatten();
    let layers = dims.get(2).cloned().flatten();

    if rows.is_none() && cols.is_none() && layers.is_none() {
        return Err(Error::semantic("CTABLES /TABLE expression is empty"));
    }

    Ok(TableExpr { rows, cols, layers })
}

fn parse_dim_stack(cur: &mut Cursor<'_>) -> Result<DimExpr> {
    let first = parse_dim_nest(cur)?;
    let mut items = vec![first];
    while cur.eat_punct('+') {
        items.push(parse_dim_nest(cur)?);
    }
    if items.len() == 1 {
        Ok(items.into_iter().next().unwrap())
    } else {
        Ok(DimExpr::Stack(items))
    }
}

fn parse_dim_nest(cur: &mut Cursor<'_>) -> Result<DimExpr> {
    let mut left = parse_dim_primary(cur)?;
    while cur.eat_punct('>') {
        let right = parse_dim_primary(cur)?;
        left = DimExpr::Nest(Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_dim_primary(cur: &mut Cursor<'_>) -> Result<DimExpr> {
    if cur.eat_punct('(') {
        let mut inner = parse_dim_stack(cur)?;
        if !cur.eat_punct(')') {
            return Err(Error::semantic("CTABLES /TABLE: expected ')'"));
        }
        let (measure_override, stats) = parse_bracket_specs(cur)?;
        if measure_override.is_some() || !stats.is_empty() {
            apply_specs_to_dim(&mut inner, measure_override, &stats);
        }
        return Ok(inner);
    }

    let name = cur.next_var_or_mrset_name().ok_or_else(|| {
        Error::semantic(format!(
            "CTABLES /TABLE: expected variable or multiple response set name, got {:?}",
            cur.peek()
        ))
    })?;

    let (measure_override, stats) = parse_bracket_specs(cur)?;

    Ok(DimExpr::Var(VarSpec {
        name,
        measure_override,
        stats,
    }))
}

fn apply_specs_to_dim(
    expr: &mut DimExpr,
    measure_override: Option<MeasureOverride>,
    stats: &[StatSpec],
) {
    match expr {
        DimExpr::Var(v) => {
            if v.measure_override.is_none() {
                v.measure_override = measure_override;
            }
            if v.stats.is_empty() && !stats.is_empty() {
                v.stats = stats.to_vec();
            }
        }
        DimExpr::Stack(items) => {
            for item in items {
                apply_specs_to_dim(item, measure_override, stats);
            }
        }
        DimExpr::Nest(_, right) => {
            apply_specs_to_dim(right, measure_override, stats);
        }
    }
}

fn parse_bracket_specs(cur: &mut Cursor<'_>) -> Result<(Option<MeasureOverride>, Vec<StatSpec>)> {
    let mut measure = None;
    let mut stats = Vec::new();

    while cur.eat_punct('[') {
        // Collect tokens until matching `]`.
        let start = cur.pos;
        let mut depth = 1usize;
        while !cur.at_end() && depth > 0 {
            if cur.is_punct('[') {
                depth += 1;
            } else if cur.is_punct(']') {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            cur.next();
        }
        let end = cur.pos;
        if !cur.eat_punct(']') {
            return Err(Error::semantic("CTABLES: unclosed '['"));
        }
        let inner = &cur.tokens[start..end];
        if inner.len() == 1
            && let Some(w) = inner[0].word()
        {
            match w.to_ascii_uppercase().as_str() {
                "C" | "NOMINAL" | "ORDINAL" => {
                    measure = Some(MeasureOverride::Categorical);
                    continue;
                }
                "S" | "SCALE" => {
                    measure = Some(MeasureOverride::Scale);
                    continue;
                }
                _ => {}
            }
        }
        let mut parsed = parse_stat_list(inner)?;
        stats.append(&mut parsed);
    }

    Ok((measure, stats))
}

fn parse_stat_list(tokens: &[Token]) -> Result<Vec<StatSpec>> {
    let mut cur = Cursor::new(tokens);
    let mut out = Vec::new();

    while !cur.at_end() {
        cur.eat_punct(',');
        if cur.at_end() {
            break;
        }
        let word = cur
            .next_word()
            .ok_or_else(|| {
                Error::semantic(format!(
                    "CTABLES: expected summary statistic name, got {:?}",
                    cur.peek()
                ))
            })?
            .to_ascii_uppercase();

        let kind = match word.as_str() {
            "COUNT" => StatKind::Count,
            "UCOUNT" | "UNWEIGHTED.COUNT" | "UNWEIGHTED_COUNT" | "UNWEIGHTEDCOUNT" => {
                StatKind::UnweightedCount
            }
            "UNWEIGHTED" => {
                let _ = cur.eat_word("COUNT") || cur.eat_word("VALIDN") || cur.eat_word("N");
                StatKind::UnweightedCount
            }
            "WCOUNT" | "WEIGHTED.COUNT" | "WEIGHTED_COUNT" | "WEIGHTEDCOUNT" => {
                StatKind::WeightedCount
            }
            "WEIGHTED" => {
                let _ = cur.eat_word("COUNT");
                StatKind::WeightedCount
            }
            "EFFBASE" | "EFFECTIVE.BASE" | "EFFECTIVE_BASE" | "EFFECTIVEBASE" => {
                StatKind::EffectiveBase
            }
            "EFFECTIVE" => {
                let _ = cur.eat_word("BASE");
                StatKind::EffectiveBase
            }
            "RESPONSES" | "RESPONSE" => StatKind::Responses,
            "COLPCT.COUNT" | "COLPCT" | "LAYERCOLPCT.COUNT" | "LAYERCOLPCT" => StatKind::ColPct,
            "ROWPCT.COUNT" | "ROWPCT" | "LAYERROWPCT.COUNT" | "LAYERROWPCT" => StatKind::RowPct,
            "TABLEPCT.COUNT" | "TABLEPCT" | "SUBTABLEPCT.COUNT" | "SUBTABLEPCT" | "PCT" => {
                StatKind::TablePct
            }
            "COLPCT.RESPONSES.COUNT"
            | "COLPCT.RESPONSES"
            | "LAYERCOLPCT.RESPONSES.COUNT"
            | "LAYERCOLPCT.RESPONSES" => StatKind::ColPctResponses,
            "ROWPCT.RESPONSES.COUNT"
            | "ROWPCT.RESPONSES"
            | "LAYERROWPCT.RESPONSES.COUNT"
            | "LAYERROWPCT.RESPONSES" => StatKind::RowPctResponses,
            "TABLEPCT.RESPONSES.COUNT"
            | "TABLEPCT.RESPONSES"
            | "SUBTABLEPCT.RESPONSES.COUNT"
            | "SUBTABLEPCT.RESPONSES" => StatKind::TablePctResponses,
            "MEAN" => StatKind::Mean,
            "STDDEV" | "SD" => StatKind::StdDev,
            "SEMEAN" => StatKind::SeMean,
            "VARIANCE" | "VAR" => StatKind::Variance,
            "MEDIAN" => StatKind::Median,
            "MINIMUM" | "MIN" => StatKind::Minimum,
            "MAXIMUM" | "MAX" => StatKind::Maximum,
            "RANGE" => StatKind::Range,
            "SUM" => StatKind::Sum,
            "VALIDN" | "N" => StatKind::ValidN,
            "TOTALN" => StatKind::TotalN,
            "MODE" => StatKind::Mode,
            "PTILE" => {
                let p = cur.next_signed_number().ok_or_else(|| {
                    Error::semantic("CTABLES: PTILE requires a numeric percentile (0..100)")
                })?;
                if !(0.0..=100.0).contains(&p) {
                    return Err(Error::semantic(format!(
                        "CTABLES: PTILE {p} out of range 0..100"
                    )));
                }
                StatKind::Ptile(p)
            }
            other => {
                return Err(Error::semantic(format!(
                    "CTABLES: unsupported summary statistic {other}"
                )));
            }
        };

        let mut label = None;
        let mut format = None;

        // Optional custom label string and/or SPSS format spec in either order.
        for _ in 0..2 {
            if label.is_none()
                && let Some(s) = cur.next_str()
            {
                label = Some(s);
                continue;
            }
            if format.is_none()
                && let Some(w) = cur.peek().and_then(Token::word)
                && let Some(fmt) = parse_cell_format(w)
            {
                cur.next();
                format = Some(fmt);
                continue;
            }
            break;
        }

        out.push(StatSpec {
            kind,
            label,
            format,
        });
    }

    Ok(out)
}

/// Parse an SPSS numeric/pct format specifier like `F8.5`, `F8.0`, `PCT40.1`,
/// `COMMA8.0`, `DOLLAR10.2`, `DOT8.2`.
pub fn parse_cell_format(word: &str) -> Option<CellFormat> {
    let upper = word.to_ascii_uppercase();
    let alpha_end = upper.find(|c: char| !c.is_ascii_alphabetic())?;
    let (prefix, rest) = upper.split_at(alpha_end);
    if rest.is_empty() {
        return None;
    }

    let kind = match prefix {
        "F" => FormatKind::F,
        "PCT" => FormatKind::Pct,
        "COMMA" => FormatKind::Comma,
        "DOLLAR" => FormatKind::Dollar,
        "DOT" => FormatKind::Dot,
        "N" => FormatKind::N,
        "Z" => FormatKind::Z,
        "E" => FormatKind::E,
        _ => return None,
    };

    let (w_str, d_str) = match rest.split_once('.') {
        Some((w, d)) => (w, Some(d)),
        None => (rest, None),
    };
    let width: u8 = w_str.parse().ok()?;
    let decimals: u8 = match d_str {
        Some(d) => d.parse().ok()?,
        None => 0,
    };

    Some(CellFormat {
        kind,
        width,
        decimals,
    })
}

// ---------------------------------------------------------------------------
// /CATEGORIES parsing

fn parse_categories(tokens: &[Token]) -> Result<CategoriesSpec> {
    let mut cur = Cursor::new(tokens);
    let mut spec = CategoriesSpec::default();

    while !cur.at_end() {
        if cur.is_punct('[') {
            spec.explicit_items = Some(parse_category_list(&mut cur)?);
            continue;
        }
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "VARIABLES" | "VARIABLE" => {
                cur.eat_punct('=');
                while let Some(tok) = cur.peek() {
                    if matches!(tok.kind, TokenKind::Punct('[')) {
                        break;
                    }
                    if let Some((w, adv)) = cur.peek_var_or_mrset_name() {
                        let up = w.to_ascii_uppercase();
                        if matches!(
                            up.as_str(),
                            "ORDER" | "KEY" | "MISSING" | "TOTAL" | "LABEL" | "POSITION" | "EMPTY"
                        ) {
                            break;
                        }
                        spec.variables.push(w);
                        cur.pos += adv;
                    } else if cur.eat_punct(',') {
                        continue;
                    } else {
                        break;
                    }
                }
            }
            "ORDER" => {
                cur.eat_punct('=');
                let val = cur
                    .next_word()
                    .ok_or_else(|| Error::semantic("CTABLES /CATEGORIES ORDER expects A or D"))?
                    .to_ascii_uppercase();
                spec.order = match val.as_str() {
                    "A" | "ASCENDING" => SortOrder::Ascending,
                    "D" | "DESCENDING" => SortOrder::Descending,
                    other => {
                        return Err(Error::semantic(format!(
                            "CTABLES /CATEGORIES ORDER={other} invalid"
                        )));
                    }
                };
            }
            "KEY" => {
                cur.eat_punct('=');
                let val = cur
                    .next_word()
                    .ok_or_else(|| Error::semantic("CTABLES /CATEGORIES KEY expects a value"))?
                    .to_ascii_uppercase();
                spec.key = match val.as_str() {
                    "VALUE" => SortKey::Value,
                    "LABEL" => SortKey::Label,
                    "COUNT" => SortKey::Count,
                    other => {
                        return Err(Error::semantic(format!(
                            "CTABLES /CATEGORIES KEY={other} invalid"
                        )));
                    }
                };
            }
            "MISSING" => {
                cur.eat_punct('=');
                let val = cur
                    .next_word()
                    .ok_or_else(|| {
                        Error::semantic("CTABLES /CATEGORIES MISSING expects EXCLUDE or INCLUDE")
                    })?
                    .to_ascii_uppercase();
                spec.missing = match val.as_str() {
                    "EXCLUDE" => MissingPolicy::Exclude,
                    "INCLUDE" => MissingPolicy::Include,
                    other => {
                        return Err(Error::semantic(format!(
                            "CTABLES /CATEGORIES MISSING={other} invalid"
                        )));
                    }
                };
            }
            "TOTAL" => {
                cur.eat_punct('=');
                let val = cur
                    .next_word()
                    .ok_or_else(|| Error::semantic("CTABLES /CATEGORIES TOTAL expects YES or NO"))?
                    .to_ascii_uppercase();
                spec.total = match val.as_str() {
                    "YES" => true,
                    "NO" => false,
                    other => {
                        return Err(Error::semantic(format!(
                            "CTABLES /CATEGORIES TOTAL={other} invalid"
                        )));
                    }
                };
            }
            "LABEL" => {
                cur.eat_punct('=');
                let s = cur
                    .next_str()
                    .ok_or_else(|| Error::semantic("CTABLES /CATEGORIES LABEL expects a string"))?;
                spec.total_label = Some(s);
            }
            "POSITION" => {
                cur.eat_punct('=');
                let val = cur
                    .next_word()
                    .ok_or_else(|| {
                        Error::semantic("CTABLES /CATEGORIES POSITION expects AFTER or BEFORE")
                    })?
                    .to_ascii_uppercase();
                spec.position = match val.as_str() {
                    "AFTER" => TotalPosition::After,
                    "BEFORE" => TotalPosition::Before,
                    other => {
                        return Err(Error::semantic(format!(
                            "CTABLES /CATEGORIES POSITION={other} invalid"
                        )));
                    }
                };
            }
            "EMPTY" => {
                cur.eat_punct('=');
                let val = cur
                    .next_word()
                    .ok_or_else(|| {
                        Error::semantic("CTABLES /CATEGORIES EMPTY expects INCLUDE or EXCLUDE")
                    })?
                    .to_ascii_uppercase();
                spec.empty = match val.as_str() {
                    "INCLUDE" => EmptyPolicy::Include,
                    "EXCLUDE" => EmptyPolicy::Exclude,
                    other => {
                        return Err(Error::semantic(format!(
                            "CTABLES /CATEGORIES EMPTY={other} invalid"
                        )));
                    }
                };
            }
            _ => {
                // Skip unknown option value if present.
                if cur.eat_punct('=') {
                    cur.next();
                }
            }
        }
    }

    Ok(spec)
}

fn parse_category_list(cur: &mut Cursor<'_>) -> Result<Vec<CategoryItem>> {
    if !cur.eat_punct('[') {
        return Err(Error::semantic("expected '[' for category list"));
    }
    let mut items = Vec::new();
    while !cur.at_end() && !cur.is_punct(']') {
        cur.eat_punct(',');
        if cur.is_punct(']') {
            break;
        }
        if let Some(name) = cur.parse_ampersand_name() {
            items.push(CategoryItem::Computed(name));
            continue;
        }
        if cur.eat_word("SUBTOTAL") {
            let label = if cur.eat_punct('=') {
                Some(
                    cur.next_str()
                        .ok_or_else(|| Error::semantic("CTABLES: SUBTOTAL= expects a string"))?,
                )
            } else {
                cur.next_str()
            };
            items.push(CategoryItem::Subtotal {
                label,
                hide_details: false,
            });
            continue;
        }
        if cur.eat_word("HSUBTOTAL") {
            let label = if cur.eat_punct('=') {
                Some(
                    cur.next_str()
                        .ok_or_else(|| Error::semantic("CTABLES: HSUBTOTAL= expects a string"))?,
                )
            } else {
                cur.next_str()
            };
            items.push(CategoryItem::Subtotal {
                label,
                hide_details: true,
            });
            continue;
        }
        if cur.eat_word("MISSING") {
            items.push(CategoryItem::Missing);
            continue;
        }
        if cur.eat_word("OTHERNM") {
            items.push(CategoryItem::OtherNm);
            continue;
        }
        if cur.eat_word("LO") || cur.eat_word("LOWEST") {
            if !cur.eat_word("THRU") {
                return Err(Error::semantic("CTABLES: expected THRU after LO"));
            }
            let hi =
                if cur.eat_word("HI") || cur.eat_word("HIGHEST") {
                    None
                } else {
                    Some(cur.next_signed_number().ok_or_else(|| {
                        Error::semantic("CTABLES: expected upper bound after THRU")
                    })?)
                };
            items.push(CategoryItem::Range { lo: None, hi });
            continue;
        }
        if let Some(s) = cur.next_str() {
            items.push(CategoryItem::Value(CatLiteral::Str(s)));
            continue;
        }
        if let Some(lo) = cur.next_signed_number() {
            if cur.eat_word("THRU") {
                let hi = if cur.eat_word("HI") || cur.eat_word("HIGHEST") {
                    None
                } else {
                    Some(cur.next_signed_number().ok_or_else(|| {
                        Error::semantic("CTABLES: expected upper bound after THRU")
                    })?)
                };
                items.push(CategoryItem::Range { lo: Some(lo), hi });
            } else {
                items.push(CategoryItem::Value(CatLiteral::Num(lo)));
            }
            continue;
        }
        return Err(Error::semantic(format!(
            "CTABLES /CATEGORIES: unexpected token {:?} in category list",
            cur.peek()
        )));
    }
    if !cur.eat_punct(']') {
        return Err(Error::semantic("CTABLES /CATEGORIES: unclosed '['"));
    }
    Ok(items)
}

// ---------------------------------------------------------------------------
// /PCOMPUTE and /PPROPERTIES parsing

fn parse_pcompute(tokens: &[Token]) -> Result<PComputeSpec> {
    let mut cur = Cursor::new(tokens);
    let name = cur
        .parse_ampersand_name()
        .ok_or_else(|| Error::semantic("CTABLES /PCOMPUTE expects &name"))?;
    cur.eat_punct('=');
    if !cur.eat_word("EXPR") {
        return Err(Error::semantic("CTABLES /PCOMPUTE expects EXPR(...)"));
    }
    if !cur.eat_punct('(') {
        return Err(Error::semantic("CTABLES /PCOMPUTE expects '(' after EXPR"));
    }
    let expr = parse_pexpr_add(&mut cur)?;
    if !cur.eat_punct(')') {
        return Err(Error::semantic("CTABLES /PCOMPUTE: expected ')'"));
    }
    Ok(PComputeSpec { name, expr })
}

fn parse_pexpr_add(cur: &mut Cursor<'_>) -> Result<PExpr> {
    let mut left = parse_pexpr_mul(cur)?;
    loop {
        if cur.eat_punct('+') {
            let right = parse_pexpr_mul(cur)?;
            left = PExpr::Binary {
                op: BinOp::Add,
                left: Box::new(left),
                right: Box::new(right),
            };
        } else if cur.eat_punct('-') {
            let right = parse_pexpr_mul(cur)?;
            left = PExpr::Binary {
                op: BinOp::Sub,
                left: Box::new(left),
                right: Box::new(right),
            };
        } else {
            break;
        }
    }
    Ok(left)
}

fn parse_pexpr_mul(cur: &mut Cursor<'_>) -> Result<PExpr> {
    let mut left = parse_pexpr_unary(cur)?;
    loop {
        if cur.eat_punct('*') {
            let right = parse_pexpr_unary(cur)?;
            left = PExpr::Binary {
                op: BinOp::Mul,
                left: Box::new(left),
                right: Box::new(right),
            };
        } else if cur.eat_punct('/') {
            let right = parse_pexpr_unary(cur)?;
            left = PExpr::Binary {
                op: BinOp::Div,
                left: Box::new(left),
                right: Box::new(right),
            };
        } else {
            break;
        }
    }
    Ok(left)
}

fn parse_pexpr_unary(cur: &mut Cursor<'_>) -> Result<PExpr> {
    if cur.eat_punct('-') {
        let inner = parse_pexpr_unary(cur)?;
        return Ok(PExpr::UnaryNeg(Box::new(inner)));
    }
    if cur.eat_punct('+') {
        return parse_pexpr_unary(cur);
    }
    parse_pexpr_atom(cur)
}

fn parse_pexpr_atom(cur: &mut Cursor<'_>) -> Result<PExpr> {
    if cur.eat_punct('(') {
        let e = parse_pexpr_add(cur)?;
        if !cur.eat_punct(')') {
            return Err(Error::semantic("CTABLES /PCOMPUTE: expected ')'"));
        }
        return Ok(e);
    }
    if let Some(name) = cur.parse_ampersand_name() {
        return Ok(PExpr::ComputedRef(name));
    }
    if cur.eat_word("SUBTOTAL") {
        if !cur.eat_punct('[') {
            return Err(Error::semantic("CTABLES /PCOMPUTE: SUBTOTAL expects [n]"));
        }
        let n = cur
            .next_signed_number()
            .ok_or_else(|| Error::semantic("CTABLES /PCOMPUTE: SUBTOTAL expects positive index"))?;
        if !cur.eat_punct(']') || n < 1.0 {
            return Err(Error::semantic("CTABLES /PCOMPUTE: invalid SUBTOTAL[n]"));
        }
        return Ok(PExpr::SubtotalRef(n as usize));
    }
    if cur.eat_punct('[') {
        let target = if cur.eat_word("MISSING") {
            PTarget::Missing
        } else if cur.eat_word("OTHERNM") {
            PTarget::OtherNm
        } else if cur.eat_word("LO") || cur.eat_word("LOWEST") {
            if !cur.eat_word("THRU") {
                return Err(Error::semantic("CTABLES /PCOMPUTE: expected THRU after LO"));
            }
            let hi = if cur.eat_word("HI") || cur.eat_word("HIGHEST") {
                None
            } else {
                Some(cur.next_signed_number().ok_or_else(|| {
                    Error::semantic("CTABLES /PCOMPUTE: expected upper bound after THRU")
                })?)
            };
            PTarget::Range { lo: None, hi }
        } else if let Some(s) = cur.next_str() {
            PTarget::Value(CatLiteral::Str(s))
        } else if let Some(lo) = cur.next_signed_number() {
            if cur.eat_word("THRU") {
                let hi = if cur.eat_word("HI") || cur.eat_word("HIGHEST") {
                    None
                } else {
                    Some(cur.next_signed_number().ok_or_else(|| {
                        Error::semantic("CTABLES /PCOMPUTE: expected upper bound after THRU")
                    })?)
                };
                PTarget::Range { lo: Some(lo), hi }
            } else {
                PTarget::Value(CatLiteral::Num(lo))
            }
        } else {
            return Err(Error::semantic(format!(
                "CTABLES /PCOMPUTE: unexpected category reference {:?}",
                cur.peek()
            )));
        };
        if !cur.eat_punct(']') {
            return Err(Error::semantic("CTABLES /PCOMPUTE: unclosed '['"));
        }
        return Ok(PExpr::CatRef(target));
    }
    if let Some(TokenKind::Number(n)) = cur.peek().map(|t| &t.kind) {
        cur.next();
        return Ok(PExpr::Number(*n));
    }
    Err(Error::semantic(format!(
        "CTABLES /PCOMPUTE: unexpected token {:?}",
        cur.peek()
    )))
}

fn parse_pproperties(tokens: &[Token]) -> Result<PPropertiesSpec> {
    let mut cur = Cursor::new(tokens);
    let mut spec = PPropertiesSpec::default();

    while let Some(name) = cur.parse_ampersand_name() {
        spec.names.push(name);
    }

    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "LABEL" => {
                cur.eat_punct('=');
                spec.label = cur.next_str();
            }
            "FORMAT" => {
                cur.eat_punct('=');
                while let Some(w) = cur.peek().and_then(Token::word) {
                    let up = w.to_ascii_uppercase();
                    if matches!(up.as_str(), "LABEL" | "HIDESOURCECATS" | "FORMAT") {
                        break;
                    }
                    if let Some(fmt) = parse_cell_format(w) {
                        cur.next();
                        spec.formats.push((None, fmt));
                        continue;
                    }
                    if let Some(sk) = parse_simple_stat_keyword(&up) {
                        cur.next();
                        if let Some(fw) = cur.peek().and_then(Token::word)
                            && let Some(fmt) = parse_cell_format(fw)
                        {
                            cur.next();
                            spec.formats.push((Some(sk), fmt));
                            continue;
                        }
                    } else {
                        break;
                    }
                }
            }
            "HIDESOURCECATS" => {
                cur.eat_punct('=');
                if let Some(w) = cur.next_word() {
                    spec.hide_source = w.eq_ignore_ascii_case("YES");
                }
            }
            _ => {
                if cur.eat_punct('=') {
                    cur.next();
                }
            }
        }
    }

    Ok(spec)
}

fn parse_simple_stat_keyword(upper: &str) -> Option<StatKind> {
    match upper {
        "COUNT" => Some(StatKind::Count),
        "UCOUNT" | "UNWEIGHTED.COUNT" | "UNWEIGHTED_COUNT" | "UNWEIGHTEDCOUNT" => {
            Some(StatKind::UnweightedCount)
        }
        "WCOUNT" | "WEIGHTED.COUNT" | "WEIGHTED_COUNT" | "WEIGHTEDCOUNT" => {
            Some(StatKind::WeightedCount)
        }
        "EFFBASE" | "EFFECTIVE.BASE" | "EFFECTIVE_BASE" | "EFFECTIVEBASE" => {
            Some(StatKind::EffectiveBase)
        }
        "RESPONSES" | "RESPONSE" => Some(StatKind::Responses),
        "COLPCT" | "COLPCT.COUNT" => Some(StatKind::ColPct),
        "ROWPCT" | "ROWPCT.COUNT" => Some(StatKind::RowPct),
        "TABLEPCT" | "TABLEPCT.COUNT" | "PCT" => Some(StatKind::TablePct),
        "COLPCT.RESPONSES" | "COLPCT.RESPONSES.COUNT" => Some(StatKind::ColPctResponses),
        "ROWPCT.RESPONSES" | "ROWPCT.RESPONSES.COUNT" => Some(StatKind::RowPctResponses),
        "TABLEPCT.RESPONSES" | "TABLEPCT.RESPONSES.COUNT" => Some(StatKind::TablePctResponses),
        "MEAN" => Some(StatKind::Mean),
        "STDDEV" | "SD" => Some(StatKind::StdDev),
        "SEMEAN" => Some(StatKind::SeMean),
        "MEDIAN" => Some(StatKind::Median),
        "MINIMUM" | "MIN" => Some(StatKind::Minimum),
        "MAXIMUM" | "MAX" => Some(StatKind::Maximum),
        "SUM" => Some(StatKind::Sum),
        "VALIDN" | "N" => Some(StatKind::ValidN),
        "TOTALN" => Some(StatKind::TotalN),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Remaining subcommands

fn parse_slabels(tokens: &[Token], out: &mut SLabelsSpec) -> Result<()> {
    let mut cur = Cursor::new(tokens);
    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "POSITION" => {
                cur.eat_punct('=');
                if let Some(w) = cur.next_word() {
                    out.position = match w.to_ascii_uppercase().as_str() {
                        "COLUMN" => AxisPosition::Column,
                        "ROW" => AxisPosition::Row,
                        "LAYER" => AxisPosition::Layer,
                        other => {
                            return Err(Error::semantic(format!(
                                "CTABLES /SLABELS POSITION={other} invalid"
                            )));
                        }
                    };
                }
            }
            "VISIBLE" => {
                cur.eat_punct('=');
                if let Some(w) = cur.next_word() {
                    out.visible = !w.eq_ignore_ascii_case("NO");
                }
            }
            _ => {
                if cur.eat_punct('=') {
                    cur.next();
                }
            }
        }
    }
    Ok(())
}

fn parse_clabels(tokens: &[Token], out: &mut CLabelsSpec) -> Result<()> {
    let mut cur = Cursor::new(tokens);
    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "AUTO" => out.mode = CLabelMode::Auto,
            "ROWLABELS" => {
                cur.eat_punct('=');
                if let Some(w) = cur.next_word() {
                    out.mode = match w.to_ascii_uppercase().as_str() {
                        "OPPOSITE" => CLabelMode::RowOpposite,
                        "LAYER" => CLabelMode::RowLayer,
                        _ => CLabelMode::Auto,
                    };
                }
            }
            "COLLABELS" => {
                cur.eat_punct('=');
                if let Some(w) = cur.next_word() {
                    out.mode = match w.to_ascii_uppercase().as_str() {
                        "OPPOSITE" => CLabelMode::ColOpposite,
                        "LAYER" => CLabelMode::ColLayer,
                        _ => CLabelMode::Auto,
                    };
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_vlabels(tokens: &[Token]) -> Result<VLabelsSpec> {
    let mut cur = Cursor::new(tokens);
    let mut variables = Vec::new();
    let mut display = VLabelDisplay::Default;

    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "VARIABLES" | "VARIABLE" => {
                cur.eat_punct('=');
                while let Some((w, adv)) = cur.peek_var_or_mrset_name() {
                    if w.eq_ignore_ascii_case("DISPLAY") {
                        break;
                    }
                    variables.push(w);
                    cur.pos += adv;
                    cur.eat_punct(',');
                }
            }
            "DISPLAY" => {
                cur.eat_punct('=');
                if let Some(w) = cur.next_word() {
                    display = match w.to_ascii_uppercase().as_str() {
                        "DEFAULT" => VLabelDisplay::Default,
                        "NAME" => VLabelDisplay::Name,
                        "LABEL" => VLabelDisplay::Label,
                        "BOTH" => VLabelDisplay::Both,
                        "NONE" => VLabelDisplay::None,
                        other => {
                            return Err(Error::semantic(format!(
                                "CTABLES /VLABELS DISPLAY={other} invalid"
                            )));
                        }
                    };
                }
            }
            _ => {}
        }
    }

    Ok(VLabelsSpec { variables, display })
}

fn parse_titles(tokens: &[Token], out: &mut TitlesSpec) -> Result<()> {
    let mut cur = Cursor::new(tokens);
    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "TITLE" => {
                cur.eat_punct('=');
                let mut lines = Vec::new();
                while let Some(s) = cur.next_str() {
                    lines.push(s);
                }
                if !lines.is_empty() {
                    out.title = Some(lines.join(" "));
                }
            }
            "CAPTION" => {
                cur.eat_punct('=');
                let mut lines = Vec::new();
                while let Some(s) = cur.next_str() {
                    lines.push(s);
                }
                if !lines.is_empty() {
                    out.caption = Some(lines.join(" "));
                }
            }
            "CORNER" => {
                cur.eat_punct('=');
                let mut lines = Vec::new();
                while let Some(s) = cur.next_str() {
                    lines.push(s);
                }
                if !lines.is_empty() {
                    out.corner = Some(lines.join(" "));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_weight(tokens: &[Token]) -> Result<Option<String>> {
    let mut cur = Cursor::new(tokens);
    while !cur.at_end() {
        if cur.eat_word("VARIABLE") || cur.eat_word("VAR") {
            cur.eat_punct('=');
            return Ok(cur.next_word().map(String::from));
        }
        cur.next();
    }
    Ok(None)
}

fn parse_smissing(tokens: &[Token]) -> Result<SMissing> {
    let mut cur = Cursor::new(tokens);
    while let Some(w) = cur.next_word() {
        match w.to_ascii_uppercase().as_str() {
            "VARIABLE" => return Ok(SMissing::Variable),
            "LISTWISE" => return Ok(SMissing::Listwise),
            _ => {}
        }
    }
    Ok(SMissing::Variable)
}

fn parse_hide_small_counts(tokens: &[Token]) -> Result<f64> {
    let mut cur = Cursor::new(tokens);
    while !cur.at_end() {
        if cur.eat_word("COUNT") {
            cur.eat_punct('=');
            if let Some(n) = cur.next_signed_number() {
                if n < 2.0 {
                    return Err(Error::semantic(
                        "CTABLES /HIDESMALLCOUNTS COUNT must be at least 2",
                    ));
                }
                return Ok(n);
            }
        }
        cur.next();
    }
    Ok(5.0)
}

fn parse_compare_test(tokens: &[Token]) -> Result<CompareTestSpec> {
    let mut cur = Cursor::new(tokens);
    let mut spec = CompareTestSpec::default();
    let invalid =
        |kw: &str, got: &str| Error::semantic(format!("CTABLES /COMPARETEST {kw}={got} invalid"));
    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        cur.eat_punct('=');
        match kw.as_str() {
            "ALPHA" => {
                let mut levels = Vec::new();
                while let Some(a) = cur.next_signed_number() {
                    if a <= 0.0 || a >= 1.0 {
                        return Err(Error::semantic(format!(
                            "CTABLES /COMPARETEST ALPHA={a} must be in (0, 1)"
                        )));
                    }
                    levels.push(a);
                    cur.eat_punct(',');
                }
                levels.sort_by(f64::total_cmp);
                match levels[..] {
                    [a] => spec.alpha = a,
                    [a, b] => {
                        spec.alpha = a;
                        spec.alpha_lower_case = (b > a).then_some(b);
                    }
                    _ => {
                        return Err(Error::semantic(
                            "CTABLES /COMPARETEST ALPHA takes one or two significance levels",
                        ));
                    }
                }
            }
            "MINBASE" => match cur.next_signed_number() {
                Some(mb) if mb >= 0.0 => spec.min_base = mb,
                _ => {
                    return Err(Error::semantic(
                        "CTABLES /COMPARETEST MINBASE must be a number of 0 or more",
                    ));
                }
            },
            "TYPE" | "ADJUST" | "MERGE" | "APA" | "STYLE" | "SHOWSIG" | "INCLUDEMRSETS"
            | "MEANSVARIANCE" | "CATEGORIES" => {
                let val = cur
                    .next_word()
                    .map(str::to_ascii_uppercase)
                    .unwrap_or_default();
                let yes_no = || match val.as_str() {
                    "YES" => Ok(true),
                    "NO" => Ok(false),
                    _ => Err(invalid(&kw, &val)),
                };
                match kw.as_str() {
                    "TYPE" => {
                        spec.kind = match val.as_str() {
                            "PROP" | "PROPORTION" | "PROPORTIONS" => CompareTestType::Prop,
                            "MEAN" | "MEANS" => CompareTestType::Mean,
                            _ => return Err(invalid(&kw, &val)),
                        };
                    }
                    "ADJUST" => {
                        spec.adjust = match val.as_str() {
                            "BONFERRONI" => CompareAdjust::Bonferroni,
                            "BH" => CompareAdjust::Bh,
                            "NONE" => CompareAdjust::None,
                            _ => return Err(invalid(&kw, &val)),
                        };
                    }
                    "MERGE" => spec.merge = yes_no()?,
                    "APA" => {
                        spec.apa = yes_no()?;
                        spec.merge |= spec.apa;
                    }
                    // Both styles print letter keys; the table's footnote explains them.
                    "STYLE" => {
                        if !matches!(val.as_str(), "APA" | "SIMPLE") {
                            return Err(invalid(&kw, &val));
                        }
                    }
                    "SHOWSIG" => spec.show_sig = yes_no()?,
                    "INCLUDEMRSETS" => spec.include_mrsets = yes_no()?,
                    "MEANSVARIANCE" => {
                        spec.tested_cats_variance = match val.as_str() {
                            "ALLCATS" => false,
                            "TESTEDCATS" => true,
                            _ => return Err(invalid(&kw, &val)),
                        };
                    }
                    _ => match val.as_str() {
                        "ALLVISIBLE" => {}
                        "SUBTOTALS" => {
                            return Err(Error::semantic(
                                "CTABLES /COMPARETEST CATEGORIES=SUBTOTALS is not supported yet",
                            ));
                        }
                        _ => return Err(invalid(&kw, &val)),
                    },
                }
            }
            // Deprecated in SPSS; documented as having no effect.
            "ORIGIN" => {
                cur.next_word();
            }
            other => {
                return Err(Error::semantic(format!(
                    "CTABLES /COMPARETEST: unknown keyword {other}"
                )));
            }
        }
    }
    // SPSS: significance values only appear in a separate table, so SHOWSIG wins.
    if spec.show_sig {
        spec.merge = false;
    }
    Ok(spec)
}

fn parse_format_sub(tokens: &[Token], out: &mut FormatSpec) -> Result<()> {
    let mut cur = Cursor::new(tokens);
    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "EMPTY" => {
                cur.eat_punct('=');
                if let Some(s) = cur.next_str() {
                    out.empty = EmptyCell::Custom(s);
                } else if let Some(w) = cur.next_word() {
                    out.empty = match w.to_ascii_uppercase().as_str() {
                        "ZERO" => EmptyCell::Zero,
                        "BLANK" => EmptyCell::Blank,
                        _ => EmptyCell::Zero,
                    };
                }
            }
            "MISSING" => {
                cur.eat_punct('=');
                if let Some(s) = cur.next_str() {
                    out.missing = s;
                }
            }
            _ => {
                if cur.eat_punct('=') {
                    cur.next();
                }
            }
        }
    }
    Ok(())
}

fn parse_mrsets_sub(tokens: &[Token], count_duplicates: &mut bool) -> Result<()> {
    let mut cur = Cursor::new(tokens);
    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "COUNTDUPLICATES" => {
                cur.eat_punct('=');
                let val = cur
                    .next_word()
                    .ok_or_else(|| {
                        Error::semantic("CTABLES /MRSETS COUNTDUPLICATES expects YES or NO")
                    })?
                    .to_ascii_uppercase();
                *count_duplicates = match val.as_str() {
                    "YES" => true,
                    "NO" => false,
                    other => {
                        return Err(Error::semantic(format!(
                            "CTABLES /MRSETS COUNTDUPLICATES={other} invalid"
                        )));
                    }
                };
            }
            _ => {
                if cur.eat_punct('=') {
                    cur.next();
                }
            }
        }
    }
    Ok(())
}

fn normalize_mrset_name(raw: String) -> String {
    if raw.starts_with('$') {
        raw
    } else {
        format!("${raw}")
    }
}

fn parse_mdgroup(tokens: &[Token]) -> Result<MrSet> {
    let mut cur = Cursor::new(tokens);
    let mut name: Option<String> = None;
    let mut label = String::new();
    let mut variables: Vec<String> = Vec::new();
    let mut counted: Option<Value> = None;
    let mut label_source = MrLabelSource::VarLabels;

    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "NAME" => {
                cur.eat_punct('=');
                let raw = cur.next_var_or_mrset_name().ok_or_else(|| {
                    Error::semantic("CTABLES /MDGROUP NAME expects a set name like $brands")
                })?;
                name = Some(normalize_mrset_name(raw));
            }
            "LABEL" => {
                cur.eat_punct('=');
                label = cur
                    .next_str()
                    .ok_or_else(|| Error::semantic("CTABLES /MDGROUP LABEL expects a string"))?;
            }
            "VARIABLES" | "VARIABLE" => {
                cur.eat_punct('=');
                while let Some((w, adv)) = cur.peek_var_or_mrset_name() {
                    let up = w.to_ascii_uppercase();
                    if matches!(
                        up.as_str(),
                        "NAME"
                            | "LABEL"
                            | "VALUE"
                            | "CATEGORYLABELS"
                            | "LABELSOURCE"
                            | "VARIABLES"
                            | "VARIABLE"
                    ) {
                        break;
                    }
                    variables.push(w);
                    cur.pos += adv;
                    cur.eat_punct(',');
                }
            }
            "VALUE" => {
                cur.eat_punct('=');
                if let Some(s) = cur.next_str() {
                    counted = Some(Value::Str(s));
                } else if let Some(n) = cur.next_signed_number() {
                    counted = Some(Value::Num(n));
                } else {
                    return Err(Error::semantic(
                        "CTABLES /MDGROUP VALUE expects a number or string",
                    ));
                }
            }
            "CATEGORYLABELS" => {
                cur.eat_punct('=');
                let val = cur
                    .next_word()
                    .ok_or_else(|| {
                        Error::semantic(
                            "CTABLES /MDGROUP CATEGORYLABELS expects VARLABELS or COUNTEDVALUES",
                        )
                    })?
                    .to_ascii_uppercase();
                label_source = match val.as_str() {
                    "VARLABELS" => MrLabelSource::VarLabels,
                    "COUNTEDVALUES" => MrLabelSource::CountedValueLabel,
                    other => {
                        return Err(Error::semantic(format!(
                            "CTABLES /MDGROUP CATEGORYLABELS={other} invalid"
                        )));
                    }
                };
            }
            "LABELSOURCE" => {
                cur.eat_punct('=');
                if let Some(w) = cur.next_word() {
                    match w.to_ascii_uppercase().as_str() {
                        "VARLABEL" => label_source = MrLabelSource::VarLabels,
                        "FIRSTCAT" => label_source = MrLabelSource::CountedValueLabel,
                        _ => {}
                    }
                }
            }
            _ => {
                if cur.eat_punct('=') {
                    cur.next();
                }
            }
        }
    }

    let name = name.ok_or_else(|| Error::semantic("CTABLES /MDGROUP requires NAME=$set"))?;
    if variables.is_empty() {
        return Err(Error::semantic(format!(
            "CTABLES /MDGROUP {name} requires VARIABLES=..."
        )));
    }
    let counted = counted
        .ok_or_else(|| Error::semantic(format!("CTABLES /MDGROUP {name} requires VALUE=...")))?;

    Ok(MrSet {
        name,
        label,
        kind: MrSetKind::Dichotomy {
            counted,
            label_source,
        },
        variables,
    })
}

fn parse_mcgroup(tokens: &[Token]) -> Result<MrSet> {
    let mut cur = Cursor::new(tokens);
    let mut name: Option<String> = None;
    let mut label = String::new();
    let mut variables: Vec<String> = Vec::new();

    while !cur.at_end() {
        let Some(kw) = cur.next_word().map(str::to_ascii_uppercase) else {
            cur.next();
            continue;
        };
        match kw.as_str() {
            "NAME" => {
                cur.eat_punct('=');
                let raw = cur.next_var_or_mrset_name().ok_or_else(|| {
                    Error::semantic("CTABLES /MCGROUP NAME expects a set name like $top3")
                })?;
                name = Some(normalize_mrset_name(raw));
            }
            "LABEL" => {
                cur.eat_punct('=');
                label = cur
                    .next_str()
                    .ok_or_else(|| Error::semantic("CTABLES /MCGROUP LABEL expects a string"))?;
            }
            "VARIABLES" | "VARIABLE" => {
                cur.eat_punct('=');
                while let Some((w, adv)) = cur.peek_var_or_mrset_name() {
                    let up = w.to_ascii_uppercase();
                    if matches!(up.as_str(), "NAME" | "LABEL" | "VARIABLES" | "VARIABLE") {
                        break;
                    }
                    variables.push(w);
                    cur.pos += adv;
                    cur.eat_punct(',');
                }
            }
            _ => {
                if cur.eat_punct('=') {
                    cur.next();
                }
            }
        }
    }

    let name = name.ok_or_else(|| Error::semantic("CTABLES /MCGROUP requires NAME=$set"))?;
    if variables.is_empty() {
        return Err(Error::semantic(format!(
            "CTABLES /MCGROUP {name} requires VARIABLES=..."
        )));
    }

    Ok(MrSet {
        name,
        label,
        kind: MrSetKind::Category,
        variables,
    })
}
