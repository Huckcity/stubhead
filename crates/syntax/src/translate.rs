//! `SAVE TRANSLATE` to comma- and tab-separated text.
//!
//! The file layout follows PSPP's `save-translate.c` and `csv-file-writer.c`
//! (the oracle is `save-translate.at`), and IBM's Command Syntax Reference where
//! it says more: `/KEEP` leaves the order alone, `/ENCODING` with `BOM`, and
//! `/FIELDNAMES VALUE=LABELS`. Nothing here changes the active dataset.

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, FormatKind, OutputItem, Result, Table, Variable,
};

use crate::Runtime;
use crate::commands::{Cur, parse_var_list, range_names};
use crate::encoding::TextEncoding;
use crate::files::{end_of_subcommand, fail, unknown_subcommand, unselected};
use crate::format::{civil_from_spss_seconds, format_hex, format_num_with_opts};
use crate::impls::encoding_name;

const NAME: &str = "SAVE TRANSLATE";

struct TextOptions {
    delimiter: Option<char>,
    qualifier: char,
    decimal: char,
    print_formats: bool,
    value_labels: bool,
    recode_missing: bool,
    /// `SET CCA` to `SET CCE`.
    currency: [String; 5],
}

/// A variable in the file: its position in the active dataset and the name it
/// is written under.
struct Column {
    source: usize,
    name: String,
}

