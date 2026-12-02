//! Command-line driver used by the output judge and for manual inspection.
//!
//! Usage:
//!   spvcli write-spv  <spec.json> <out.spv>
//!   spvcli read-spv   <in.spv>    <out.json>
//!   spvcli write-xlsx <spec.json> <out.xlsx>
//!   spvcli write-html <spec.json> <out.html>
//!
//! The JSON spec is the exchange shape: headings, text, tables (with numeric
//! cells carrying their display decimals), footnotes and page breaks.

use std::io::Write as _;
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use stubhead_core::{Cell, Table};
use stubhead_output::{DocItem, Document, Heading};

#[derive(Serialize, Deserialize)]
struct Spec {
    #[serde(default)]
    items: Vec<SpecItem>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum SpecItem {
    Heading {
        label: String,
        #[serde(default)]
        command: Option<String>,
        #[serde(default = "default_level")]
        level: u8,
    },
    Text {
        text: String,
    },
    Table {
        title: String,
        #[serde(default)]
        columns: Vec<String>,
        #[serde(default)]
        rows: Vec<Vec<Option<SpecCell>>>,
        #[serde(default)]
        footnotes: Vec<String>,
    },
    #[serde(alias = "pagebreak")]
    PageBreak,
}

fn default_level() -> u8 {
    1
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SpecCell {
    Num {
        num: f64,
        #[serde(default)]
        decimals: u8,
    },
    Text {
        text: String,
    },
}

impl From<Spec> for Document {
    fn from(spec: Spec) -> Self {
        let mut doc = Document::new();
        for item in spec.items {
            doc.push(match item {
                SpecItem::Heading {
                    label,
                    command,
                    level,
                } => DocItem::Heading(Heading {
                    label,
                    command,
                    level,
                }),
                SpecItem::Text { text } => DocItem::Text(text),
                SpecItem::Table {
                    title,
                    columns,
                    rows,
                    footnotes,
                } => {
                    let mut table = Table::new(title, columns);
                    for row in rows {
                        table.push_row(
                            row.into_iter()
                                .map(|cell| match cell {
                                    None => Cell::Empty,
                                    Some(SpecCell::Num { num, decimals }) => {
                                        Cell::Num(num, decimals)
                                    }
                                    Some(SpecCell::Text { text }) => Cell::Text(text),
                                })
                                .collect(),
                        );
                    }
                    table.footnotes = footnotes;
                    DocItem::Table(table)
                }
                SpecItem::PageBreak => DocItem::PageBreak,
            });
        }
        doc
    }
}

impl From<&Document> for Spec {
    fn from(doc: &Document) -> Self {
        let items = doc
            .items
            .iter()
            .map(|item| match item {
                DocItem::Heading(heading) => SpecItem::Heading {
                    label: heading.label.clone(),
                    command: heading.command.clone(),
                    level: heading.level,
                },
                DocItem::Text(text) => SpecItem::Text { text: text.clone() },
                DocItem::Table(table) => SpecItem::Table {
                    title: table.title.clone(),
                    columns: table.column_titles.clone(),
                    rows: table
                        .rows
                        .iter()
                        .map(|row| {
                            row.iter()
                                .map(|cell| match cell {
                                    Cell::Num(value, decimals) => Some(SpecCell::Num {
                                        num: *value,
                                        decimals: *decimals,
                                    }),
                                    Cell::Text(text) => Some(SpecCell::Text { text: text.clone() }),
                                    Cell::Empty => None,
                                })
                                .collect()
                        })
                        .collect(),
                    footnotes: table.footnotes.clone(),
                },
                DocItem::Chart(chart) => SpecItem::Text {
                    text: format!("Chart: {}", chart.title),
                },
                DocItem::PageBreak => SpecItem::PageBreak,
            })
            .collect();
        Spec { items }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("spvcli: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let usage = "usage: spvcli write-spv|read-spv|write-xlsx|write-html <in> <out>";
    let Some(command) = args.first() else {
        return Err(usage.to_string());
    };
    let input = args.get(1).ok_or(usage)?;
    let output = args.get(2).ok_or(usage)?;
    match command.as_str() {
        "write-spv" => {
            let spec: Spec = read_json(input)?;
            let doc: Document = spec.into();
            stubhead_output::write_spv_file(output, &doc).map_err(|e| e.to_string())
        }
        "read-spv" => {
            let doc = stubhead_output::read_spv_file(input).map_err(|e| e.to_string())?;
            let spec: Spec = (&doc).into();
            write_json(output, &spec)
        }
        "write-xlsx" => {
            let spec: Spec = read_json(input)?;
            let doc: Document = spec.into();
            stubhead_output::write_xlsx_file(output, &doc).map_err(|e| e.to_string())
        }
        "write-html" => {
            let spec: Spec = read_json(input)?;
            let doc: Document = spec.into();
            write_bytes(output, stubhead_output::document_to_html(&doc).as_bytes())
        }
        other => Err(format!("unknown command {other:?}\n{usage}")),
    }
}

fn read_json(path: &str) -> Result<Spec, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}"))
}

fn write_json(path: &str, spec: &Spec) -> Result<(), String> {
    let mut bytes = serde_json::to_vec_pretty(spec).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    write_bytes(path, &bytes)
}

fn write_bytes(path: &str, bytes: &[u8]) -> Result<(), String> {
    let mut file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    file.write_all(bytes).map_err(|e| format!("{path}: {e}"))
}
