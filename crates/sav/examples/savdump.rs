//! Dump a data file as JSON in the same shape as `stubhead savdump`.
//!
//! Used by the SAV judge when the CLI binary is not available.

use std::path::PathBuf;
use std::process::ExitCode;

use stubhead_core::{ColumnValues, Dataset, Value};

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 1 {
        eprintln!("usage: savdump <file.sav>");
        return ExitCode::from(2);
    }
    let path = PathBuf::from(args.remove(0));
    match stubhead_sav::read_path(&path) {
        Ok(ds) => {
            match serde_json::to_string(&dataset_json(&ds)) {
                Ok(text) => println!("{text}"),
                Err(e) => {
                    eprintln!("savdump: {e}");
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("savdump: {e}");
            ExitCode::FAILURE
        }
    }
}

fn dataset_json(ds: &Dataset) -> serde_json::Value {
    use serde_json::{json, Map, Value as J};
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
        let Some(column) = ds.columns.get(idx) else {
            continue;
        };
        let values = match &column.values {
            ColumnValues::Num(values) => J::Array(
                values
                    .iter()
                    .map(|x| {
                        if x.is_nan() {
                            J::Null
                        } else {
                            json!(x)
                        }
                    })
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
        data.insert(v.name.clone(), values);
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
