use std::fmt;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("file format error at {offset}: {message}")]
    Format { offset: u64, message: String },
    #[error("syntax error at line {line}, column {column}: {message}")]
    Syntax {
        line: u32,
        column: u32,
        message: String,
    },
    #[error("semantic error: {0}")]
    Semantic(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn format(offset: u64, message: impl Into<String>) -> Self {
        Error::Format {
            offset,
            message: message.into(),
        }
    }
    pub fn syntax(line: u32, column: u32, message: impl Into<String>) -> Self {
        Error::Syntax {
            line,
            column,
            message: message.into(),
        }
    }
    pub fn semantic(message: impl Into<String>) -> Self {
        Error::Semantic(message.into())
    }
    pub fn other(message: impl Into<String>) -> Self {
        Error::Other(message.into())
    }
}

impl From<std::io::Error> for Error {
    fn from(source: std::io::Error) -> Self {
        Error::Io {
            context: "io".into(),
            source,
        }
    }
}

/// A display wrapper used by writers to avoid repeating context strings.
pub struct Context<'a, T>(pub &'a str, pub T);

impl<T: fmt::Display> fmt::Display for Context<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.0, self.1)
    }
}
