//! `stubhead` command line: inspect and convert SPSS system files.

use std::path::PathBuf;
use std::process::ExitCode;

use stubhead_core::{ColumnValues, Dataset, FileAccess, Value};
use stubhead_licence::{Licence, LicenceError};
use stubhead_sav::read_path;

/// The 500-case demo survey (`site/demo/demo.sav`), free to run syntax on.
const DEMO_SAV: &[u8] = include_bytes!("../../../site/demo/demo.sav");

/// What a key unlocks, said the same way on every refusal.
const FREE_TIER: &str = "Free without a key: savdump, vars, spv, and syntax on inline DATA LIST data or the built-in demo (run --demo)";

/// True in release binaries built with `--features licence-gate`.
const LICENCE_GATED: bool = cfg!(feature = "licence-gate");

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("savdump") if args.len() == 2 => savdump(&args[1]),
        Some("vars") if args.len() == 2 => vars(&args[1]),
        Some("run") if args.len() >= 2 => run_sps(&args[1..]),
        Some("spv") if args.len() == 2 => spv_dump(&args[1]),
        Some("tokens") if args.len() == 2 => tokens_dump(&args[1]),
        Some("licence") => licence_command(&args[1..]),
        Some("version") | Some("--version") => {
            println!("stubhead {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("help") | Some("--help") | None => {
            println!(
                "stubhead {}\n\nUSAGE:\n  stubhead savdump <file.sav>   JSON dump of dictionary and data\n  stubhead vars <file.sav>      variable dictionary\n  stubhead run <file.sps> [--demo|--data file.sav] [--csv|--html|--xlsx out.xlsx|--spv out.spv|--pdf out.pdf]\n                                run syntax; --demo starts on the built-in 500-case survey\n  stubhead spv <file.spv>       render an output file as CSV\n  stubhead licence status       show the active licence\n  stubhead licence activate <k> install a licence key\n  stubhead licence verify <k>   check a key without installing\n{}",
                env!("CARGO_PKG_VERSION"),
                if LICENCE_GATED {
                    format!(
                        "\nSyntax that reads or writes files (GET, DATA LIST FILE=, MATCH FILES, EXPORT, ...) and --data need a\nStubhead licence: {}. {FREE_TIER}.\n",
                        stubhead_licence::BUY_URL
                    )
                } else {
                    String::new()
                }
            );
            Ok(())
        }
        _ => {
            eprintln!("unknown command; try --help");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("stubhead: {e}");
            ExitCode::FAILURE
        }
    }
}

fn savdump(path: &str) -> anyhow::Result<()> {
    let ds = read_path(PathBuf::from(path))?;
    let json = dataset_json(&ds);
    println!("{}", serde_json::to_string(&json)?);
    Ok(())
}

fn vars(path: &str) -> anyhow::Result<()> {
    let ds = read_path(PathBuf::from(path))?;
    println!("{:<16} {:<8} {:<10} Label", "Name", "Type", "Format");
    for v in &ds.dict.vars {
        let ty = match v.var_type {
            stubhead_core::VarType::Numeric => "numeric".to_string(),
            stubhead_core::VarType::String(w) => format!("string({w})"),
        };
        println!(
            "{:<16} {:<8} {:<10} {}",
            v.name,
            ty,
            v.print_format.to_spec_string(),
            v.label
        );
    }
    println!("\n{} cases", ds.n_cases());
    Ok(())
}

fn tokens_dump(path: &str) -> anyhow::Result<()> {
    let source = std::fs::read_to_string(path)?;
    let tokens = stubhead_syntax::tokenizer::tokenize(&source)?;
    for t in tokens {
        println!("{:?}", t);
    }
    Ok(())
}