impl Runtime<'_> {
    pub(crate) fn save_translate(&mut self, cmd: &Command, cur: &mut Cur) -> Result<()> {
        self.flush()?;
        let mut columns: Vec<Column> = self
            .data()
            .dict
            .vars
            .iter()
            .enumerate()
            .map(|(source, v)| Column {
                source,
                name: v.name.clone(),
            })
            .collect();
        let mut opts = TextOptions {
            delimiter: None,
            qualifier: '"',
            decimal: self.decimal,
            print_formats: false,
            value_labels: false,
            recode_missing: false,
            currency: self.custom_currency.clone(),
        };
        let mut path: Option<String> = None;
        let mut tab: Option<bool> = None;
        let mut replace = false;
        // `Some(true)` writes labels instead of names.
        let mut field_names: Option<bool> = None;
        let mut delete_unselected = false;
        let mut encoding = TextEncoding::Known(encoding_rs::UTF_8);
        let mut bom = None;
        let mut maps = Vec::new();

        cur.match_punct('/');
        loop {
            if cur.match_kw("OUTFILE") {
                if path.is_some() {
                    return fail(NAME, "Subcommand OUTFILE may only be specified once.");
                }
                path = Some(self.output_path(cur, NAME)?);
            } else if cur.match_kw("TYPE") {
                if tab.is_some() {
                    return fail(NAME, "Subcommand TYPE may only be specified once.");
                }
                tab = Some(file_type(cur)?);
            } else if cur.match_kw("REPLACE") {
                replace = true;
            } else if cur.match_kw("FIELDNAMES") {
                field_names = Some(false);
                cur.match_assign();
                if cur.match_kw("VALUE") {
                    cur.match_assign();
                    field_names = Some(choice(cur, "LABELS", "NAMES")?);
                }
            } else if cur.match_kw("MISSING") {
                cur.match_assign();
                opts.recode_missing = choice(cur, "RECODE", "IGNORE")?;
            } else if cur.match_kw("CELLS") {
                cur.match_assign();
                opts.value_labels = choice(cur, "LABELS", "VALUES")?;
            } else if cur.match_kw("TEXTOPTIONS") {
                cur.match_assign();
                text_options(cur, &mut opts)?;
            } else if cur.match_kw("ENCODING") {
                encoding = encoding_name(cur, NAME)?;
                if cur.match_id("BOM") {
                    cur.match_assign();
                    bom = Some(choice(cur, "YES", "NO")?);
                }
            } else if let Some(delete) = unselected(cur, NAME)? {
                delete_unselected = delete;
            } else if cur.match_kw("RENAME") {
                cur.match_assign();
                rename(self.data(), &mut columns, cur)?;
            } else if cur.match_kw("KEEP") {
                cur.match_assign();
                let listed = listed(self.data(), &columns, cur)?;
                retain(&mut columns, |i| listed.contains(&i));
            } else if cur.match_kw("DROP") {
                cur.match_assign();
                let listed = listed(self.data(), &columns, cur)?;
                if listed.len() == columns.len() {
                    return fail(NAME, "Cannot DROP all variables from dictionary.");
                }
                retain(&mut columns, |i| !listed.contains(&i));
            } else if cur.match_kw("MAP") {
                maps.push(self.map_table(&columns));
            } else if let Some(word) = ["VERSION", "EXCELOPTIONS", "APPEND"]
                .into_iter()
                .find(|w| cur.match_kw(w))
            {
                return fail(
                    NAME,
                    format!(
                        "{word} is not supported and no file was written. Expecting /TYPE=CSV or /TYPE=TAB."
                    ),
                );
            } else {
                return unknown_subcommand(
                    cur,
                    NAME,
                    "OUTFILE, TYPE, REPLACE, FIELDNAMES, CELLS, TEXTOPTIONS, ENCODING, MISSING, UNSELECTED, MAP, DROP, KEEP, or RENAME",
                );
            }
            end_of_subcommand(cur, NAME)?;
            if !cur.match_punct('/') {
                break;
            }
        }
        let Some(tab) = tab else {
            return fail(NAME, "Required subcommand TYPE was not specified.");
        };
        let Some(path) = path else {
            return fail(NAME, "Required subcommand OUTFILE was not specified.");
        };
        if tab && (opts.delimiter.is_some() || opts.qualifier != '"') {
            self.emit_diag(
                cmd.line,
                "warning",
                "SAVE TRANSLATE: DELIMITER and QUALIFIER only apply to TYPE=CSV and were ignored.",
            );
            opts.delimiter = None;
            opts.qualifier = '"';
        }
        let delimiter = match opts.delimiter {
            Some(c) => c,
            None if tab => '\t',
            None if opts.decimal == ',' => ';',
            None => ',',
        };
        if delimiter == opts.qualifier || [delimiter, opts.qualifier].contains(&opts.decimal) {
            return fail(
                NAME,
                "DELIMITER, QUALIFIER and DECIMAL must be three different characters.",
            );
        }

        let filter = self.data().dict.filter.filter(|_| delete_unselected);
        let keep = self.case_keep(filter);
        let (text, stars) = write_text(self.data(), &columns, field_names, &keep, &opts, delimiter);
        let (bytes, lost) = crate::encoding::encode(&text, encoding, bom);
        crate::fsio::write_bytes(self.session, &path, &bytes, replace)
            .map_err(|e| stubhead_core::Error::semantic(format!("{NAME}: {e}")))?;
        for table in maps {
            self.session.emit(OutputItem::Table(table));
        }
        if lost > 0 {
            self.emit_diag(
                cmd.line,
                "warning",
                &format!("{NAME}: {lost} character(s) don't exist in the chosen encoding and were written as ?. UTF8 holds them all."),
            );
        }
        if stars > 0 {
            self.emit_diag(
                cmd.line,
                "warning",
                &format!("{NAME}: {stars} value(s) are too wide for their print format and were written as asterisks. FORMAT=PLAIN writes them in full."),
            );
        }
        Ok(())
    }

    fn map_table(&self, columns: &[Column]) -> Table {
        let mut table = Table::new(
            "Variables in the File",
            vec!["Name in File".into(), "Variable".into()],
        );
        for c in columns {
            table.push_row(vec![
                Cell::Text(c.name.clone()),
                Cell::Text(self.data().dict.vars[c.source].name.clone()),
            ]);
        }
        table
    }
}

