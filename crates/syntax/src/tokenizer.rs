//! SPSS tokenizer.
//!
//! Rules: commands end at `.`; single- or double-quoted strings (doubled quote
//! escapes); `*` at command start comments to the end of the command; `/* */`
//! inline comments; `BEGIN DATA` switches to raw line capture until
//! `END DATA.`.

use stubhead_core::{Error, Result, Token, TokenKind};

pub fn tokenize(source: &str) -> Result<Vec<Token>> {
    let (cleaned, blocks) = extract_data_blocks(source);
    let bytes: Vec<char> = cleaned.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut at_command_start = true;

    while i < bytes.len() {
        let c = bytes[i];
        if c == '\n' {
            line += 1;
            i += 1;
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
        // Command-leading comment.
        if c == '*' && at_command_start {
            while i < bytes.len() && bytes[i] != '.' {
                if bytes[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if c == '\u{1}' {
            // Data block placeholder: \x01<index>\x01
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
                kind: TokenKind::Data(blocks.get(index).cloned().unwrap_or_default()),
                line,
            });
            tokens.push(Token {
                kind: TokenKind::End,
                line,
            });
            i = end + 1;
            at_command_start = false;
            continue;
        }
        if c == '\'' || c == '"' {
            let quote = c;
            let start_line = line;
            i += 1;
            let mut value = String::new();
            loop {
                if i >= bytes.len() {
                    return Err(Error::syntax(start_line, 1, "unterminated string".to_string()));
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
                    // A dot followed by whitespace terminates the command.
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
                    && bytes.get(i + 1).is_some_and(|d| {
                        d.is_ascii_digit() || *d == '+' || *d == '-'
                    })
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
            // Not a number after all; emit as a word.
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

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '@' | '#' | '$' | '_' | '.' | '\u{a3}' | '\u{20ac}')
}

/// Replace `BEGIN DATA ... END DATA.` blocks with placeholders and return the
/// raw lines of each block.
fn extract_data_blocks(source: &str) -> (String, Vec<Vec<String>>) {
    let mut out = String::with_capacity(source.len());
    let mut blocks: Vec<Vec<String>> = Vec::new();
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        let upper = line.to_ascii_uppercase();
        if let Some(pos) = upper.find("BEGIN DATA") {
            out.push_str(&line[..pos]);
            out.push('\u{1}');
            out.push_str(&blocks.len().to_string());
            out.push('\u{1}');
            out.push('\n');
            let mut block = Vec::new();
            for data_line in lines.by_ref() {
                if data_line.trim_start().to_ascii_uppercase().starts_with("END DATA") {
                    break;
                }
                block.push(data_line.to_string());
            }
            blocks.push(block);
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, blocks)
}