fn licence_command(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        Some("status") | None => match stubhead_licence::current() {
            None => println!(
                "No licence installed. {FREE_TIER}. Buy at {}",
                stubhead_licence::BUY_URL
            ),
            Some(Ok(l)) => println!(
                "{} licence for {} ({} seat{}), expires {}",
                l.tier.as_str().to_uppercase(),
                l.email,
                l.seats,
                if l.seats == 1 { "" } else { "s" },
                l.expiry_date()
            ),
            Some(Err(e)) => println!("Licence problem: {e}"),
        },
        Some("activate") => {
            let key = args
                .get(1)
                .ok_or_else(|| anyhow::anyhow!("activate needs a key"))?;
            let l = stubhead_licence::activate(key)?;
            println!(
                "Activated {} licence, expires {}",
                l.tier.as_str(),
                l.expiry_date()
            );
        }
        Some("verify") => {
            let key = args
                .get(1)
                .ok_or_else(|| anyhow::anyhow!("verify needs a key"))?;
            let l = stubhead_licence::verify(key)?;
            println!(
                "Valid {} licence for {}, expires {}",
                l.tier.as_str(),
                l.email,
                l.expiry_date()
            );
        }
        Some(other) => anyhow::bail!("unknown licence command {other}"),
    }
    Ok(())
}

fn run_sps(args: &[String]) -> anyhow::Result<()> {
    let path = &args[0];
    let mut source = std::fs::read_to_string(path)?;
    let mut format = "csv".to_string();
    let mut out_path: Option<String> = None;
    let mut data: Option<String> = None;
    let mut demo = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--csv" => format = "csv".into(),
            "--html" => format = "html".into(),
            "--xlsx" => format = "xlsx".into(),
            "--spv" => format = "spv".into(),
            "--pdf" => format = "pdf".into(),
            "--demo" => demo = true,
            "--data" => {
                data = Some(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow::anyhow!("--data needs a path"))?
                        .clone(),
                );
                i += 1;
            }
            other
                if (format == "xlsx" || format == "spv" || format == "pdf")
                    && out_path.is_none() =>
            {
                out_path = Some(other.to_string());
            }
            other => anyhow::bail!("unknown run option {other}"),
        }
        i += 1;
    }
    if demo && data.is_some() {
        anyhow::bail!("use either --demo or --data, not both");
    }
    let mut file_access = syntax_file_access(LICENCE_GATED, stubhead_licence::current());
    if let Some(dataset) = &data {
        if let FileAccess::Denied { reason, .. } = &file_access {
            anyhow::bail!("--data {dataset}: {reason}");
        }
        // Hosted mode: the caller supplies the only dataset and the syntax may
        // not reach the filesystem or a shell. The verb scan gives a clear
        // message for the common cases; the engine's FileAccess policy is the
        // boundary, and it refuses every file except the dataset itself.
        if let Some(verb) = forbidden_verb(&source) {
            anyhow::bail!("{verb} is not available when a dataset is supplied with --data");
        }
        let absolute = std::fs::canonicalize(dataset)
            .map_err(|e| anyhow::anyhow!("dataset {}: {e}", dataset))?;
        let escaped = absolute.display().to_string().replace('\'', "''");
        source = format!("GET FILE='{escaped}'.\n{source}");
        file_access = FileAccess::Denied {
            reason: "syntax cannot open files when a dataset is supplied with --data".into(),
            readable: vec![absolute],
        };
    }
    let start = if demo {
        stubhead_sav::read_bytes(DEMO_SAV)?
    } else {
        Dataset::default()
    };
    let mut session = stubhead_core::Session::new(start);
    session.file_access = file_access;
    stubhead_syntax::run(&mut session, &source)?;
    let doc: stubhead_output::Document = session.output.clone().into();
    match format.as_str() {
        "csv" => print!("{}", stubhead_output::items_to_csv(&session.output)),
        "html" => print!("{}", stubhead_output::document_to_html(&doc)),
        "xlsx" => {
            let out = out_path.ok_or_else(|| anyhow::anyhow!("--xlsx needs a path"))?;
            stubhead_output::write_xlsx_file(out, &doc)?;
        }
        "spv" => {
            let out = out_path.ok_or_else(|| anyhow::anyhow!("--spv needs a path"))?;
            stubhead_output::write_spv_file(out, &doc)?;
        }
        "pdf" => {
            let out = out_path.ok_or_else(|| anyhow::anyhow!("--pdf needs a path"))?;
            stubhead_output::write_pdf_file(out, &doc)?;
        }
        _ => unreachable!(),
    }
    for line in &session.log {
        eprintln!("{line}");
    }
    Ok(())
}

