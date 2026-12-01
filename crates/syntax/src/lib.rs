//! SPSS syntax engine: tokenizer, parser and command execution.
//!
//! Contract with the rest of the platform:
//! * `run` executes a whole source string against a `core::Session`.
//! * Transformations mutate `session.active_mut()`.
//! * Statistical procedures are delegated to `stubhead_stats::dispatch`.

use stubhead_core::{
    Command, Dataset, Error, Format, OutputItem, Result, Session, Table, Token, TokenKind, VarType,
    Variable,
};

pub mod tokenizer;

use tokenizer::tokenize;

/// Execute SPSS source. Output accumulates in `session.output`.
pub fn run(session: &mut Session, source: &str) -> Result<()> {
    let tokens = tokenize(source)?;
    let commands = stubhead_core::syntax::split_commands(tokens);
    for command in &commands {
        execute(session, command)?;
    }
    Ok(())
}

fn execute(session: &mut Session, command: &Command) -> Result<()> {
    match command.name.as_str() {
        "GET" => get_file(session, command),
        "DATA" => data_list(session, command),
        "LIST" => list(session, command),
        "EXECUTE" => Ok(()),
        "DATASET" => dataset_command(session, command),
        "TITLE" | "SUBTITLE" | "COMMENT" | "ECHO" | "SET" | "SHOW" | "PRESERVE" | "RESTORE" => {
            Ok(())
        }
        name => {
            if stubhead_stats::dispatch(session, command)? {
                Ok(())
            } else {
                Err(Error::syntax(
                    command.line,
                    1,
                    format!("unsupported command {name}"),
                ))
            }
        }
    }
}

fn get_file(session: &mut Session, command: &Command) -> Result<()> {
    let mut file: Option<String> = None;
    let mut idx = 0;
    while idx < command.tokens.len() {
        let token = &command.tokens[idx];
        if token.is_word("FILE") {
            if let Some(Token {
                kind: TokenKind::Punct('='),
                ..
            }) = command.tokens.get(idx + 1)
            {
                if let Some(Token {
                    kind: TokenKind::Str(s),
                    ..
                }) = command.tokens.get(idx + 2)
                {
                    file = Some(s.clone());
                    idx += 3;
                    continue;
                }
            }
        }
        idx += 1;
    }
    let file = file.ok_or_else(|| {
        Error::syntax(command.line, 1, "GET FILE requires FILE='path'".to_string())
    })?;
    let dataset = stubhead_sav::read_path(&file)?;
    session.add_dataset("$DATASET1", dataset);
    Ok(())
}

