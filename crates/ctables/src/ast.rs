//! AST types for parsed SPSS `CTABLES` commands.

use stubhead_core::{FormatKind, MrSet};

#[derive(Clone, Debug, Default)]
pub struct CtablesSpec {
    pub tables: Vec<TableExpr>,
    pub categories: Vec<CategoriesSpec>,
    pub pcomputes: Vec<PComputeSpec>,
    pub pproperties: Vec<PPropertiesSpec>,
    pub slabels: SLabelsSpec,
    pub clabels: CLabelsSpec,
    pub vlabels: Vec<VLabelsSpec>,
    pub titles: TitlesSpec,
    pub weight_var: Option<String>,
    pub smissing: SMissing,
    pub hide_small_counts: Option<f64>,
    pub compare_test: Option<CompareTestSpec>,
    pub format: FormatSpec,
    /// `/MRSETS COUNTDUPLICATES=YES|NO` (default `false` = `NO`).
    pub mrsets_count_duplicates: bool,
    /// Optional inline `/MDGROUP` and `/MCGROUP` definitions inside `CTABLES`.
    pub inline_mrsets: Vec<MrSet>,
}

#[derive(Clone, Debug)]
pub struct TableExpr {
    pub rows: Option<DimExpr>,
    pub cols: Option<DimExpr>,
    pub layers: Option<DimExpr>,
}

