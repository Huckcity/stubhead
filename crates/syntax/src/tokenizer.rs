//! SPSS tokenizer.
//!
//! Rules: commands end at `.`; single- or double-quoted strings (doubled quote
//! escapes); `*` at command start comments to the end of the command; `/* */`
//! inline comments; `BEGIN DATA` switches to raw line capture until
//! `END DATA.`.  Newlines continue a command.

use stubhead_core::{Error, Result, Token, TokenKind};

/// A `BEGIN DATA` block captured from the source.
#[derive(Clone, Debug, Default)]
pub struct DataBlock {
    pub lines: Vec<String>,
    /// 1-based line number in the original source of `lines[0]`.
    pub start_line: u32,
    /// Number of lines consumed after the `BEGIN DATA` line (data lines + `END DATA`).
    pub skipped_lines: u32,
}

/// Result of tokenizing: the token stream plus the raw `BEGIN DATA` blocks in
/// source order, plus the `dnl` harness marker.
#[derive(Clone, Debug, Default)]
pub struct Lexed {
    pub tokens: Vec<Token>,
    pub blocks: Vec<DataBlock>,
    /// True when the source starts with an m4 `dnl` line (the PSPP autotest
    /// harness leaves one behind).  The CLI echoes it so the harness output
    /// matches.
    pub dnl_preamble: bool,
    /// Original source lines (after stripping any leading `dnl` line), 0-indexed.
    pub source_lines: Vec<String>,
}

pub fn tokenize(source: &str) -> Result<Vec<Token>> {
    Ok(lex(source)?.tokens)
}

pub fn lex(source: &str) -> Result<Lexed> {
    let (cleaned, blocks, dnl, source_lines) = extract_data_blocks(source);
    let tokens = lex_text(&cleaned, &blocks)?;
    Ok(Lexed {
        tokens,
        blocks,
        dnl_preamble: dnl,
        source_lines,
    })
}