fn dataset_command(session: &mut Session, command: &Command) -> Result<()> {
    let word = command
        .tokens
        .first()
        .and_then(|t| t.word())
        .map(|w| w.to_ascii_uppercase());
    match word.as_deref() {
        Some("NAME") => {
            if let Some(Token {
                kind: TokenKind::Str(name),
                ..
            }) = command.tokens.get(1)
            {
                session.datasets[session.active].0 = name.to_ascii_uppercase();
            }
            Ok(())
        }
        Some("ACTIVATE") => {
            if let Some(Token {
                kind: TokenKind::Str(name),
                ..
            }) = command.tokens.get(1)
            {
                session.select_dataset(name)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn data_list(session: &mut Session, command: &Command) -> Result<()> {
    // DATA LIST LIST /name [format] name [format] ...
    let mut vars: Vec<(String, Format)> = Vec::new();
    let mut idx = 0;
    // Skip LIST/FREE/TABLE keyword.
    while idx < command.tokens.len() && !matches!(command.tokens[idx].kind, TokenKind::Punct('/')) {
        idx += 1;
    }
    idx += 1;
    while idx < command.tokens.len() {
        match &command.tokens[idx].kind {
            TokenKind::Word(name) => {
                let mut format = if name.len() <= 8 {
                    Format::f8_2()
                } else {
                    Format::f8_2()
                };
                if let Some(Token {
                    kind: TokenKind::Punct('('),
                    ..
                }) = command.tokens.get(idx + 1)
                {
                    if let Some(Token {
                        kind: TokenKind::Word(spec),
                        ..
                    }) = command.tokens.get(idx + 2)
                    {
                        format = parse_format_spec(spec)?;
                        idx += 3; // spec + ')'
                    }
                }
                let var_type = if format.is_string() {
                    VarType::String(format.width as u32)
                } else {
                    VarType::Numeric
                };
                let mut var = Variable::new(name.clone(), var_type);
                var.print_format = format;
                var.write_format = format;
                vars.push((name.clone(), format));
                idx += 1;
                let _ = &mut var;
            }
            _ => idx += 1,
        }
    }
    if vars.is_empty() {
        return Err(Error::syntax(command.line, 1, "DATA LIST has no variables".to_string()));
    }

    // Data block, if present.
    let rows: Vec<String> = command
        .tokens
        .iter()
        .find_map(|t| match &t.kind {
            TokenKind::Data(lines) => Some(lines.clone()),
            _ => None,
        })
        .unwrap_or_default();

    let mut dict = stubhead_core::Dictionary {
        vars: vars
            .iter()
            .map(|(name, format)| {
                let mut v = Variable::new(
                    name.clone(),
                    if format.is_string() {
                        VarType::String(format.width as u32)
                    } else {
                        VarType::Numeric
                    },
                );
                v.print_format = *format;
                v.write_format = *format;
                v
            })
            .collect(),
        ..Default::default()
    };

    let mut columns: Vec<stubhead_core::Column> = dict
        .vars
        .iter()
        .map(|v| stubhead_core::Column {
            values: match v.var_type {
                VarType::Numeric => stubhead_core::ColumnValues::Num(Vec::new()),
                VarType::String(_) => stubhead_core::ColumnValues::Str(Vec::new()),
            },
        })
        .collect();

    for line in &rows {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < vars.len() {
            continue;
        }
        for (k, (_, format)) in vars.iter().enumerate() {
            match &mut columns[k].values {
                stubhead_core::ColumnValues::Num(vec) => {
                    let value = fields[k].parse::<f64>().map_err(|_| {
                        Error::syntax(command.line, 1, format!("bad numeric value {:?}", fields[k]))
                    })?;
                    vec.push(value);
                }
                stubhead_core::ColumnValues::Str(vec) => {
                    vec.push(Some(fields[k].to_string()));
                }
            }
            let _ = format;
        }
        dict.n_cases += 1;
    }

    session.add_dataset(
        "$DATASET1",
        Dataset {
            dict,
            columns,
            deleted: Vec::new(),
        },
    );
    Ok(())
}

fn list(session: &mut Session, command: &Command) -> Result<()> {
    let data = session.active();
    let indices: Vec<usize> = if command.tokens.is_empty() {
        (0..data.dict.vars.len()).collect()
    } else {
        command
            .tokens
            .iter()
            .filter_map(|t| t.word())
            .filter_map(|w| data.dict.by_name(w))
            .collect()
    };
    let mut table = Table::new(
        "Data List",
        indices
            .iter()
            .map(|&i| data.dict.vars[i].name.clone())
            .collect(),
    );
    for case in 0..data.n_cases() {
        let mut row = Vec::new();
        for &idx in &indices {
            match &data.columns[idx].values {
                stubhead_core::ColumnValues::Num(values) => {
                    let v = values[case];
                    if v.is_nan() {
                        row.push(stubhead_core::Cell::Text(".".into()));
                    } else {
                        row.push(stubhead_core::Cell::Text(
                            data.dict.vars[idx]
                                .print_format
                                .format_num(v)
                                .unwrap_or_else(|_| format!("{v}")),
                        ));
                    }
                }
                stubhead_core::ColumnValues::Str(values) => {
                    row.push(stubhead_core::Cell::Text(
                        values[case].clone().unwrap_or_default(),
                    ));
                }
            }
        }
        table.push_row(row);
    }
    session.emit(OutputItem::Table(table));
    Ok(())
}

fn parse_format_spec(spec: &str) -> Result<Format> {
    let upper = spec.to_ascii_uppercase();
    let (name, rest) = upper
        .split_at(upper.find(|c: char| c.is_ascii_digit()).unwrap_or(upper.len()));
    let (width, decimals) = match rest.split_once('.') {
        Some((w, d)) => (w.parse::<u8>().unwrap_or(8), d.parse::<u8>().unwrap_or(0)),
        None => (rest.parse::<u8>().unwrap_or(8), 0),
    };
    let kind = match name {
        "A" => stubhead_core::FormatKind::A,
        "F" => stubhead_core::FormatKind::F,
        "COMMA" => stubhead_core::FormatKind::Comma,
        "DOLLAR" => stubhead_core::FormatKind::Dollar,
        "PCT" => stubhead_core::FormatKind::Pct,
        "E" => stubhead_core::FormatKind::E,
        "N" => stubhead_core::FormatKind::N,
        "Z" => stubhead_core::FormatKind::Z,
        "DATE" => stubhead_core::FormatKind::Date,
        "TIME" => stubhead_core::FormatKind::Time,
        "DATETIME" => stubhead_core::FormatKind::DateTime,
        _ => stubhead_core::FormatKind::F,
    };
    Ok(Format::new(kind, width, decimals))
}
