//! Command implementations: data definition, transformations, procedures.

use std::collections::HashMap;

use stubhead_core::{
    Command, Dataset, Error, Format, FormatKind, OutputItem, Result, Token, TokenKind, VarType,
};

use crate::expr::{self, Expr};
use crate::{Instr, Runtime};

/// Token cursor over a command's argument tokens.
pub struct Cur<'t> {
    tokens: &'t [Token],
    pos: usize,
}

impl<'t> Cur<'t> {
    pub fn new(tokens: &'t [Token]) -> Self {
        Cur { tokens, pos: 0 }
    }
    pub fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }
    pub fn peek(&self) -> Option<&'t Token> {
        self.tokens.get(self.pos)
    }
    pub fn peek_at(&self, n: usize) -> Option<&'t Token> {
        self.tokens.get(self.pos + n)
    }
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<&'t Token> {
        let t = self.tokens.get(self.pos);
        if t.is_some() {
            self.pos += 1;
        }
        t
    }
    pub fn save(&self) -> usize {
        self.pos
    }
    pub fn tokens(&self) -> &'t [Token] {
        self.tokens
    }
    pub fn restore(&mut self, pos: usize) {
        self.pos = pos;
    }
    pub fn word(&mut self) -> Option<&'t str> {
        match self.peek() {
            Some(Token {
                kind: TokenKind::Word(w),
                ..
            }) => {
                self.pos += 1;
                Some(w)
            }
            _ => None,
        }
    }
    pub fn peek_word(&self) -> Option<&'t str> {
        match self.peek() {
            Some(Token {
                kind: TokenKind::Word(w),
                ..
            }) => Some(w),
            _ => None,
        }
    }
    pub fn match_id(&mut self, word: &str) -> bool {
        if let Some(Token {
            kind: TokenKind::Word(w),
            ..
        }) = self.peek()
            && w.eq_ignore_ascii_case(word)
        {
            self.pos += 1;
            return true;
        }
        false
    }
    /// Matches `keyword` or an abbreviation of it of at least three letters,
    /// as PSPP's `lex_match_id` and SPSS do (`DESCEND`, `DESC` for
    /// `DESCENDING`).
    pub fn match_kw(&mut self, keyword: &str) -> bool {
        if let Some(Token {
            kind: TokenKind::Word(w),
            ..
        }) = self.peek()
            && keyword_matches(w, keyword)
        {
            self.pos += 1;
            return true;
        }
        false
    }
    pub fn match_punct(&mut self, c: char) -> bool {
        if let Some(Token {
            kind: TokenKind::Punct(p),
            ..
        }) = self.peek()
            && *p == c
        {
            self.pos += 1;
            return true;
        }
        false
    }
    pub fn peek_punct(&self, c: char) -> bool {
        matches!(self.peek(), Some(Token { kind: TokenKind::Punct(p), .. }) if *p == c)
    }
    pub fn expect_punct(&mut self, c: char) -> Result<()> {
        if self.match_punct(c) {
            Ok(())
        } else {
            Err(Error::semantic(format!("expected `{c}`")))
        }
    }
    pub fn match_assign(&mut self) -> bool {
        self.match_punct('=')
    }
    pub fn number(&mut self) -> Option<f64> {
        match self.peek() {
            Some(Token {
                kind: TokenKind::Number(n),
                ..
            }) => {
                self.pos += 1;
                Some(*n)
            }
            _ => None,
        }
    }
    pub fn string(&mut self) -> Option<&'t str> {
        match self.peek() {
            Some(Token {
                kind: TokenKind::Str(s),
                ..
            }) => {
                self.pos += 1;
                Some(s)
            }
            _ => None,
        }
    }
    /// Skip a balanced parenthesised group (assumes current token is `(`).
    pub fn skip_group(&mut self) -> Result<()> {
        self.expect_punct('(')?;
        let mut depth = 1;
        while let Some(tok) = self.next() {
            match tok.kind {
                TokenKind::Punct('(') => depth += 1,
                TokenKind::Punct(')') => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    /// Collect tokens until a top-level `/`, comma or end of command.
    pub fn collect_until_slash(&mut self) -> Vec<Token> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        while let Some(tok) = self.peek() {
            match &tok.kind {
                TokenKind::Punct('(') => depth += 1,
                TokenKind::Punct(')') => depth -= 1,
                TokenKind::Punct('/') if depth == 0 => break,
                _ => {}
            }
            out.push(tok.clone());
            self.pos += 1;
        }
        out
    }
    pub fn rest(&self) -> &'t [Token] {
        &self.tokens[self.pos.min(self.tokens.len())..]
    }
}

/// True if `word` is `keyword` or an abbreviation of it with at least three
/// letters, ignoring case.
pub fn keyword_matches(word: &str, keyword: &str) -> bool {
    if word.eq_ignore_ascii_case(keyword) {
        return true;
    }
    word.len() >= 3
        && word.len() < keyword.len()
        && keyword.is_char_boundary(word.len())
        && keyword[..word.len()].eq_ignore_ascii_case(word)
}

/// A variable name or a `A TO B` range in a variable list.
pub fn parse_var_list(data: &Dataset, cur: &mut Cur, allow_duplicates: bool) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    loop {
        if cur.at_end() || cur.peek_punct('/') || cur.peek_punct(')') || cur.peek_punct('=') {
            break;
        }
        if cur.match_punct(',') {
            continue;
        }
        let word = match cur.word() {
            Some(w) => w,
            None => break,
        };
        if word.eq_ignore_ascii_case("ALL") {
            for idx in 0..data.dict.vars.len() {
                if allow_duplicates || !out.contains(&idx) {
                    out.push(idx);
                }
            }
            continue;
        }
        let start = data
            .dict
            .by_name(word)
            .ok_or_else(|| Error::semantic(format!("unknown variable {word}")))?;
        if cur.match_id("TO") {
            let end_word = cur
                .word()
                .ok_or_else(|| Error::semantic("variable name expected after TO".to_string()))?;
            let end = data
                .dict
                .by_name(end_word)
                .ok_or_else(|| Error::semantic(format!("unknown variable {end_word}")))?;
            let (lo, hi) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            for idx in lo..=hi {
                if allow_duplicates || !out.contains(&idx) {
                    out.push(idx);
                }
            }
        } else if allow_duplicates || !out.contains(&start) {
            out.push(start);
        }
    }
    Ok(out)
}