/// File access for `run`, from the build and the installed licence.
///
/// Ungated builds allow everything. Gated (release) builds allow syntax to open
/// files only with a valid key; `$STUBHEAD_DEV` is deliberately not honoured.
fn syntax_file_access(gated: bool, licence: Option<Result<Licence, LicenceError>>) -> FileAccess {
    if !gated {
        return FileAccess::Allowed;
    }
    let buy = stubhead_licence::BUY_URL;
    match licence {
        Some(Ok(_)) => FileAccess::Allowed,
        Some(Err(e)) => FileAccess::denied(format!(
            "syntax that reads or writes files needs a valid Stubhead licence, and the installed key is not valid ({e}). {FREE_TIER}. Renew or buy at {buy}, then run `stubhead licence activate <key>`."
        )),
        None => FileAccess::denied(format!(
            "syntax that reads or writes files needs a Stubhead licence. {FREE_TIER}. Buy at {buy}, then run `stubhead licence activate <key>`."
        )),
    }
}

/// The command that a hosted (`--data`) run refuses up front, with a message
/// that names it.
///
/// Only a command's own verb counts, as the engine splits the script, so
/// `SPLIT FILE`, `FILE LABEL`, a label reading 'file a claim' or a variable
/// called `save` are ordinary syntax. This is wording, not the boundary: the
/// engine refuses HOST and INCLUDE/INSERT in every build, and the FileAccess
/// policy refuses every file except the dataset, including commands that a
/// macro or DO REPEAT builds at run time.
fn forbidden_verb(source: &str) -> Option<&'static str> {
    // A script that does not lex fails in the engine with the lexer's message.
    let lexed = stubhead_syntax::tokenizer::lex(source).ok()?;
    stubhead_syntax::split_commands(lexed.tokens)
        .iter()
        .find_map(|cmd| {
            let next_is = |word: &str| cmd.tokens.first().is_some_and(|t| t.is_word(word));
            match cmd.name.as_str() {
                "HOST" => Some("HOST"),
                "INCLUDE" => Some("INCLUDE"),
                "INSERT" => Some("INSERT"),
                "FILE" if next_is("HANDLE") => Some("FILE HANDLE"),
                "GET" => Some("GET"),
                "IMPORT" => Some("IMPORT"),
                "SAVE" => Some("SAVE"),
                "XSAVE" => Some("XSAVE"),
                "EXPORT" => Some("EXPORT"),
                "XEXPORT" => Some("XEXPORT"),
                "MSAVE" => Some("MSAVE"),
                "SYSFILE" => Some("SYSFILE INFO"),
                "ERASE" => Some("ERASE"),
                _ => None,
            }
        })
}

fn spv_dump(path: &str) -> anyhow::Result<()> {
    let doc = stubhead_output::read_spv_file(path)?;
    let items: Vec<stubhead_core::OutputItem> = doc
        .items
        .iter()
        .filter_map(|item| match item {
            stubhead_output::DocItem::Table(t) => Some(stubhead_core::OutputItem::Table(t.clone())),
            stubhead_output::DocItem::Text(s) => Some(stubhead_core::OutputItem::Text(s.clone())),
            _ => None,
        })
        .collect();
    print!("{}", stubhead_output::items_to_csv(&items));
    Ok(())
}

