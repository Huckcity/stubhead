//! The shared data model: dictionaries, variables and column storage.
//!
//! A `Dataset` is column-major. Numeric system-missing is `f64::NAN`; string
//! system-missing is `None`. User-missing rules live on the `Variable`.

use crate::{Error, Format, Result};

pub type VarIdx = usize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VarType {
    /// 8-byte IEEE double.
    Numeric,
    /// String variable, width in bytes (1..=32767 after very-long-string
    /// expansion).
    String(u32),
}

impl VarType {
    pub fn is_numeric(&self) -> bool {
        matches!(self, VarType::Numeric)
    }
    pub fn is_string(&self) -> bool {
        matches!(self, VarType::String(_))
    }
    pub fn width(&self) -> u32 {
        match self {
            VarType::Numeric => 8,
            VarType::String(w) => *w,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Measure {
    Nominal,
    Ordinal,
    #[default]
    Scale,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Role {
    #[default]
    Input,
    Target,
    Both,
    None,
    Partition,
    Split,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Alignment {
    /// No display-parameter record: the file never specified alignment.
    #[default]
    Unknown,
    Right,
    Left,
    Center,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Num(f64),
    Str(String),
}

impl Value {
    pub fn as_num(&self) -> Option<f64> {
        match self {
            Value::Num(v) => Some(*v),
            Value::Str(_) => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            Value::Num(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ValueLabelSet {
    pub labels: Vec<(Value, String)>,
}

impl ValueLabelSet {
    pub fn get_num(&self, value: f64) -> Option<&str> {
        self.labels.iter().find_map(|(v, label)| match v {
            Value::Num(n) if (*n - value).abs() < 1e-12 => Some(label.as_str()),
            _ => None,
        })
    }
    pub fn get_str(&self, value: &str) -> Option<&str> {
        self.labels.iter().find_map(|(v, label)| match v {
            Value::Str(s) if s == value => Some(label.as_str()),
            _ => None,
        })
    }
    /// Label `value`, replacing its old label if it has one. Lookups take the
    /// first match, so pushing a second entry for a value would be ignored.
    pub fn set(&mut self, value: Value, label: String) {
        let existing = self.labels.iter_mut().find(|(v, _)| match (v, &value) {
            (Value::Num(a), Value::Num(b)) => (*a - *b).abs() < 1e-12,
            (Value::Str(a), Value::Str(b)) => a == b,
            _ => false,
        });
        match existing {
            Some((_, old)) => *old = label,
            None => self.labels.push((value, label)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum MissingRules {
    #[default]
    None,
    One(f64),
    /// Two or three discrete numeric user-missing values.
    Discrete(Vec<f64>),
    Range(f64, f64),
    RangePlus {
        lo: f64,
        hi: f64,
        discrete: f64,
    },
    Strings(Vec<String>),
}

impl MissingRules {
    pub fn is_missing_num(&self, value: f64) -> bool {
        if value.is_nan() {
            return true;
        }
        match self {
            MissingRules::None => false,
            MissingRules::One(v) => *v == value,
            MissingRules::Discrete(values) => values.contains(&value),
            MissingRules::Range(lo, hi) => value >= *lo && value <= *hi,
            MissingRules::RangePlus { lo, hi, discrete } => {
                (value >= *lo && value <= *hi) || *discrete == value
            }
            MissingRules::Strings(_) => false,
        }
    }

    pub fn is_missing_str(&self, value: &str) -> bool {
        match self {
            MissingRules::Strings(list) => list.iter().any(|s| s.trim_end() == value.trim_end()),
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Variable {
    pub name: String,
    pub label: String,
    pub var_type: VarType,
    pub print_format: Format,
    pub write_format: Format,
    pub missing: MissingRules,
    pub value_labels: Option<ValueLabelSet>,
    pub measure: Measure,
    pub role: Role,
    pub alignment: Alignment,
    /// Display width in columns (SPSS `COLUMNS`), not storage width.
    pub display_width: u16,
    /// Optional long-string expansion: index of the first segment.
    pub segments: Vec<usize>,
}

impl Variable {
    pub fn new(name: impl Into<String>, var_type: VarType) -> Self {
        let print_format = match var_type {
            VarType::Numeric => Format::f8_2(),
            VarType::String(w) => Format::a(w.min(255) as u8),
        };
        Variable {
            name: name.into(),
            label: String::new(),
            var_type,
            print_format,
            write_format: print_format,
            missing: MissingRules::None,
            value_labels: None,
            measure: Measure::Scale,
            role: Role::Input,
            alignment: Alignment::Right,
            display_width: 8,
            segments: Vec::new(),
        }
    }

    pub fn is_numeric(&self) -> bool {
        self.var_type.is_numeric()
    }

    pub fn is_missing_num(&self, value: f64) -> bool {
        self.missing.is_missing_num(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MrLabelSource {
    #[default]
    VarLabels,
    CountedValueLabel,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MrSetKind {
    /// Multiple dichotomy set (`MRSETS /MDGROUP`): each member variable indicates
    /// presence when equal to `counted`.
    Dichotomy {
        counted: Value,
        label_source: MrLabelSource,
    },
    /// Multiple category set (`MRSETS /MCGROUP`): member variables share a common
    /// set of category codes.
    Category,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MrSet {
    /// Set name including leading `$` (e.g. `$brands`).
    pub name: String,
    pub label: String,
    pub kind: MrSetKind,
    /// Member variable names in declaration order.
    pub variables: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Dictionary {
    pub vars: Vec<Variable>,
    pub n_cases: usize,
    pub weight: Option<VarIdx>,
    pub filter: Option<VarIdx>,
    pub split: Vec<VarIdx>,
    pub encoding: String,
    pub file_label: String,
    pub documents: Vec<String>,
    /// SPSS date of creation, as seconds since the Gregorian epoch (1582-10-14).
    pub created_seconds: Option<f64>,
    /// Multiple response sets (`MRSETS /MDGROUP` and `/MCGROUP`).
    pub mrsets: Vec<MrSet>,
}

impl Dictionary {
    pub fn by_name(&self, name: &str) -> Option<VarIdx> {
        let lower = name.to_ascii_lowercase();
        self.vars
            .iter()
            .position(|v| v.name.to_ascii_lowercase() == lower)
    }

    pub fn by_mrset(&self, name: &str) -> Option<&MrSet> {
        let lower = name.to_ascii_lowercase();
        self.mrsets
            .iter()
            .find(|m| m.name.to_ascii_lowercase() == lower)
    }

    pub fn var(&self, idx: VarIdx) -> Result<&Variable> {
        self.vars
            .get(idx)
            .ok_or_else(|| Error::semantic(format!("variable index {idx} out of range")))
    }
}

#[derive(Clone, Debug)]
pub enum ColumnValues {
    Num(Vec<f64>),
    Str(Vec<Option<String>>),
}

impl ColumnValues {
    pub fn len(&self) -> usize {
        match self {
            ColumnValues::Num(v) => v.len(),
            ColumnValues::Str(v) => v.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Debug)]
pub struct Column {
    pub values: ColumnValues,
}

#[derive(Clone, Debug, Default)]
pub struct Dataset {
    pub dict: Dictionary,
    pub columns: Vec<Column>,
    /// Deleted variables from SAV files are kept here for round-trip fidelity.
    pub deleted: Vec<Variable>,
}

impl Dataset {
    pub fn n_cases(&self) -> usize {
        self.dict.n_cases
    }

    pub fn var_index(&self, name: &str) -> Result<VarIdx> {
        self.dict
            .by_name(name)
            .ok_or_else(|| Error::semantic(format!("variable {name} not found")))
    }

    pub fn num_column(&self, idx: VarIdx) -> Result<&[f64]> {
        match self.columns.get(idx).map(|c| &c.values) {
            Some(ColumnValues::Num(v)) => Ok(v),
            Some(ColumnValues::Str(_)) => Err(Error::semantic("numeric variable expected")),
            None => Err(Error::semantic(format!("column {idx} missing"))),
        }
    }

    pub fn str_column(&self, idx: VarIdx) -> Result<&[Option<String>]> {
        match self.columns.get(idx).map(|c| &c.values) {
            Some(ColumnValues::Str(v)) => Ok(v),
            Some(ColumnValues::Num(_)) => Err(Error::semantic("string variable expected")),
            None => Err(Error::semantic(format!("column {idx} missing"))),
        }
    }

    pub fn value(&self, idx: VarIdx, case: usize) -> Option<Value> {
        match &self.columns.get(idx)?.values {
            ColumnValues::Num(v) => v.get(case).map(|x| {
                if x.is_nan() {
                    Value::Num(f64::NAN)
                } else {
                    Value::Num(*x)
                }
            }),
            ColumnValues::Str(v) => v.get(case)?.as_ref().map(|s| Value::Str(s.clone())),
        }
    }

    pub fn push_num_case(&mut self, values: Vec<f64>) -> Result<()> {
        for (idx, value) in values.into_iter().enumerate() {
            match self.columns.get_mut(idx).map(|c| &mut c.values) {
                Some(ColumnValues::Num(col)) => col.push(value),
                _ => return Err(Error::semantic("column layout does not match dictionary")),
            }
        }
        self.dict.n_cases += 1;
        Ok(())
    }
}