fn lex_text(cleaned: &str, blocks: &[DataBlock]) -> Result<Vec<Token>> {
    let bytes: Vec<char> = cleaned.chars().collect();
    let mut tokens: Vec<Token> = Vec::new();
    let mut command_start = 0usize;
    let mut i = 0usize;
    let mut line = 1u32;
    let mut at_command_start = true;

    while i < bytes.len() {
        let c = bytes[i];
        if c == '\n' {
            line += 1;
            i += 1;
            if !at_command_start {
                // In SPSS syntax, a blank line terminates the current command
                // (except inside DEFINE ... !ENDDEFINE macro bodies).
                let in_define = tokens[command_start..]
                    .first()
                    .is_some_and(|t| t.is_word("DEFINE"));
                if !in_define {
                    let mut j = i;
                    while j < bytes.len()
                        && (bytes[j] == ' ' || bytes[j] == '\t' || bytes[j] == '\r')
                    {
                        j += 1;
                    }
                    let blank_line = j < bytes.len() && bytes[j] == '\n';
                    // In SPSS batch syntax, an unindented `DATA LIST` line terminates a preceding
                    // periodless `SET` command (e.g. `set FORMAT=F20.3\ndata list ...`).
                    let cur_is_set = tokens[command_start..]
                        .first()
                        .is_some_and(|t| t.is_word("SET"))
                        && tokens.len() > command_start + 1;
                    let next_is_data_list = j == i && {
                        let rem: String = bytes[i..bytes.len().min(i + 12)].iter().collect();
                        let up = rem.to_ascii_uppercase();
                        up.starts_with("DATA ") || up.starts_with("DATA\t")
                    };
                    if blank_line || (cur_is_set && next_is_data_list) {
                        tokens.push(Token {
                            kind: TokenKind::End,
                            line: line - 1,
                        });
                        command_start = tokens.len();
                        at_command_start = true;
                    }
                }
            }
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        // Inline comment.
        if c == '/' && bytes.get(i + 1) == Some(&'*') {
            i += 2;
            while i < bytes.len() && !(bytes[i] == '*' && bytes.get(i + 1) == Some(&'/')) {
                if bytes[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Command-leading comment, as PSPP segments it (`segment.c`): only a
        // period that is the last non-blank character on a line ends it, so
        // `* See http://example.com/x.` or `* e.g. this` stay comments. A
        // comment line without that period continues onto an indented next
        // line; a blank line, or a next line starting in column 1 or with
        // `+`, `-` or `.`, starts a new command (batch mode).
        if c == '*' && at_command_start {
            loop {
                let mut last = None;
                while i < bytes.len() && bytes[i] != '\n' {
                    if !bytes[i].is_whitespace() {
                        last = Some(bytes[i]);
                    }
                    i += 1;
                }
                if last == Some('.') || i >= bytes.len() {
                    break;
                }
                // `i` is at the newline; look at the next line.
                let next = i + 1;
                let mut j = next;
                while j < bytes.len() && (bytes[j] == ' ' || bytes[j] == '\t' || bytes[j] == '\r') {
                    j += 1;
                }
                let blank = j >= bytes.len() || bytes[j] == '\n';
                let new_command = blank || j == next || matches!(bytes[j], '+' | '-' | '.');
                if new_command {
                    break;
                }
                line += 1;
                i = next;
            }
            continue;
        }
        if c == '/' {
            // `VALUE LABELS ... /` at the end of a line is accepted by PSPP
            // as the end of the command.
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j] == ' ' || bytes[j] == '\t') {
                j += 1;
            }
            let eol = j >= bytes.len() || bytes[j] == '\n' || bytes[j] == '\r';
            if eol && tokens[command_start..].iter().any(|t| t.is_word("LABELS")) {
                tokens.push(Token {
                    kind: TokenKind::End,
                    line,
                });
                command_start = tokens.len();
                i = j;
                at_command_start = true;
                continue;
            }
        }
        if c == '\u{1}' {
            let end = bytes[i + 1..]
                .iter()
                .position(|&x| x == '\u{1}')
                .map(|p| i + 1 + p)
                .ok_or_else(|| Error::syntax(line, 1, "bad data placeholder".to_string()))?;
            let index: usize = bytes[i + 1..end]
                .iter()
                .collect::<String>()
                .parse()
                .map_err(|_| Error::syntax(line, 1, "bad data placeholder".to_string()))?;
            tokens.push(Token {
                kind: TokenKind::Data(vec![format!("\u{2}{index}")]),
                line,
            });
            tokens.push(Token {
                kind: TokenKind::End,
                line,
            });
            if let Some(blk) = blocks.get(index) {
                line += blk.skipped_lines;
            }
            i = end + 1;
            at_command_start = true;
            continue;
        }
        if c == '\'' || c == '"' {
            let quote = c;
            let start_line = line;
            i += 1;
            let mut value = String::new();
            loop {
                if i >= bytes.len() {
                    return Err(Error::syntax(
                        start_line,
                        1,
                        "unterminated string".to_string(),
                    ));
                }
                let ch = bytes[i];
                if ch == quote {
                    if bytes.get(i + 1) == Some(&quote) {
                        value.push(quote);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if ch == '\n' {
                    line += 1;
                }
                value.push(ch);
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Str(value),
                line: start_line,
            });
            at_command_start = false;
            continue;
        }
        if c == '.' {
            let next_is_boundary = bytes
                .get(i + 1)
                .map(|&n| n.is_whitespace() || n == '\u{1}' || n == '.')
                .unwrap_or(true);
            if next_is_boundary || at_command_start {
                tokens.push(Token {
                    kind: TokenKind::End,
                    line,
                });
                command_start = tokens.len();
                i += 1;
                at_command_start = true;
                continue;
            }
        }
        if c.is_ascii_digit() || (c == '.' && bytes.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            let start = i;
            let mut seen_dot = false;
            while i < bytes.len() {
                let ch = bytes[i];
                if ch.is_ascii_digit() {
                    i += 1;
                } else if ch == '.' && !seen_dot {
                    if bytes
                        .get(i + 1)
                        .map(|&n| n.is_whitespace() || n == '\u{1}')
                        .unwrap_or(true)
                        && i > start
                    {
                        break;
                    }
                    seen_dot = true;
                    i += 1;
                } else if (ch == 'e' || ch == 'E')
                    && bytes
                        .get(i + 1)
                        .is_some_and(|d| d.is_ascii_digit() || *d == '+' || *d == '-')
                {
                    i += 1;
                    if bytes.get(i).is_some_and(|d| *d == '+' || *d == '-') {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            let text: String = bytes[start..i].iter().collect();
            if let Ok(value) = text.parse::<f64>() {
                tokens.push(Token {
                    kind: TokenKind::Number(value),
                    line,
                });
                at_command_start = false;
                continue;
            }
            tokens.push(Token {
                kind: TokenKind::Word(text),
                line,
            });
            at_command_start = false;
            continue;
        }
        if is_word_char(c) {
            let start = i;
            while i < bytes.len() {
                let ch = bytes[i];
                if ch == '.' {
                    let next_is_boundary = bytes
                        .get(i + 1)
                        .map(|&n| n.is_whitespace() || n == '\u{1}')
                        .unwrap_or(true);
                    if next_is_boundary {
                        break;
                    }
                    i += 1;
                    continue;
                }
                if !is_word_char(ch) {
                    break;
                }
                i += 1;
            }
            let word: String = bytes[start..i].iter().collect();
            tokens.push(Token {
                kind: TokenKind::Word(word),
                line,
            });
            at_command_start = false;
            continue;
        }
        tokens.push(Token {
            kind: TokenKind::Punct(c),
            line,
        });
        at_command_start = false;
        i += 1;
    }
    Ok(tokens)
}

/// Index of a real `BEGIN DATA` command on the line (not inside a string).
fn find_begin_data(upper: &str) -> Option<usize> {
    let mut search_from = 0usize;
    while let Some(rel) = upper[search_from..].find("BEGIN DATA") {
        let pos = search_from + rel;
        let before = &upper[..pos];
        let quote_open =
            before.matches('\'').count() % 2 == 1 || before.matches('"').count() % 2 == 1;
        if !quote_open {
            return Some(pos);
        }
        search_from = pos + "BEGIN DATA".len();
    }
    None
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '@' | '#' | '$' | '_' | '.' | '!' | '\u{a3}' | '\u{20ac}')
}

/// If `line` ends a data block, the rest of the line: `END DATA. LIST.` gives
/// `LIST.`, which used to be thrown away.
fn after_end_data(line: &str) -> Option<&str> {
    let word = |s: &str, w: &str| s.get(..w.len()).is_some_and(|p| p.eq_ignore_ascii_case(w));
    let line = line.trim_start();
    if !word(line, "END") {
        return None;
    }
    let after = line[3..].trim_start();
    if after.len() == line.len() - 3 || !word(after, "DATA") {
        return None;
    }
    let rest = &after[4..];
    if rest.starts_with(|c: char| c != '.' && !c.is_whitespace()) {
        return None;
    }
    let rest = rest.trim_start();
    Some(rest.strip_prefix('.').unwrap_or(rest).trim())
}

/// Replace `BEGIN DATA ... END DATA.` blocks with placeholders and return the
/// raw lines of each block.
fn extract_data_blocks(source: &str) -> (String, Vec<DataBlock>, bool, Vec<String>) {
    let mut out = String::with_capacity(source.len());
    let mut blocks: Vec<DataBlock> = Vec::new();
    let mut dnl_preamble = false;
    let mut lines = source.lines();

    // A leading `dnl` line is an artifact of the PSPP autotest harness.
    let mut pending: Option<String> = None;
    if let Some(first) = lines.next() {
        if first.trim() == "dnl" {
            dnl_preamble = true;
        } else {
            pending = Some(first.to_string());
        }
    }
    let all: Vec<String> = pending
        .into_iter()
        .chain(lines.map(|l| l.to_string()))
        .collect();
    let source_lines = all.clone();
    let mut it = all.into_iter().enumerate();
    while let Some((idx, line)) = it.next() {
        let upper = line.to_ascii_uppercase();
        let pos = find_begin_data(&upper);
        if let Some(pos) = pos {
            out.push_str(&line[..pos]);
            out.push('\u{1}');
            out.push_str(&blocks.len().to_string());
            out.push('\u{1}');
            out.push('\n');
            let start_line = (idx as u32) + 2;
            let mut block = Vec::new();
            // What follows `END DATA.` on its line, if the block has an end.
            let mut rest: Option<String> = None;
            for (_, data_line) in it.by_ref() {
                rest = after_end_data(&data_line).map(str::to_string);
                if rest.is_some() {
                    break;
                }
                block.push(data_line);
            }
            let mut skipped_lines = block.len() as u32;
            match rest.as_deref() {
                Some("") => skipped_lines += 1,
                Some(rest) => {
                    out.push_str(rest);
                    out.push('\n');
                }
                None => {}
            }
            blocks.push(DataBlock {
                lines: block,
                start_line,
                skipped_lines,
            });
            continue;
        }
        out.push_str(&line);
        out.push('\n');
    }
    (out, blocks, dnl_preamble, source_lines)
}