fn dataset_json(ds: &Dataset) -> serde_json::Value {
    use serde_json::{Map, Value as J, json};
    let mut variables = Vec::new();
    for (idx, v) in ds.dict.vars.iter().enumerate() {
        let mut obj = Map::new();
        obj.insert("index".into(), json!(idx));
        obj.insert("name".into(), json!(v.name));
        match v.var_type {
            stubhead_core::VarType::Numeric => {
                obj.insert("type".into(), json!("numeric"));
            }
            stubhead_core::VarType::String(w) => {
                obj.insert("type".into(), json!("string"));
                obj.insert("width".into(), json!(w));
            }
        }
        obj.insert("label".into(), json!(v.label));
        obj.insert("format".into(), json!(v.print_format.to_spec_string()));
        obj.insert(
            "write_format".into(),
            json!(v.write_format.to_spec_string()),
        );
        obj.insert(
            "missing".into(),
            match &v.missing {
                stubhead_core::MissingRules::None => J::Null,
                stubhead_core::MissingRules::One(a) => json!([a]),
                stubhead_core::MissingRules::Discrete(values) => json!(values),
                stubhead_core::MissingRules::Range(a, b) => json!({"range": [a, b]}),
                stubhead_core::MissingRules::RangePlus { lo, hi, discrete } => {
                    json!({"range": [lo, hi], "discrete": discrete})
                }
                stubhead_core::MissingRules::Strings(list) => json!({"strings": list}),
            },
        );
        obj.insert(
            "value_labels".into(),
            match &v.value_labels {
                None => J::Null,
                Some(vl) => json!(
                    vl.labels
                        .iter()
                        .map(|(val, label)| match val {
                            Value::Num(n) => json!({"value": n, "label": label}),
                            Value::Str(s) => json!({"value": s, "label": label}),
                        })
                        .collect::<Vec<_>>()
                ),
            },
        );
        obj.insert(
            "measure".into(),
            json!(format!("{:?}", v.measure).to_lowercase()),
        );
        obj.insert("display_width".into(), json!(v.display_width));
        variables.push(J::Object(obj));
    }

    let mut data = Map::new();
    for (idx, v) in ds.dict.vars.iter().enumerate() {
        let column = match &ds.columns[idx].values {
            ColumnValues::Num(values) => J::Array(
                values
                    .iter()
                    .map(|x| if x.is_nan() { J::Null } else { json!(x) })
                    .collect(),
            ),
            ColumnValues::Str(values) => J::Array(
                values
                    .iter()
                    .map(|x| match x {
                        Some(s) => J::String(s.clone()),
                        None => J::Null,
                    })
                    .collect(),
            ),
        };
        data.insert(v.name.clone(), column);
    }

    json!({
        "encoding": ds.dict.encoding,
        "file_label": ds.dict.file_label,
        "weight": ds.dict.weight.map(|i| ds.dict.vars[i].name.clone()),
        "documents": ds.dict.documents,
        "n_cases": ds.n_cases(),
        "variables": variables,
        "data": data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use stubhead_licence::Tier;

    fn licence() -> Licence {
        Licence {
            v: 1,
            product: "stubhead".into(),
            tier: Tier::Pro,
            email: "a@example.com".into(),
            seats: 1,
            iat: 0,
            exp: 0,
            order: String::new(),
        }
    }

    #[test]
    fn ungated_builds_allow_files_without_a_key() {
        assert!(syntax_file_access(false, None).is_allowed());
        assert!(syntax_file_access(false, Some(Err(LicenceError::Signature))).is_allowed());
    }

    #[test]
    fn gated_builds_need_a_valid_key() {
        assert!(syntax_file_access(true, Some(Ok(licence()))).is_allowed());
        let FileAccess::Denied { reason, readable } = syntax_file_access(true, None) else {
            panic!("no key must deny");
        };
        assert!(readable.is_empty());
        assert!(reason.contains("needs a Stubhead licence") && reason.contains("--demo"));
        let FileAccess::Denied { reason, .. } =
            syntax_file_access(true, Some(Err(LicenceError::Expired("2026-01-01".into()))))
        else {
            panic!("expired key must deny");
        };
        assert!(
            reason.contains("not valid (licence expired on 2026-01-01)"),
            "{reason}"
        );
    }
}
