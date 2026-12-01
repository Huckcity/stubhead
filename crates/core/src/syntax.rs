//! Command tokens shared by the syntax and statistics engines.

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Word(String),
    Number(f64),
    Str(String),
    Punct(char),
    /// Raw lines of a `BEGIN DATA` block.
    Data(Vec<String>),
    /// Command terminator (`.` in the source).
    End,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub line: u32,
}

impl Token {
    pub fn word(&self) -> Option<&str> {
        match &self.kind {
            TokenKind::Word(w) => Some(w),
            _ => None,
        }
    }
    pub fn is_word(&self, word: &str) -> bool {
        self.word()
            .is_some_and(|w| w.eq_ignore_ascii_case(word))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    /// Upper-cased command name.
    pub name: String,
    pub tokens: Vec<Token>,
    pub line: u32,
}

impl Command {
    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

/// Split a token stream into commands on `TokenKind::End`.
pub fn split_commands(tokens: Vec<Token>) -> Vec<Command> {
    let mut out: Vec<Command> = Vec::new();
    let mut current: Vec<Token> = Vec::new();
    for token in tokens {
        if matches!(token.kind, TokenKind::End) {
            if current.len() == 1 && matches!(current[0].kind, TokenKind::Data(_)) {
                if let Some(prev) = out.last_mut() {
                    let data = current.pop().unwrap();
                    prev.tokens.push(data);
                    continue;
                }
            }
            if let Some(first) = current.first() {
                let name = first.word().unwrap_or("").to_ascii_uppercase();
                let line = first.line;
                out.push(Command {
                    name,
                    tokens: current[1..].to_vec(),
                    line,
                });
            }
            current.clear();
        } else {
            current.push(token);
        }
    }
    if let Some(first) = current.first() {
        out.push(Command {
            name: first.word().unwrap_or("").to_ascii_uppercase(),
            line: first.line,
            tokens: current[1..].to_vec(),
        });
    }
    out
}