/// Format spec names accepted in commands.
pub fn parse_format_word(word: &str) -> Result<Format> {
    let upper = word.to_ascii_uppercase();
    let split = upper
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(upper.len());
    let (name, rest) = upper.split_at(split);
    let (width, decimals) = match rest.split_once('.') {
        Some((w, d)) => (w.parse::<u8>().unwrap_or(0), d.parse::<u8>().unwrap_or(0)),
        None => (rest.parse::<u8>().unwrap_or(0), 0),
    };
    let kind = match name {
        "A" => FormatKind::A,
        "AHEX" => FormatKind::AHex,
        "F" => FormatKind::F,
        "E" => FormatKind::E,
        "COMMA" => FormatKind::Comma,
        "DOT" => FormatKind::Dot,
        "DOLLAR" => FormatKind::Dollar,
        "PCT" => FormatKind::Pct,
        "N" => FormatKind::N,
        "Z" => FormatKind::Z,
        "DATE" => FormatKind::Date,
        "ADATE" => FormatKind::Adate,
        "EDATE" => FormatKind::Edate,
        "SDATE" => FormatKind::SDate,
        "JDATE" => FormatKind::JDate,
        "QYR" => FormatKind::QYr,
        "MOYR" => FormatKind::MoYr,
        "WKYR" => FormatKind::WkYr,
        "DATETIME" => FormatKind::DateTime,
        "YMDHMS" => FormatKind::YmdHms,
        "TIME" => FormatKind::Time,
        "DTIME" => FormatKind::DTime,
        "MTIME" => FormatKind::MTime,
        "WKDAY" => FormatKind::Wkday,
        "MONTH" => FormatKind::Month,
        "CCA" => FormatKind::Cca,
        "CCB" => FormatKind::Ccb,
        "CCC" => FormatKind::Ccc,
        "CCD" => FormatKind::Ccd,
        "CCE" => FormatKind::Cce,
        other => return Err(Error::semantic(format!("unknown format {other}"))),
    };
    Ok(Format::new(kind, width, decimals))
}

/// Expand `A TO B` style names preserving zero padding (`var01 TO var08`).
pub fn range_names(start: &str, end: &str) -> Vec<String> {
    let digits: String = start
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let end_digits: String = end
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let a = match digits.parse::<u32>() {
        Ok(v) => v,
        Err(_) => return vec![start.to_string(), end.to_string()],
    };
    let b = match end_digits.parse::<u32>() {
        Ok(v) => v,
        Err(_) => return vec![start.to_string(), end.to_string()],
    };
    let prefix: String = start
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .to_string();
    let pad = if digits.len() > 1 && digits.starts_with('0') {
        digits.len()
    } else {
        0
    };
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let mut out = Vec::new();
    for i in lo..=hi {
        if pad > 0 {
            out.push(format!("{prefix}{i:0pad$}"));
        } else {
            out.push(format!("{prefix}{i}"));
        }
    }
    out
}

/// PSPP `fmt_to_string`.
pub fn spec_string(format: Format) -> String {
    let takes_decimals = matches!(
        format.kind,
        FormatKind::F
            | FormatKind::E
            | FormatKind::Comma
            | FormatKind::Dot
            | FormatKind::Dollar
            | FormatKind::Pct
            | FormatKind::N
            | FormatKind::Z
            | FormatKind::Time
            | FormatKind::DTime
            | FormatKind::MTime
            | FormatKind::DateTime
            | FormatKind::YmdHms
    );
    if takes_decimals || format.decimals > 0 {
        format!("{}{}.{}", format.name(), format.width, format.decimals)
    } else {
        format!("{}{}", format.name(), format.width)
    }
}

/// Input (field) format for a variable declaration.
pub fn input_format_for(kind: FormatKind, width: u8, decimals: u8) -> Format {
    Format::new(kind, width, decimals)
}

/// Output format derived from an input format, following PSPP.
pub fn output_format_from_input(input: Format) -> Format {
    match input.kind {
        FormatKind::F
        | FormatKind::Comma
        | FormatKind::Dot
        | FormatKind::Dollar
        | FormatKind::Pct => Format::new(input.kind, input.width, input.decimals),
        FormatKind::A => Format::new(FormatKind::A, input.width.max(1), 0),
        other => Format::new(other, input.width, input.decimals),
    }
}

pub fn default_input_width(kind: FormatKind) -> u8 {
    match kind {
        FormatKind::A => 1,
        FormatKind::Adate => 10,
        FormatKind::Date => 9,
        FormatKind::Edate => 8,
        FormatKind::SDate => 8,
        FormatKind::JDate => 5,
        FormatKind::QYr => 4,
        FormatKind::MoYr => 6,
        FormatKind::WkYr => 6,
        FormatKind::DateTime => 17,
        FormatKind::YmdHms => 17,
        FormatKind::Time => 5,
        FormatKind::DTime => 5,
        FormatKind::MTime => 5,
        FormatKind::Wkday => 3,
        FormatKind::Month => 3,
        _ => 1,
    }
}

pub fn var_type_public(format: Format) -> VarType {
    var_type_for_format(format)
}

pub fn var_type_for_format(format: Format) -> VarType {
    if format.is_string() {
        VarType::String(format.width.max(1) as u32)
    } else {
        VarType::Numeric
    }
}

impl<'a> Runtime<'a> {
    // ------------------------------------------------------------------
    // Control structures

    pub fn exec_commands(&mut self, commands: &[Command]) -> Result<()> {
        let mut i = 0usize;
        self.exec_block(commands, &mut i, &[])
    }