/// `CSV` (false) or `TAB` (true).
fn file_type(cur: &mut Cur) -> Result<bool> {
    cur.match_assign();
    if cur.match_id("CSV") {
        return Ok(false);
    }
    if cur.match_id("TAB") {
        return Ok(true);
    }
    match cur.peek_word().map(str::to_ascii_uppercase) {
        Some(w)
            if [
                "XLS", "SAS", "STATA", "ODBC", "PC", "DB2", "DB3", "DB4", "SYM", "SLK", "WKS",
                "WK1", "WK3",
            ]
            .contains(&w.as_str()) =>
        {
            fail(
                NAME,
                format!(
                    "/TYPE={w} is not supported yet and no file was written. /TYPE=CSV writes a file that Excel, R, Stata and SAS can open."
                ),
            )
        }
        _ => fail(NAME, "Syntax error expecting CSV or TAB."),
    }
}

/// True for the keyword `yes`, false for `no`.
fn choice(cur: &mut Cur, yes: &str, no: &str) -> Result<bool> {
    if cur.match_kw(yes) {
        Ok(true)
    } else if cur.match_kw(no) || cur.match_id(no) {
        Ok(false)
    } else {
        fail(NAME, format!("Syntax error expecting {no} or {yes}."))
    }
}

fn one_char(cur: &mut Cur, what: &str) -> Result<char> {
    cur.match_assign();
    let Some(s) = cur.string() else {
        return fail(NAME, "Syntax error expecting string.");
    };
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Ok(c),
        _ => fail(
            NAME,
            format!("The {what} string must contain exactly one character."),
        ),
    }
}

fn text_options(cur: &mut Cur, opts: &mut TextOptions) -> Result<()> {
    loop {
        if cur.match_kw("DELIMITER") {
            opts.delimiter = Some(one_char(cur, "DELIMITER")?);
        } else if cur.match_kw("QUALIFIER") {
            opts.qualifier = one_char(cur, "QUALIFIER")?;
        } else if cur.match_kw("DECIMAL") {
            cur.match_assign();
            opts.decimal = if choice(cur, "COMMA", "DOT")? {
                ','
            } else {
                '.'
            };
        } else if cur.match_kw("FORMAT") {
            cur.match_assign();
            opts.print_formats = choice(cur, "VARIABLE", "PLAIN")?;
        } else {
            return Ok(());
        }
    }
}

/// The columns as a dictionary, so that variable lists see the new names.
fn renamed(data: &Dataset, columns: &[Column]) -> Dataset {
    let mut shape = Dataset::default();
    for c in columns {
        let mut var = data.dict.vars[c.source].clone();
        var.name.clone_from(&c.name);
        shape.dict.vars.push(var);
    }
    shape
}

fn listed(data: &Dataset, columns: &[Column], cur: &mut Cur) -> Result<Vec<usize>> {
    let listed = parse_var_list(&renamed(data, columns), cur, false)
        .map_err(|e| stubhead_core::Error::semantic(format!("{NAME}: {e}")))?;
    if listed.is_empty() {
        return fail(NAME, "Syntax error expecting variable name.");
    }
    Ok(listed)
}

fn retain(columns: &mut Vec<Column>, keep: impl Fn(usize) -> bool) {
    let mut at = 0..;
    columns.retain(|_| at.next().is_some_and(&keep));
}