#[derive(Clone, Debug)]
pub enum DimExpr {
    Var(VarSpec),
    Stack(Vec<DimExpr>),
    Nest(Box<DimExpr>, Box<DimExpr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeasureOverride {
    Categorical,
    Scale,
}

#[derive(Clone, Debug)]
pub struct VarSpec {
    pub name: String,
    pub measure_override: Option<MeasureOverride>,
    pub stats: Vec<StatSpec>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatSpec {
    pub kind: StatKind,
    pub label: Option<String>,
    pub format: Option<CellFormat>,
}

impl StatSpec {
    pub fn new(kind: StatKind) -> Self {
        StatSpec {
            kind,
            label: None,
            format: None,
        }
    }

    pub fn display_label(&self) -> String {
        if let Some(lbl) = &self.label {
            return lbl.clone();
        }
        self.kind.default_label()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StatKind {
    Count,
    UnweightedCount,
    WeightedCount,
    EffectiveBase,
    Responses,
    ColPct,
    RowPct,
    TablePct,
    ColPctResponses,
    RowPctResponses,
    TablePctResponses,
    Mean,
    StdDev,
    SeMean,
    Variance,
    Median,
    Minimum,
    Maximum,
    Range,
    Sum,
    ValidN,
    TotalN,
    Ptile(f64),
    Mode,
}

impl StatKind {
    pub fn is_scale_only(self) -> bool {
        matches!(
            self,
            StatKind::Mean
                | StatKind::StdDev
                | StatKind::SeMean
                | StatKind::Variance
                | StatKind::Median
                | StatKind::Minimum
                | StatKind::Maximum
                | StatKind::Range
                | StatKind::Sum
                | StatKind::Ptile(_)
                | StatKind::Mode
        )
    }

    pub fn is_pct(self) -> bool {
        matches!(
            self,
            StatKind::ColPct
                | StatKind::RowPct
                | StatKind::TablePct
                | StatKind::ColPctResponses
                | StatKind::RowPctResponses
                | StatKind::TablePctResponses
        )
    }

    pub fn default_label(self) -> String {
        match self {
            StatKind::Count => "Count".to_string(),
            StatKind::UnweightedCount => "Unweighted Count".to_string(),
            StatKind::WeightedCount => "Weighted Count".to_string(),
            StatKind::EffectiveBase => "Effective Base".to_string(),
            StatKind::Responses => "Responses".to_string(),
            StatKind::ColPct => "Column %".to_string(),
            StatKind::RowPct => "Row %".to_string(),
            StatKind::TablePct => "Table %".to_string(),
            StatKind::ColPctResponses => "Column Responses %".to_string(),
            StatKind::RowPctResponses => "Row Responses %".to_string(),
            StatKind::TablePctResponses => "Table Responses %".to_string(),
            StatKind::Mean => "Mean".to_string(),
            StatKind::StdDev => "Standard Deviation".to_string(),
            StatKind::SeMean => "Standard Error of Mean".to_string(),
            StatKind::Variance => "Variance".to_string(),
            StatKind::Median => "Median".to_string(),
            StatKind::Minimum => "Minimum".to_string(),
            StatKind::Maximum => "Maximum".to_string(),
            StatKind::Range => "Range".to_string(),
            StatKind::Sum => "Sum".to_string(),
            StatKind::ValidN => "Valid N".to_string(),
            StatKind::TotalN => "Total N".to_string(),
            StatKind::Ptile(p) => format!("Percentile {p:.2}"),
            StatKind::Mode => "Mode".to_string(),
        }
    }

    pub fn default_format(self) -> CellFormat {
        match self {
            StatKind::Count
            | StatKind::UnweightedCount
            | StatKind::WeightedCount
            | StatKind::EffectiveBase
            | StatKind::Responses
            | StatKind::ValidN
            | StatKind::TotalN => CellFormat {
                kind: FormatKind::F,
                width: 8,
                decimals: 0,
            },
            StatKind::ColPct
            | StatKind::RowPct
            | StatKind::TablePct
            | StatKind::ColPctResponses
            | StatKind::RowPctResponses
            | StatKind::TablePctResponses => CellFormat {
                kind: FormatKind::Pct,
                width: 40,
                decimals: 1,
            },
            _ => CellFormat {
                kind: FormatKind::F,
                width: 8,
                decimals: 2,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellFormat {
    pub kind: FormatKind,
    pub width: u8,
    pub decimals: u8,
}

impl CellFormat {
    pub fn is_pct(self) -> bool {
        matches!(self.kind, FormatKind::Pct)
    }
}

#[derive(Clone, Debug)]
pub struct CategoriesSpec {
    pub variables: Vec<String>,
    pub order: SortOrder,
    pub key: SortKey,
    pub missing: MissingPolicy,
    pub total: bool,
    pub total_label: Option<String>,
    pub position: TotalPosition,
    pub empty: EmptyPolicy,
    pub explicit_items: Option<Vec<CategoryItem>>,
}

impl Default for CategoriesSpec {
    fn default() -> Self {
        CategoriesSpec {
            variables: Vec::new(),
            order: SortOrder::Ascending,
            key: SortKey::Value,
            missing: MissingPolicy::Exclude,
            total: false,
            total_label: None,
            position: TotalPosition::After,
            empty: EmptyPolicy::Exclude,
            explicit_items: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Ascending,
    Descending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Value,
    Label,
    Count,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingPolicy {
    Exclude,
    Include,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TotalPosition {
    After,
    Before,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmptyPolicy {
    Include,
    Exclude,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CatLiteral {
    Num(f64),
    Str(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum CategoryItem {
    Value(CatLiteral),
    Range {
        lo: Option<f64>,
        hi: Option<f64>,
    },
    Subtotal {
        label: Option<String>,
        hide_details: bool,
    },
    Computed(String),
    Missing,
    OtherNm,
}

#[derive(Clone, Debug)]
pub struct PComputeSpec {
    pub name: String,
    pub expr: PExpr,
}

#[derive(Clone, Debug)]
pub enum PExpr {
    Number(f64),
    CatRef(PTarget),
    ComputedRef(String),
    SubtotalRef(usize),
    UnaryNeg(Box<PExpr>),
    Binary {
        op: BinOp,
        left: Box<PExpr>,
        right: Box<PExpr>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum PTarget {
    Value(CatLiteral),
    Range { lo: Option<f64>, hi: Option<f64> },
    Missing,
    OtherNm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Debug, Default)]
pub struct PPropertiesSpec {
    pub names: Vec<String>,
    pub label: Option<String>,
    /// Optional per-stat format overrides (stat_kind = None means applies to all stats).
    pub formats: Vec<(Option<StatKind>, CellFormat)>,
    pub hide_source: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AxisPosition {
    #[default]
    Column,
    Row,
    Layer,
}

#[derive(Clone, Debug)]
pub struct SLabelsSpec {
    pub position: AxisPosition,
    pub visible: bool,
}

impl Default for SLabelsSpec {
    fn default() -> Self {
        SLabelsSpec {
            position: AxisPosition::Column,
            visible: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CLabelMode {
    #[default]
    Auto,
    RowOpposite,
    RowLayer,
    ColOpposite,
    ColLayer,
}

#[derive(Clone, Debug, Default)]
pub struct CLabelsSpec {
    pub mode: CLabelMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VLabelDisplay {
    #[default]
    Default,
    Name,
    Label,
    Both,
    None,
}

#[derive(Clone, Debug)]
pub struct VLabelsSpec {
    pub variables: Vec<String>,
    pub display: VLabelDisplay,
}

#[derive(Clone, Debug, Default)]
pub struct TitlesSpec {
    pub title: Option<String>,
    pub caption: Option<String>,
    pub corner: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SMissing {
    #[default]
    Variable,
    Listwise,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareTestType {
    Prop,
    Mean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CompareAdjust {
    #[default]
    Bonferroni,
    /// Benjamini-Hochberg false discovery rate.
    Bh,
    None,
}

#[derive(Clone, Debug)]
pub struct CompareTestSpec {
    pub kind: CompareTestType,
    /// Smaller (or only) significance level: capital letters.
    pub alpha: f64,
    /// Larger of two levels given as `ALPHA=.05,.10`: lower-case letters.
    pub alpha_lower_case: Option<f64>,
    pub adjust: CompareAdjust,
    pub merge: bool,
    pub apa: bool,
    pub min_base: f64,
    /// `MEANSVARIANCE=TESTEDCATS`: pool the variance over the two compared
    /// categories only (the default pools it over all of them).
    pub tested_cats_variance: bool,
    pub include_mrsets: bool,
    pub show_sig: bool,
}

impl Default for CompareTestSpec {
    fn default() -> Self {
        CompareTestSpec {
            kind: CompareTestType::Prop,
            alpha: 0.05,
            alpha_lower_case: None,
            adjust: CompareAdjust::Bonferroni,
            merge: false,
            apa: false,
            min_base: 0.0,
            tested_cats_variance: false,
            include_mrsets: true,
            show_sig: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmptyCell {
    Zero,
    Blank,
    Custom(String),
}

#[derive(Clone, Debug)]
pub struct FormatSpec {
    pub empty: EmptyCell,
    pub missing: String,
}

impl Default for FormatSpec {
    fn default() -> Self {
        FormatSpec {
            empty: EmptyCell::Zero,
            missing: ".".to_string(),
        }
    }
}