    pub fn exec_block(&mut self, commands: &[Command], i: &mut usize, stop: &[&str]) -> Result<()> {
        while *i < commands.len() {
            let name = commands[*i].name.clone();
            if stop.iter().any(|s| *s == name) {
                return Ok(());
            }
            match name.as_str() {
                "" => {
                    let cmd = &commands[*i];
                    if !cmd
                        .tokens
                        .iter()
                        .any(|t| matches!(t.kind, TokenKind::Data(_)))
                    {
                        // Anything that is neither data nor a named command
                        // (`1 + 2.`, `+.`) used to be skipped without a word.
                        return Err(Error::syntax(cmd.line, 1, "expecting command name"));
                    }
                    for tok in &commands[*i].tokens {
                        if let TokenKind::Data(lines) = &tok.kind
                            && let Some(first) = lines.first()
                            && let Some(rest) = first.strip_prefix('\u{2}')
                            && let Ok(idx) = rest.parse::<usize>()
                        {
                            self.ready_blocks.push(idx);
                        }
                    }
                    *i += 1;
                }
                "DO" => {
                    let next = commands[*i]
                        .tokens
                        .first()
                        .and_then(|t| t.word())
                        .map(|w| w.to_ascii_uppercase());
                    match next.as_deref() {
                        Some("IF") => self.do_if(commands, i)?,
                        Some("REPEAT") => self.do_repeat(commands, i)?,
                        _ => {
                            *i += 1;
                        }
                    }
                }
                "LOOP" => self.loop_block(commands, i)?,
                "DEFINE" => self.define_macro(commands, i)?,
                "MATRIX" => {
                    let next = commands[*i]
                        .tokens
                        .first()
                        .and_then(|t| t.word())
                        .map(|w| w.to_ascii_uppercase());
                    if next.as_deref() == Some("DATA") {
                        let cmd = commands[*i].clone();
                        self.dispatch(&cmd)?;
                        *i += 1;
                    } else {
                        crate::matrix_lang::run_matrix_program(self, commands, i)?;
                    }
                }
                "INPUT" => {
                    let next = commands[*i]
                        .tokens
                        .first()
                        .and_then(|t| t.word())
                        .map(|w| w.to_ascii_uppercase());
                    if next.as_deref() == Some("PROGRAM") {
                        self.input_program(commands, i)?;
                    } else {
                        *i += 1;
                    }
                }
                _ => {
                    let cmd = commands[*i].clone();
                    self.dispatch(&cmd)?;
                    *i += 1;
                }
            }
        }
        Ok(())
    }

    pub fn find_block_end(commands: &[Command], start: usize, kind: &str) -> usize {
        let mut depth = 0usize;
        let mut i = start;
        while i < commands.len() {
            let name = commands[i].name.as_str();
            let sub = commands[i]
                .tokens
                .first()
                .and_then(|t| t.word())
                .map(|w| w.to_ascii_uppercase());
            let starts = match kind {
                "LOOP" => name == "LOOP",
                "IF" => name == "DO" && sub.as_deref() == Some("IF"),
                "REPEAT" => name == "DO" && sub.as_deref() == Some("REPEAT"),
                _ => false,
            };
            if starts {
                depth += 1;
            } else if name == "END" && sub.as_deref() == Some(kind) {
                if depth == 0 {
                    return i;
                }
                depth -= 1;
            }
            i += 1;
        }
        commands.len()
    }

    fn do_if(&mut self, commands: &[Command], i: &mut usize) -> Result<()> {
        let header = &commands[*i];
        let mut cur = Cur::new(&header.tokens);
        cur.match_id("IF");
        let cond = expr::parse(cur.rest())?;
        let end = Self::find_block_end(commands, *i + 1, "IF");
        let mut then_cmds: Vec<Command> = Vec::new();
        let mut elifs_cmds: Vec<(Expr, Vec<Command>)> = Vec::new();
        let mut else_cmds: Vec<Command> = Vec::new();
        let mut mode = 0; // 0 then, 1 elif, 2 else
        let mut j = *i + 1;
        let mut branch_start = j;
        let flush_branch = |cmd_list: &[Command],
                            mode: &mut i32,
                            then_cmds: &mut Vec<Command>,
                            elifs: &mut Vec<(Expr, Vec<Command>)>,
                            els: &mut Vec<Command>,
                            cond_opt: Option<Expr>|
         -> Result<()> {
            let body: Vec<Command> = cmd_list.to_vec();
            match mode {
                0 => *then_cmds = body,
                1 => {
                    if let Some(c) = cond_opt {
                        elifs.push((c, body));
                    }
                }
                _ => *els = body,
            }
            Ok(())
        };
        let mut pending_cond: Option<Expr> = None;
        while j < end {
            let name = commands[j].name.as_str();
            if name == "ELSE" {
                flush_branch(
                    &commands[branch_start..j],
                    &mut mode,
                    &mut then_cmds,
                    &mut elifs_cmds,
                    &mut else_cmds,
                    pending_cond.take(),
                )?;
                let is_elseif = commands[j]
                    .tokens
                    .first()
                    .map(|t| t.is_word("IF"))
                    .unwrap_or(false);
                if is_elseif {
                    let mut c = Cur::new(&commands[j].tokens);
                    c.match_id("IF");
                    pending_cond = Some(expr::parse(c.rest())?);
                    mode = 1;
                } else {
                    mode = 2;
                }
                branch_start = j + 1;
            }
            j += 1;
        }
        flush_branch(
            &commands[branch_start..end.min(commands.len())],
            &mut mode,
            &mut then_cmds,
            &mut elifs_cmds,
            &mut else_cmds,
            pending_cond.take(),
        )?;

        // Check names in source order: a branch may create a variable that
        // a later ELSE IF condition reads.
        let mut cond = cond;
        self.resolve_expr(&mut cond, &[])?;
        self.check_expr(&cond, &[], expr::Want::Boolean)?;
        let then_instrs = self.compile_branch(&then_cmds)?;
        let mut elifs = Vec::new();
        for (mut c, body) in elifs_cmds {
            self.resolve_expr(&mut c, &[])?;
            self.check_expr(&c, &[], expr::Want::Boolean)?;
            elifs.push((c, self.compile_branch(&body)?));
        }
        let els = self.compile_branch(&else_cmds)?;
        self.instrs.push(Instr::If {
            cond,
            then: then_instrs,
            elifs,
            els,
        });
        *i = (end + 1).min(commands.len());
        Ok(())
    }