/// `old=new`, `a TO c=x TO z` and `(a b=x y)`, any number of them. New names in
/// quotes can hold spaces and commas. All changes happen at once, so two
/// variables can swap names.
fn rename(data: &Dataset, columns: &mut [Column], cur: &mut Cur) -> Result<()> {
    let shape = renamed(data, columns);
    let mut any = false;
    while !cur.at_end() && !cur.peek_punct('/') {
        if cur.match_punct(',') {
            continue;
        }
        let paren = cur.match_punct('(');
        let old = if paren {
            parse_var_list(&shape, cur, false)
                .map_err(|e| stubhead_core::Error::semantic(format!("{NAME}: {e}")))?
        } else {
            one_or_range(&shape, cur)?
        };
        if old.is_empty() {
            return fail(NAME, "Syntax error expecting variable name.");
        }
        if !cur.match_assign() {
            return fail(NAME, "Syntax error expecting `='.");
        }
        let mut new: Vec<String> = Vec::new();
        loop {
            if cur.match_punct(',') {
                continue;
            }
            if let Some(s) = cur.string() {
                new.push(s.to_string());
            } else if let Some(first) = cur.word() {
                if cur.match_id("TO") {
                    let Some(last) = cur.word() else {
                        return fail(NAME, "Syntax error expecting variable name.");
                    };
                    new.extend(range_names(first, last));
                } else {
                    new.push(first.to_string());
                }
            } else {
                break;
            }
            if !paren {
                break;
            }
        }
        if new.is_empty() {
            return fail(NAME, "Syntax error expecting variable name.");
        }
        if paren && !cur.match_punct(')') {
            return fail(NAME, "Syntax error expecting `)'.");
        }
        if old.len() != new.len() {
            return fail(
                NAME,
                format!(
                    "Old and new variable counts do not match: {} old, {} new.",
                    old.len(),
                    new.len()
                ),
            );
        }
        for (i, name) in old.into_iter().zip(new) {
            if name.trim().is_empty() || name.len() > 64 {
                return fail(
                    NAME,
                    format!("A new name must have 1 to 64 bytes: `{name}'."),
                );
            }
            columns[i].name = name;
        }
        any = true;
    }
    if !any {
        return fail(NAME, "Syntax error expecting variable name.");
    }
    let mut seen = std::collections::HashSet::new();
    match columns.iter().find(|c| !seen.insert(c.name.to_lowercase())) {
        Some(c) => fail(
            NAME,
            format!("Requested renaming duplicates variable name {}.", c.name),
        ),
        None => Ok(()),
    }
}

/// `v` or `v1 TO v5`.
fn one_or_range(shape: &Dataset, cur: &mut Cur) -> Result<Vec<usize>> {
    let find = |cur: &mut Cur| match cur.word() {
        None => fail(NAME, "Syntax error expecting variable name."),
        Some(w) => match shape.dict.by_name(w) {
            Some(i) => Ok(i),
            None => fail(NAME, format!("{w} is not a variable name.")),
        },
    };
    let first = find(cur)?;
    if !cur.match_id("TO") {
        return Ok(vec![first]);
    }
    let last = find(cur)?;
    Ok((first.min(last)..=first.max(last)).collect())
}

/// The file, and how many values became asterisks.
fn write_text(
    data: &Dataset,
    columns: &[Column],
    field_names: Option<bool>,
    keep: &[bool],
    opts: &TextOptions,
    delimiter: char,
) -> (String, usize) {
    let mut out = String::new();
    let mut stars = 0;
    let put = |out: &mut String, i: usize, field: &str| {
        if i > 0 {
            out.push(delimiter);
        }
        if field.contains([opts.qualifier, delimiter, '\n', '\r']) {
            out.push(opts.qualifier);
            for c in field.replace("\r\n", "\n").chars() {
                if c == opts.qualifier {
                    out.push(c);
                }
                out.push(c);
            }
            out.push(opts.qualifier);
        } else {
            out.push_str(field);
        }
    };
    if let Some(labels) = field_names {
        for (i, c) in columns.iter().enumerate() {
            let label = data.dict.vars[c.source].label.trim();
            let use_label = labels && !label.is_empty();
            put(&mut out, i, if use_label { label } else { &c.name });
        }
        out.push('\n');
    }
    for case in (0..data.n_cases()).filter(|&c| keep.get(c).copied().unwrap_or(true)) {
        for (i, c) in columns.iter().enumerate() {
            let var = &data.dict.vars[c.source];
            let field = match data.columns.get(c.source).map(|c| &c.values) {
                Some(ColumnValues::Num(v)) => {
                    let x = v.get(case).copied().unwrap_or(f64::NAN);
                    number(var, x, opts, &mut stars)
                }
                Some(ColumnValues::Str(v)) => {
                    let s = v.get(case).and_then(|s| s.as_deref()).unwrap_or("");
                    string(var, s, opts)
                }
                None => String::new(),
            };
            put(&mut out, i, &field);
        }
        out.push('\n');
    }
    (out, stars)
}

