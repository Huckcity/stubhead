//! Command-line driver used by the output judge and for manual inspection.
//!
//! Usage:
//!   spvcli write-spv  <spec.json> <out.spv>
//!   spvcli read-spv   <in.spv>    <out.json>
//!   spvcli write-xlsx <spec.json> <out.xlsx>
//!   spvcli write-html <spec.json> <out.html>
//!   spvcli write-pdf  <spec.json> <out.pdf>
//!   spvcli svg        <spec.json> <out_dir>
//!
//! The JSON spec is the exchange shape: headings, text, tables (with numeric
//! cells carrying their display decimals), charts, footnotes and page breaks.

use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use stubhead_core::{Cell, Chart, ChartKind, ChartSeries, Table};
use stubhead_output::{DocItem, Document, Heading};

#[derive(Serialize, Deserialize)]
struct Spec {
    #[serde(default)]
    items: Vec<SpecItem>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SpecChartKind {
    Bar,
    Line,
    Histogram,
    Scatter,
    Boxplot,
    QqPlot,
}

#[derive(Serialize, Deserialize)]
struct SpecChartSeries {
    #[serde(default)]
    name: String,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(default)]
    x: Vec<Option<f64>>,
    #[serde(default)]
    y: Vec<Option<f64>>,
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
    Chart {
        kind: SpecChartKind,
        title: String,
        #[serde(default)]
        subtitle: Option<String>,
        #[serde(default)]
        x_label: String,
        #[serde(default)]
        y_label: String,
        #[serde(default)]
        series: Vec<SpecChartSeries>,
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
                SpecItem::Chart {
                    kind,
                    title,
                    subtitle,
                    x_label,
                    y_label,
                    series,
                } => {
                    let kind = match kind {
                        SpecChartKind::Bar => ChartKind::Bar,
                        SpecChartKind::Line => ChartKind::Line,
                        SpecChartKind::Histogram => ChartKind::Histogram,
                        SpecChartKind::Scatter => ChartKind::Scatter,
                        SpecChartKind::Boxplot => ChartKind::Boxplot,
                        SpecChartKind::QqPlot => ChartKind::QqPlot,
                    };
                    let series = series
                        .into_iter()
                        .map(|s| ChartSeries {
                            name: s.name,
                            categories: s.categories,
                            x: s.x.into_iter().map(|v| v.unwrap_or(f64::NAN)).collect(),
                            y: s.y.into_iter().map(|v| v.unwrap_or(f64::NAN)).collect(),
                        })
                        .collect();
                    DocItem::Chart(Chart {
                        kind,
                        title,
                        subtitle,
                        x_label,
                        y_label,
                        series,
                    })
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
                DocItem::Chart(chart) => SpecItem::Chart {
                    kind: match chart.kind {
                        ChartKind::Bar => SpecChartKind::Bar,
                        ChartKind::Line => SpecChartKind::Line,
                        ChartKind::Histogram => SpecChartKind::Histogram,
                        ChartKind::Scatter => SpecChartKind::Scatter,
                        ChartKind::Boxplot => SpecChartKind::Boxplot,
                        ChartKind::QqPlot => SpecChartKind::QqPlot,
                    },
                    title: chart.title.clone(),
                    subtitle: chart.subtitle.clone(),
                    x_label: chart.x_label.clone(),
                    y_label: chart.y_label.clone(),
                    series: chart
                        .series
                        .iter()
                        .map(|s| SpecChartSeries {
                            name: s.name.clone(),
                            categories: s.categories.clone(),
                            x: s.x
                                .iter()
                                .map(|&v| if v.is_finite() { Some(v) } else { None })
                                .collect(),
                            y: s.y
                                .iter()
                                .map(|&v| if v.is_finite() { Some(v) } else { None })
                                .collect(),
                        })
                        .collect(),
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
    let usage = "usage: spvcli write-spv|read-spv|write-xlsx|write-html|write-pdf|svg <in> <out>";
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
        "write-pdf" => {
            let spec: Spec = read_json(input)?;
            let doc: Document = spec.into();
            stubhead_output::write_pdf_file(output, &doc).map_err(|e| e.to_string())
        }
        "svg" | "charts" => {
            let spec: Spec = read_json(input)?;
            let doc: Document = spec.into();
            let out_dir = Path::new(output);
            std::fs::create_dir_all(out_dir).map_err(|e| format!("{output}: {e}"))?;
            let mut chart_index = 0usize;
            for item in &doc.items {
                if let DocItem::Chart(chart) = item {
                    let svg = stubhead_output::chart_to_svg(chart);
                    let file_path = out_dir.join(format!("chart_{chart_index}.svg"));
                    write_bytes(&file_path.to_string_lossy(), svg.as_bytes())?;
                    chart_index += 1;
                }
            }
            Ok(())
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