    fn loop_block(&mut self, commands: &[Command], i: &mut usize) -> Result<()> {
        let header = &commands[*i];
        let mut cur = Cur::new(&header.tokens);
        let var = cur
            .word()
            .ok_or_else(|| Error::semantic("LOOP variable expected".to_string()))?
            .to_string();
        cur.match_assign();
        let rest = cur.collect_until_slash();
        let to_pos = rest
            .iter()
            .position(|t| t.is_word("TO"))
            .ok_or_else(|| Error::semantic("LOOP requires TO".to_string()))?;
        let from = expr::parse(&rest[..to_pos])?;
        let mut end_pos = rest.len();
        let mut by_pos = None;
        if let Some(p) = rest.iter().position(|t| t.is_word("BY")) {
            end_pos = p;
            by_pos = Some(p);
        }
        let to = expr::parse(&rest[to_pos + 1..end_pos])?;
        let mut by = match by_pos {
            Some(p) => expr::parse(&rest[p + 1..])?,
            None => Expr::Num(1.0),
        };
        let (mut from, mut to) = (from, to);
        for e in [&mut from, &mut to, &mut by] {
            self.resolve_expr(e, &[])?;
            self.check_expr(e, &[], expr::Want::Value(expr::Ty::Number))?;
        }
        if crate::transforms::is_scratch(&var) {
            self.declare_scratch(&var, VarType::Numeric, Format::f8_2());
        }
        let end = Self::find_block_end(commands, *i + 1, "LOOP");
        let body = self.compile_branch(&commands[*i + 1..end])?;
        // A `#` loop variable is a scratch variable, handled by the case
        // instruction interpreter; a normal name writes a data variable.
        if var.starts_with('#') {
            self.instrs.push(Instr::Loop {
                var,
                from,
                to,
                by,
                body,
            });
        } else {
            self.ensure_variable(&var, VarType::Numeric, None);
            self.instrs.push(Instr::Loop {
                var,
                from,
                to,
                by,
                body,
            });
        }
        *i = (end + 1).min(commands.len());
        Ok(())
    }

    fn do_repeat(&mut self, commands: &[Command], i: &mut usize) -> Result<()> {
        let header = &commands[*i];
        let mut cur = Cur::new(&header.tokens);
        cur.match_id("REPEAT");
        let mut groups: Vec<(String, Vec<Token>)> = Vec::new();
        loop {
            if cur.at_end() {
                break;
            }
            let name = match cur.word() {
                Some(w) => w.to_string(),
                None => break,
            };
            cur.match_assign();
            let mut values = Vec::new();
            while let Some(tok) = cur.peek() {
                if matches!(tok.kind, TokenKind::Punct('/')) {
                    break;
                }
                values.push(tok.clone());
                cur.next();
            }
            cur.match_punct('/');
            groups.push((name, values));
        }
        let end = Self::find_block_end(commands, *i + 1, "REPEAT");
        let body = commands[*i + 1..end].to_vec();
        let iterations = groups.iter().map(|(_, v)| v.len()).max().unwrap_or(0);
        for it in 0..iterations {
            let mut substituted = body.clone();
            for (name, values) in &groups {
                let value = values.get(it).cloned();
                if let Some(value) = value {
                    for cmd in &mut substituted {
                        for tok in &mut cmd.tokens {
                            if let TokenKind::Word(w) = &tok.kind
                                && w.eq_ignore_ascii_case(name)
                            {
                                tok.kind = value.kind.clone();
                            }
                        }
                    }
                }
            }
            let instrs = self.compile_branch(&substituted)?;
            self.instrs.extend(instrs);
        }
        *i = (end + 1).min(commands.len());
        Ok(())
    }

    /// Compile a command list into per-case instructions.
    pub fn compile_branch(&mut self, commands: &[Command]) -> Result<Vec<Instr>> {
        let saved = std::mem::take(&mut self.instrs);
        let mut idx = 0usize;
        self.exec_block(commands, &mut idx, &[])?;
        Ok(std::mem::replace(&mut self.instrs, saved))
    }

    fn define_macro(&mut self, commands: &[Command], i: &mut usize) -> Result<()> {
        let header = &commands[*i];
        let mut cur = Cur::new(&header.tokens);
        let name = cur
            .word()
            .ok_or_else(|| Error::semantic("macro name expected".to_string()))?
            .to_string();
        let mut params: Vec<crate::MacroParam> = Vec::new();
        if cur.match_punct('(') {
            loop {
                if cur.match_punct(')') || cur.at_end() {
                    break;
                }
                cur.match_punct('/');
                let pname = match cur.word() {
                    Some(w) => w.to_string(),
                    None => break,
                };
                let mut default = None;
                let mut enclose = None;
                let mut quote = false;
                let known_spec = |w: &str| -> bool {
                    matches!(
                        w.to_ascii_uppercase().as_str(),
                        "!TOKENS"
                            | "!ENCLOSE"
                            | "!DEFAULT"
                            | "!QUOTE"
                            | "!EVAL"
                            | "!CHAREND"
                            | "!CMDEND"
                            | "!NULL"
                            | "!POS"
                    )
                };
                let has_spec = cur.peek_word().map(known_spec).unwrap_or(false);
                if cur.match_assign() || has_spec {
                    loop {
                        let spec = match cur.peek_word() {
                            Some(w) if known_spec(w) => w.to_ascii_uppercase(),
                            _ => break,
                        };
                        if spec.starts_with('!') {
                            cur.next();
                            if spec == "!ENCLOSE" {
                                let mut open = '(';
                                let mut close = ')';
                                if cur.match_punct('(') {
                                    if let Some(s) = cur.string() {
                                        open = s.chars().next().unwrap_or('(');
                                    }
                                    cur.match_punct(',');
                                    if let Some(s) = cur.string() {
                                        close = s.chars().next().unwrap_or(')');
                                    }
                                    cur.match_punct(')');
                                }
                                enclose = Some((open, close));
                            } else if spec == "!DEFAULT" {
                                if cur.match_punct('(') {
                                    let mut depth = 1;
                                    let mut value = Vec::new();
                                    while let Some(t) = cur.next() {
                                        match &t.kind {
                                            TokenKind::Punct('(') => {
                                                depth += 1;
                                                value.push(t.clone());
                                            }
                                            TokenKind::Punct(')') => {
                                                depth -= 1;
                                                if depth == 0 {
                                                    break;
                                                }
                                                value.push(t.clone());
                                            }
                                            _ => value.push(t.clone()),
                                        }
                                    }
                                    default = Some(tokens_text(&value));
                                }
                            } else if spec == "!QUOTE" {
                                quote = true;
                            } else if cur.peek_punct('(') {
                                cur.skip_group()?;
                            }
                        } else {
                            break;
                        }
                    }
                }
                params.push(crate::MacroParam {
                    name: pname,
                    default,
                    enclose,
                    quote,
                });
                if cur.at_end() {
                    break;
                }
            }
        }
        // Body tokens: whatever follows the parameter list (up to !ENDDEFINE)
        // plus every following command up to !ENDDEFINE.
        let start_line = header.line;
        let mut end_line = header.line;
        let mut body: Vec<Token> = Vec::new();
        let mut found_end = false;
        for tok in cur.rest() {
            if tok.is_word("!ENDDEFINE") {
                end_line = tok.line;
                found_end = true;
                break;
            }
            body.push(tok.clone());
        }
        let mut j = *i + 1;
        while !found_end && j < commands.len() {
            let cmd = &commands[j];
            if cmd.name.eq_ignore_ascii_case("!ENDDEFINE") {
                end_line = cmd.line;
                j += 1;
                break;
            }
            if let Some(pos) = cmd.tokens.iter().position(|t| t.is_word("!ENDDEFINE")) {
                end_line = cmd.tokens[pos].line;
                body.push(Token {
                    kind: TokenKind::Word(cmd.name.clone()),
                    line: cmd.line,
                });
                body.extend(cmd.tokens[..pos].iter().cloned());
                body.push(Token {
                    kind: TokenKind::End,
                    line: cmd.line,
                });
                j += 1;
                break;
            }
            if cmd.name.is_empty() {
                body.extend(cmd.tokens.iter().cloned());
            } else {
                body.push(Token {
                    kind: TokenKind::Word(cmd.name.clone()),
                    line: cmd.line,
                });
                body.extend(cmd.tokens.iter().cloned());
            }
            body.push(Token {
                kind: TokenKind::End,
                line: cmd.line,
            });
            j += 1;
        }
        self.macros.insert(
            name.to_ascii_uppercase(),
            crate::Macro {
                name: name.clone(),
                params,
                body: String::new(),
                start_line,
                end_line,
            },
        );
        self.macro_bodies.insert(name.to_ascii_uppercase(), body);
        *i = j.min(commands.len());
        Ok(())
    }