fn string(var: &Variable, value: &str, opts: &TextOptions) -> String {
    let value = value.trim_end_matches(' ');
    if opts.recode_missing && var.missing.is_missing_str(value) {
        return String::new();
    }
    let labels = var.value_labels.as_ref().filter(|_| opts.value_labels);
    if let Some(label) = labels.and_then(|l| l.get_str(value)) {
        return label.to_string();
    }
    if var.print_format.kind == FormatKind::AHex {
        return format_hex(value, var.print_format.width as usize);
    }
    value.to_string()
}

fn number(var: &Variable, x: f64, opts: &TextOptions, stars: &mut usize) -> String {
    const MISSING: &str = " ";
    if x.is_nan() || (opts.recode_missing && var.missing.is_missing_num(x)) {
        return MISSING.to_string();
    }
    let labels = var.value_labels.as_ref().filter(|_| opts.value_labels);
    if let Some(label) = labels.and_then(|l| l.get_num(x)) {
        return label.to_string();
    }
    let kind = var.print_format.kind;
    if opts.print_formats {
        let currency = match kind {
            FormatKind::Cca => Some(0),
            FormatKind::Ccb => Some(1),
            FormatKind::Ccc => Some(2),
            FormatKind::Ccd => Some(3),
            FormatKind::Cce => Some(4),
            _ => None,
        };
        let currency = currency.map(|i: usize| opts.currency[i].as_str());
        let text = format_num_with_opts(var.print_format, x, false, false, currency)
            .trim()
            .to_string();
        *stars += usize::from(!text.is_empty() && text.bytes().all(|b| b == b'*'));
        // COMMA, DOLLAR, DOT and the currencies fix their own decimal mark.
        let plain = matches!(
            kind,
            FormatKind::F | FormatKind::E | FormatKind::Z | FormatKind::N
        );
        return if plain && opts.decimal == ',' {
            text.replace('.', ",")
        } else {
            text
        };
    }
    match kind {
        FormatKind::Date
        | FormatKind::Adate
        | FormatKind::Edate
        | FormatKind::SDate
        | FormatKind::JDate
        | FormatKind::QYr
        | FormatKind::MoYr
        | FormatKind::WkYr => {
            if x < 0.0 {
                return MISSING.to_string();
            }
            let (y, m, d) = civil_from_spss_seconds(x);
            format!("{m:02}/{d:02}/{y:04}")
        }
        FormatKind::DateTime | FormatKind::YmdHms => {
            if x < 0.0 {
                return MISSING.to_string();
            }
            let (y, m, d) = civil_from_spss_seconds(x);
            let time = clock(x, (x / 86_400.0).floor() * 24.0, opts.decimal);
            format!("{m:02}/{d:02}/{y:04} {time}")
        }
        FormatKind::Time | FormatKind::DTime | FormatKind::MTime => {
            let sign = if x < 0.0 { "-" } else { "" };
            format!("{sign}{}", clock(x.abs(), 0.0, opts.decimal))
        }
        _ => plain(x, opts.decimal),
    }
}

/// `hh:mm:ss`, less `hours_off` whole hours, and the fraction of a second if
/// there is one. PSPP leaves the fraction out.
fn clock(seconds: f64, hours_off: f64, decimal: char) -> String {
    let whole = seconds.floor();
    let hours = (whole / 3600.0).floor();
    let rest = (whole - hours * 3600.0) as u32;
    let text = format!("{:02}:{:02}:{:02}", hours - hours_off, rest / 60, rest % 60);
    match seconds.to_string().split_once('.') {
        Some((_, fraction)) => format!("{text}{decimal}{fraction}"),
        None => text,
    }
}

/// The shortest decimal that reads back as the same number.
fn plain(x: f64, decimal: char) -> String {
    if x == 0.0 {
        return "0".to_string();
    }
    let text = if (1e-10..1e16).contains(&x.abs()) {
        x.to_string()
    } else {
        format!("{x:E}")
    };
    if decimal == '.' {
        text
    } else {
        text.replace('.', &decimal.to_string())
    }
}