    /// Execute the body of a macro invocation with argument substitution.
    pub fn call_macro(&mut self, commands: &[Command], i: &mut usize) -> Result<()> {
        let header = &commands[*i];
        let name = header.name.clone();
        let key = name.to_ascii_uppercase();
        let body = match self.macro_bodies.get(&key) {
            Some(b) => b.clone(),
            None => return Err(Error::semantic(format!("unknown macro {name}"))),
        };
        let macro_def = self.macros.get(&key);
        let param_names: Vec<String> = macro_def
            .map(|m| m.params.iter().map(|p| p.name.clone()).collect())
            .unwrap_or_default();
        let defaults: Vec<Option<String>> = macro_def
            .map(|m| m.params.iter().map(|p| p.default.clone()).collect())
            .unwrap_or_default();

        // Parse arguments: `name=value` groups or positional values.
        let mut args = header.tokens.clone();
        if matches!(args.first().map(|t| &t.kind), Some(TokenKind::Punct('(')))
            && matches!(args.last().map(|t| &t.kind), Some(TokenKind::Punct(')')))
        {
            args = args[1..args.len() - 1].to_vec();
        }
        let mut positional: Vec<Vec<Token>> = Vec::new();
        let mut named: HashMap<String, Vec<Token>> = HashMap::new();
        let mut current_name: Option<String> = None;
        let mut current: Vec<Token> = Vec::new();
        let mut trailing_macro: Option<Command> = None;
        let mut ai = 0usize;
        while ai < args.len() {
            let tok = args[ai].clone();
            // If we encounter another defined macro call while scanning arguments
            // (e.g. consecutive macro calls without periods), split there so each
            // invocation sees only its own arguments.
            if let TokenKind::Word(w) = &tok.kind
                && w.starts_with('!')
                && self.macro_bodies.contains_key(&w.to_ascii_uppercase())
            {
                trailing_macro = Some(Command {
                    name: w.to_ascii_uppercase(),
                    tokens: args[(ai + 1)..].to_vec(),
                    line: tok.line,
                });
                break;
            }
            ai += 1;
            if let TokenKind::Word(w) = &tok.kind {
                let bare = w.trim_start_matches('!').to_ascii_uppercase();
                if param_names.iter().any(|p| p.eq_ignore_ascii_case(&bare)) {
                    if !current.is_empty() || current_name.is_some() {
                        match current_name.take() {
                            Some(n) => {
                                named.insert(n, std::mem::take(&mut current));
                            }
                            None => positional.push(std::mem::take(&mut current)),
                        }
                    }
                    current_name = Some(bare);
                    current.clear();
                    // Skip the `=` between a named argument and its value.
                    if matches!(args.get(ai).map(|t| &t.kind), Some(TokenKind::Punct('='))) {
                        ai += 1;
                    }
                    continue;
                }
            }
            current.push(tok);
        }
        if !current.is_empty() || current_name.is_some() {
            match current_name.take() {
                Some(n) => {
                    named.insert(n, current);
                }
                None => positional.push(current),
            }
        }

        let mut env: HashMap<String, Vec<Token>> = HashMap::new();
        for (pi, pname) in param_names.iter().enumerate() {
            let pkey = pname.to_ascii_uppercase();
            let mut value = named
                .get(&pkey)
                .cloned()
                .or_else(|| positional.get(pi).cloned())
                .unwrap_or_default();
            if value.is_empty()
                && let Some(Some(default)) = defaults.get(pi)
                && let Ok(toks) = crate::tokenizer::tokenize(default)
            {
                value = toks;
            }
            env.insert(format!("!{}", pkey.trim_start_matches('!')), value);
        }
        for (idx, arg) in positional.iter().enumerate() {
            env.insert(format!("!{}", idx + 1), arg.clone());
        }
        // Shadowing rule: `!pos` is always the first positional.
        if let Some(first) = positional.first() {
            env.insert("!POS".to_string(), first.clone());
        }

        let macro_defs = self.macro_bodies.clone();
        let expanded = macro_expand_tokens(&body, &mut env, &macro_defs);
        if self.debug_expand {
            let cmds = crate::split_commands(expanded);
            for cmd in cmds {
                let text = command_to_text(&cmd);
                let text = text.trim_end_matches('.').to_string();
                for line in text.split('\n') {
                    if !line.is_empty() {
                        self.session.emit(OutputItem::Text(line.to_string()));
                    }
                }
            }
            if let Some(next_cmd) = trailing_macro {
                let mut next_i = 0usize;
                let wrapper = std::slice::from_ref(&next_cmd);
                self.call_macro(wrapper, &mut next_i)?;
            }
            return Ok(());
        }
        let cmds = crate::split_commands(expanded);
        let mut idx = 0usize;
        self.exec_block(&cmds, &mut idx, &[])?;
        if let Some(next_cmd) = trailing_macro {
            let mut next_i = 0usize;
            let wrapper = std::slice::from_ref(&next_cmd);
            self.call_macro(wrapper, &mut next_i)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Dispatch

    pub fn dispatch(&mut self, cmd: &Command) -> Result<()> {
        let canonical = canonical_command_name(&cmd.name);
        let owned_cmd;
        let cmd = if canonical != cmd.name {
            owned_cmd = Command {
                name: canonical.to_string(),
                tokens: cmd.tokens.clone(),
                line: cmd.line,
            };
            &owned_cmd
        } else {
            cmd
        };
        let grammar_cmd;
        let dict = &self.data().dict;
        let is_var = |w: &str| dict.by_name(w).is_some();
        let canonical = crate::grammar::canonicalize(cmd, &is_var)?;
        let cmd = match canonical {
            Some((canon, warnings)) => {
                for w in &warnings {
                    self.emit_diag(cmd.line, "warning", w);
                }
                grammar_cmd = canon;
                &grammar_cmd
            }
            None => cmd,
        };
        let name = cmd.name.clone();
        if name.starts_with('!') {
            let mut i = 0usize;
            let wrapper = std::slice::from_ref(cmd);
            return self.call_macro(wrapper, &mut i);
        }
        let is_proc = matches!(
            name.as_str(),
            "LIST"
                | "PRINT"
                | "AGGREGATE"
                | "DESCRIPTIVES"
                | "FREQUENCIES"
                | "CROSSTABS"
                | "EXAMINE"
                | "MEANS"
                | "CORRELATIONS"
                | "T-TEST"
                | "ONEWAY"
                | "FACTOR"
                | "REGRESSION"
                | "NPAR"
                | "GLM"
                | "UNIANOVA"
                | "LOGISTIC"
                | "RANK"
                | "QUICK"
                | "CTABLES"
                | "GRAPH"
                | "RELIABILITY"
                | "KM"
                | "COXREG"
                | "MIXED"
                | "CSDESCRIPTIVES"
                | "ROC"
                | "PARTIAL"
                | "SAVE"
                | "XSAVE"
                | "EXPORT"
                | "XEXPORT"
        );
        let result = self.dispatch_inner(cmd);
        if result.is_ok() && is_proc {
            self.end_temporary();
        }
        result
    }

    fn dispatch_inner(&mut self, cmd: &Command) -> Result<()> {
        match cmd.name.as_str() {
            "DATA" => self.data_list(cmd),
            "GET" | "IMPORT" => self.get(cmd),
            "SAVE" | "XSAVE" => self.save(cmd),
            "EXPORT" | "XEXPORT" => self.export_por(cmd),
            "FILE" => self.file_handle(cmd),
            "CLOSE" => Ok(()),
            "LIST" => self.list(cmd),
            "PRINT" => self.print(cmd),
            "ECHO" => self.echo(cmd),
            "SHOW" => self.show(cmd),
            "DISPLAY" => self.display(cmd),
            "HOST" => self.host(cmd),
            "INCLUDE" | "INSERT" => self.include(cmd),
            "COMPUTE" => self.compute(cmd),
            "IF" => self.if_cmd(cmd),
            "RECODE" => self.recode(cmd),
            "COUNT" => self.count(cmd),
            "AUTORECODE" => self.autorecode(cmd),
            "SELECT" => self.select_if(cmd),
            "FILTER" => self.filter(cmd),
            "WEIGHT" => self.weight(cmd),
            "SPLIT" => self.split_file(cmd),
            "RANK" => self.rank(cmd),
            "DESCRIPTIVES" => self.descriptives_cmd(cmd),
            "MISSING" => self.missing_values(cmd),
            "VALUE" => self.value_labels(cmd),
            "VARIABLE" => self.variable_labels(cmd),
            "FORMATS" | "FORMAT" => self.formats(cmd),
            "RENAME" => self.rename(cmd),
            "DELETE" => self.delete_variables(cmd),
            "SORT" => self.sort_cases(cmd),
            "NUMERIC" => self.numeric(cmd),
            "STRING" => self.string(cmd),
            "VECTOR" => self.vector(cmd),
            "TEMPORARY" => {
                self.temporary()?;
                Ok(())
            }
            "N" => self.n_of_cases(cmd),
            "DATASET" => self.dataset_cmd(cmd),
            "AGGREGATE" => self.aggregate(cmd),
            "FLIP" => self.flip(cmd),
            "MATRIX" => self.matrix_data(cmd),
            "FACTOR" if crate::factor_matrix::has_matrix_subcommand(cmd) => {
                crate::factor_matrix::run(self, cmd)
            }
            "REGRESSION" if crate::regression_ext::should_handle(cmd) => {
                crate::regression_ext::run(self, cmd)
            }
            "EXAMINE" => crate::examine_ext::run(self, cmd),
            "MRSETS" => crate::mrsets::run(self, cmd),
            "MCONVERT" => crate::matrix::mconvert(self, cmd),
            "MATCH" => self.match_files(cmd),
            "ADD" => self.add_cmd(cmd),
            "NPAR" => {
                self.flush()?;
                if self.dispatch_stats(cmd)? {
                    Ok(())
                } else {
                    crate::npar::run(self, cmd)
                }
            }
            "QUICK" => {
                self.flush()?;
                if self.dispatch_stats(cmd)? {
                    Ok(())
                } else {
                    crate::quick_cluster::run(self, cmd)
                }
            }
            "APPLY" => self.apply_dictionary(cmd),
            "SYSFILE" => self.sysfile_info(cmd),
            "UPDATE" => Ok(()),
            "NEW" => {
                self.new_file();
                Ok(())
            }
            "EXECUTE" => self.flush(),
            "SET" => self.set(cmd),
            "PRESERVE" => {
                let snapshot = self.settings.clone();
                self.settings_stack.push(snapshot);
                Ok(())
            }
            "RESTORE" => {
                if let Some(snapshot) = self.settings_stack.pop() {
                    self.settings = snapshot;
                }
                Ok(())
            }
            "TITLE" | "SUBTITLE" | "COMMENT" | "LEAVE" | "CACHE" | "CD" | "PERMISSIONS" => Ok(()),
            "OUTPUT" => self.output_modify(cmd),
            "FREQUENCIES" => self.frequencies_cmd(cmd),
            "CROSSTABS" => self.crosstabs_cmd(cmd),
            "LABELS" => Ok(()),
            "DEBUG" => {
                if cmd
                    .tokens
                    .first()
                    .map(|t| t.is_word("EXPAND"))
                    .unwrap_or(false)
                {
                    self.debug_expand = true;
                } else if cmd
                    .tokens
                    .first()
                    .map(|t| t.is_word("PAPER"))
                    .unwrap_or(false)
                {
                    self.debug_paper_size(cmd);
                } else if cmd
                    .tokens
                    .first()
                    .map(|t| t.is_word("MATRIX"))
                    .unwrap_or(false)
                {
                    crate::matrix::debug_matrix_read(self, cmd)?;
                }
                Ok(())
            }
            other => {
                self.flush()?;
                if self.dispatch_stats(cmd)? {
                    Ok(())
                } else {
                    Err(Error::syntax(
                        cmd.line,
                        1,
                        format!("unsupported command {other}"),
                    ))
                }
            }
        }
    }
    fn debug_paper_size(&mut self, cmd: &Command) {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("PAPER");
        cur.match_id("SIZE");
        let spec = cur.string().unwrap_or("");
        let resolved = if spec.is_empty() {
            std::env::var("PAPERSIZE").unwrap_or_else(|_| "letter".to_string())
        } else {
            spec.to_string()
        };
        if let Some((mm_w, mm_h)) = parse_paper_size_mm(&resolved) {
            let in_w = mm_w / 25.4;
            let in_h = mm_h / 25.4;
            self.session.emit(OutputItem::Text(format!(
                "\"{spec}\" => {in_w:.1} x {in_h:.1} in, {mm_w:.0} x {mm_h:.0} mm"
            )));
        }
    }
}

fn parse_paper_size_mm(spec: &str) -> Option<(f64, f64)> {
    let lower = spec.trim().to_ascii_lowercase();
    match lower.as_str() {
        "letter" | "usletter" | "" => return Some((215.9, 279.4)),
        "legal" => return Some((215.9, 355.6)),
        "a3" => return Some((297.0, 420.0)),
        "a4" => return Some((210.0, 297.0)),
        "a5" => return Some((148.0, 210.0)),
        "b5" => return Some((176.0, 250.0)),
        "executive" => return Some((184.15, 266.7)),
        _ => {}
    }
    let (w_str, rest) = lower.split_once('x')?;
    let (h_str, factor) = if let Some(h) = rest.strip_suffix("mm") {
        (h, 1.0)
    } else if let Some(h) = rest.strip_suffix("cm") {
        (h, 10.0)
    } else if let Some(h) = rest.strip_suffix("in") {
        (h, 25.4)
    } else if let Some(h) = rest.strip_suffix("pt") {
        (h, 25.4 / 72.0)
    } else {
        (rest, 1.0)
    };
    let w: f64 = w_str.trim().parse().ok()?;
    let h: f64 = h_str.trim().parse().ok()?;
    Some((w * factor, h * factor))
}

fn canonical_command_name(name: &str) -> &str {
    const KNOWN: &[&str] = &[
        "DATA",
        "DATASET",
        "GET",
        "SAVE",
        "XSAVE",
        "FILE",
        "FILTER",
        "CLOSE",
        "LIST",
        "PRINT",
        "ECHO",
        "SHOW",
        "DISPLAY",
        "HOST",
        "INCLUDE",
        "INSERT",
        "COMPUTE",
        "COMMENT",
        "IF",
        "RECODE",
        "COUNT",
        "AUTORECODE",
        "SELECT",
        "WEIGHT",
        "SPLIT",
        "RANK",
        "MISSING",
        "VALUE",
        "VARIABLE",
        "FORMATS",
        "FORMAT",
        "RENAME",
        "DELETE",
        "SORT",
        "NUMERIC",
        "STRING",
        "VECTOR",
        "TEMPORARY",
        "N",
        "AGGREGATE",
        "FLIP",
        "MATRIX",
        "MATCH",
        "MCONVERT",
        "APPLY",
        "ADD",
        "UPDATE",
        "NEW",
        "EXECUTE",
        "SET",
        "PRESERVE",
        "RESTORE",
        "TITLE",
        "SUBTITLE",
        "LEAVE",
        "CACHE",
        "CD",
        "OUTPUT",
        "GRAPH",
        "PERMISSIONS",
        "LABELS",
        "DEBUG",
        "DESCRIPTIVES",
        "FREQUENCIES",
        "CROSSTABS",
        "EXAMINE",
        "MEANS",
        "CORRELATIONS",
        "T-TEST",
        "T",
        "ONEWAY",
        "FACTOR",
        "REGRESSION",
        "NPAR",
        "GLM",
        "LOGISTIC",
        "QUICK",
        "CTABLES",
        "RELIABILITY",
        "KM",
        "COXREG",
        "MIXED",
        "CSDESCRIPTIVES",
        "ROC",
        "PARTIAL",
        "MRSETS",
        "SYSFILE",
        "IMPORT",
        "EXPORT",
        "DEFINE",
    ];
    if KNOWN.contains(&name) {
        return name;
    }
    if name.len() < 3 {
        return name;
    }
    let mut found: Option<&str> = None;
    for &cand in KNOWN {
        if cand.starts_with(name) {
            if found.is_some() {
                return name;
            }
            found = Some(cand);
        }
    }
    found.unwrap_or(name)
}

fn tokens_text(tokens: &[Token]) -> String {
    let mut out: Vec<String> = Vec::new();
    for tok in tokens {
        match &tok.kind {
            TokenKind::Word(w) => out.push(w.clone()),
            TokenKind::Number(n) => out.push(format_number_literal(*n)),
            TokenKind::Str(s) => out.push(s.clone()),
            TokenKind::Punct(c) => out.push(c.to_string()),
            _ => {}
        }
    }
    out.join(" ")
}

/// Expand a macro body: parameter substitution, `!LET`, `!QUOTE`, `!EVAL` and
/// simple macro expressions.
fn macro_expand_tokens(
    tokens: &[Token],
    env: &mut HashMap<String, Vec<Token>>,
    macro_defs: &HashMap<String, Vec<Token>>,
) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        match &tokens[i].kind {
            TokenKind::Word(w) if w.eq_ignore_ascii_case("!LET") => {
                // !LET !name = value... (the value is the rest of the line)
                let let_line = tokens[i].line;
                let name = match tokens.get(i + 1).and_then(|t| t.word()) {
                    Some(n) => n.to_string(),
                    None => {
                        i += 1;
                        continue;
                    }
                };
                i += 2;
                if i < tokens.len() && matches!(tokens[i].kind, TokenKind::Punct('=')) {
                    i += 1;
                }
                let mut value: Vec<Token> = Vec::new();
                while i < tokens.len()
                    && !matches!(tokens[i].kind, TokenKind::End)
                    && tokens[i].line == let_line
                {
                    value.push(tokens[i].clone());
                    i += 1;
                }
                let expanded = macro_expand_tokens(&value, env, macro_defs);
                let evaluated = if matches!(
                    expanded.first().map(|t| &t.kind),
                    Some(TokenKind::Punct('('))
                ) {
                    evaluate_macro_value(&expanded)
                } else {
                    expanded
                };
                env.insert(name.to_ascii_uppercase(), evaluated);
                continue;
            }
            TokenKind::End => {
                out.push(tokens[i].clone());
                i += 1;
            }
            _ => {
                if let Some(replacement) = macro_function(&tokens[i..], env, macro_defs) {
                    let (tokens_out, consumed) = replacement;
                    out.extend(tokens_out);
                    i += consumed;
                    continue;
                }
                if let TokenKind::Word(w) = &tokens[i].kind
                    && w.starts_with('!')
                {
                    if let Some(value) = env.get(&w.to_ascii_uppercase()) {
                        out.extend(value.iter().cloned());
                        i += 1;
                        continue;
                    }
                    if let Some(body) = macro_defs.get(&w.to_ascii_uppercase()) {
                        let mut inner_env = env.clone();
                        let expanded = macro_expand_tokens(body, &mut inner_env, macro_defs);
                        out.extend(expanded);
                        i += 1;
                        continue;
                    }
                }
                out.push(tokens[i].clone());
                i += 1;
            }
        }
    }
    out
}

fn macro_function(
    tokens: &[Token],
    env: &HashMap<String, Vec<Token>>,
    macro_defs: &HashMap<String, Vec<Token>>,
) -> Option<(Vec<Token>, usize)> {
    let word = {
        let w = tokens.first().and_then(|t| t.word())?;
        w.to_ascii_uppercase()
    };
    if word != "!QUOTE" && word != "!EVAL" {
        return None;
    }
    if !matches!(tokens.get(1).map(|t| &t.kind), Some(TokenKind::Punct('('))) {
        return None;
    }
    let mut depth = 0usize;
    let mut end = 1usize;
    while end < tokens.len() {
        match &tokens[end].kind {
            TokenKind::Punct('(') => depth += 1,
            TokenKind::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        end += 1;
    }
    let inner: Vec<Token> = tokens[2..end.min(tokens.len())].to_vec();
    let mut env2 = env.clone();
    let expanded = macro_expand_tokens(&inner, &mut env2, macro_defs);
    let value = if word == "!QUOTE" {
        vec![Token {
            kind: TokenKind::Str(tokens_text(&expanded).trim().to_string()),
            line: 1,
        }]
    } else {
        evaluate_macro_value(&expanded)
    };
    Some((value, end + 1))
}

fn evaluate_macro_value(tokens: &[Token]) -> Vec<Token> {
    let mut inner: Vec<Token> = tokens.to_vec();
    if inner.len() >= 2
        && matches!(inner.first().map(|t| &t.kind), Some(TokenKind::Punct('(')))
        && matches!(inner.last().map(|t| &t.kind), Some(TokenKind::Punct(')')))
    {
        inner = inner[1..inner.len() - 1].to_vec();
    }
    // String comparison: "a" = "b" -> 0/1.
    if let Some(eq) = inner
        .iter()
        .position(|t| matches!(t.kind, TokenKind::Punct('=')))
    {
        let left = tokens_text(&inner[..eq]);
        let right = tokens_text(&inner[eq + 1..]);
        let result = if left.trim_matches('\'').trim() == right.trim_matches('\'').trim() {
            1.0
        } else {
            0.0
        };
        return vec![Token {
            kind: TokenKind::Number(result),
            line: 1,
        }];
    }
    // Numeric expression: fall back to the syntax expression evaluator.
    if let Ok(expr) = crate::expr::parse(&inner) {
        let data = stubhead_core::Dataset::default();
        let scratch = HashMap::new();
        let eval = crate::expr::Eval {
            data: &data,
            case: 0,
            scratch: &scratch,
            lag: None,
            filter_missing: false,
        };
        if let crate::expr::Val::Num(x) = eval.eval(&expr) {
            return vec![Token {
                kind: TokenKind::Number(x),
                line: 1,
            }];
        }
    }
    inner
}

fn format_number_literal(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn command_to_text(cmd: &Command) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !cmd.name.is_empty() {
        parts.push(cmd.name.clone());
    }
    for tok in &cmd.tokens {
        match &tok.kind {
            TokenKind::Word(w) => parts.push(w.clone()),
            TokenKind::Number(n) => parts.push(format_number_literal(*n)),
            TokenKind::Str(s) => parts.push(s.clone()),
            TokenKind::Punct(c) => parts.push(c.to_string()),
            TokenKind::Data(_) => {}
            TokenKind::End => {}
        }
    }
    let mut text = String::new();
    for part in parts {
        if part == ")" || part == "," || part == "." {
            text.push_str(&part);
        } else if part == "(" {
            if !text.is_empty() && !text.ends_with(' ') {
                text.push(' ');
            }
            text.push('(');
        } else {
            if !text.is_empty() && !text.ends_with('(') {
                text.push(' ');
            }
            text.push_str(&part);
        }
    }
    text.push('.');
    text
}
