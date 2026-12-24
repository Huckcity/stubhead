//! Custom Tables (`CTABLES`) stub-and-banner table engine.
//!
//! Parses and executes SPSS `CTABLES` commands (stubs, banners, stacking `+`,
//! nesting `>`, crossing `BY`, totals/subtotals, summary statistics,
//! `PCOMPUTE` net boxes, weights, and column-proportion significance tests).

pub mod ast;
pub mod exec;
pub mod parser;
pub mod planner;
pub mod stats;

use stubhead_core::{Command, Result, Session};

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let spec = parser::parse(&command.tokens)?;
    let include_missing = session.settings.include_user_missing;

    for table_expr in &spec.tables {
        let plan = planner::plan_table(session.active(), &spec, table_expr, include_missing)?;
        exec::execute_table(session, &spec, &plan)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stubhead_core::{
        Cell, Column, ColumnValues, Dataset, Measure, MissingRules, MrLabelSource, MrSet,
        MrSetKind, OutputItem, Token, TokenKind, Value, ValueLabelSet, VarType, Variable,
    };

    fn make_num_var(name: &str, measure: Measure) -> Variable {
        let mut v = Variable::new(name, VarType::Numeric);
        v.measure = measure;
        v
    }

    fn make_str_var(name: &str, width: u32) -> Variable {
        let mut v = Variable::new(name, VarType::String(width));
        v.measure = Measure::Nominal;
        v
    }

    /// Minimal tokenizer for unit tests (matches `crates/syntax/src/tokenizer.rs` semantics).
    fn lex_simple(s: &str) -> Vec<Token> {
        let chars: Vec<char> = s.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c.is_whitespace() {
                i += 1;
                continue;
            }
            if c == '\'' || c == '"' {
                let q = c;
                i += 1;
                let mut buf = String::new();
                while i < chars.len() && chars[i] != q {
                    buf.push(chars[i]);
                    i += 1;
                }
                i += 1;
                out.push(Token {
                    kind: TokenKind::Str(buf),
                    line: 1,
                });
                continue;
            }
            if c.is_ascii_digit() {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let text: String = chars[start..i].iter().collect();
                out.push(Token {
                    kind: TokenKind::Number(text.parse().unwrap()),
                    line: 1,
                });
                continue;
            }
            if c.is_ascii_alphabetic() || c == '_' || c == '$' {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || chars[i] == '_'
                        || chars[i] == '.'
                        || chars[i] == '$')
                {
                    i += 1;
                }
                let text: String = chars[start..i].iter().collect();
                out.push(Token {
                    kind: TokenKind::Word(text),
                    line: 1,
                });
                continue;
            }
            out.push(Token {
                kind: TokenKind::Punct(c),
                line: 1,
            });
            i += 1;
        }
        out
    }

    fn run_ctables(ds: Dataset, body: &str) -> Vec<stubhead_core::Table> {
        let mut session = Session::new(ds);
        let cmd = Command {
            name: "CTABLES".to_string(),
            tokens: lex_simple(body),
            line: 1,
        };
        run(&mut session, &cmd).expect("CTABLES should succeed");
        session
            .take_output()
            .into_iter()
            .filter_map(|it| match it {
                OutputItem::Table(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn aempirical_quantiles_match_spss_32() {
        // PSPP ctables.at weighted fractional case (`v`).
        let mut ws = stats::WeightedStats::new();
        for &(x, w) in &[
            (1.0, 0.5),
            (2.0, 1.5),
            (3.0, 1.2),
            (4.0, 2.5),
            (7.0, 0.7),
            (8.0, 2.0),
            (12.0, 0.4),
        ] {
            ws.add(x, w);
        }
        assert!((ws.valid_n() - 8.8).abs() < 1e-12);
        assert_eq!(ws.aempirical_ptile(25.0), 3.0);
        assert_eq!(ws.median(), 4.0);
        assert_eq!(ws.aempirical_ptile(75.0), 8.0);

        // Exact boundary averaging case.
        let mut ws2 = stats::WeightedStats::new();
        for &x in &[2.0, 3.0, 4.0, 5.0] {
            ws2.add(x, 1.0);
        }
        assert_eq!(ws2.aempirical_ptile(25.0), 2.5);
        assert_eq!(ws2.median(), 3.5);
        assert_eq!(ws2.aempirical_ptile(75.0), 4.5);
    }

    #[test]
    fn nested_scale_ptiles_and_total() {
        let mut ds = Dataset::default();
        ds.dict.vars.push(make_num_var("g", Measure::Nominal));
        ds.dict.vars.push(make_num_var("x", Measure::Scale));
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 1.0, 2.0, 2.0]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![2.0, 3.0, 4.0, 5.0]),
        });
        ds.dict.n_cases = 4;

        let tables = run_ctables(
            ds,
            "/TABLE g > x [PTILE 25 F8.5, MEDIAN F8.5, PTILE 75 F8.5] /CATEGORIES VARIABLES=g TOTAL=YES",
        );
        assert_eq!(tables.len(), 1);
        let t = &tables[0];
        assert_eq!(t.title, "Custom Tables");
        assert_eq!(
            t.column_titles,
            vec!["", "", "", "Percentile 25.00", "Median", "Percentile 75.00"]
        );
        assert_eq!(t.rows.len(), 3);
        assert_eq!(
            t.rows[0],
            vec![
                Cell::Text("g".into()),
                Cell::Text("1.00".into()),
                Cell::Text("x".into()),
                Cell::Num(2.0, 5),
                Cell::Num(2.5, 5),
                Cell::Num(3.0, 5),
            ]
        );
        assert_eq!(
            t.rows[2],
            vec![
                Cell::Empty,
                Cell::Text("Total".into()),
                Cell::Text("x".into()),
                Cell::Num(2.5, 5),
                Cell::Num(3.5, 5),
                Cell::Num(4.5, 5),
            ]
        );
    }

    #[test]
    fn pcompute_nps_and_subtotals() {
        let mut ds = Dataset::default();
        let mut q = make_num_var("q", Measure::Ordinal);
        q.value_labels = Some(ValueLabelSet {
            labels: vec![
                (Value::Num(1.0), "Detractor 1".into()),
                (Value::Num(2.0), "Detractor 2".into()),
                (Value::Num(3.0), "Passive".into()),
                (Value::Num(4.0), "Promoter 4".into()),
                (Value::Num(5.0), "Promoter 5".into()),
            ],
        });
        ds.dict.vars.push(q);
        // 10 cases: 1x1, 1x2 (20% detractors), 2x3 (20% passive), 3x4, 3x5 (60% promoters) -> NPS = +40.0%
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 2.0, 3.0, 3.0, 4.0, 4.0, 4.0, 5.0, 5.0, 5.0]),
        });
        ds.dict.n_cases = 10;

        let tables = run_ctables(
            ds,
            "/PCOMPUTE &nps = EXPR([4 THRU 5] - [1 THRU 2]) \
             /PPROPERTIES &nps LABEL='NPS' \
             /TABLE q [COUNT F8.0, COLPCT.COUNT PCT40.1] \
             /CATEGORIES VARIABLES=q [1 THRU 2, SUBTOTAL='Detractors', 3, 4 THRU 5, &nps] TOTAL=YES",
        );
        let t = &tables[0];
        let sub_row = t
            .rows
            .iter()
            .find(|r| r[1] == Cell::Text("Detractors".into()))
            .unwrap();
        assert_eq!(sub_row[2], Cell::Num(2.0, 0));
        assert_eq!(sub_row[3], Cell::Text("20.0%".into()));

        let nps_row = t
            .rows
            .iter()
            .find(|r| r[1] == Cell::Text("NPS".into()))
            .unwrap();
        assert_eq!(nps_row[2], Cell::Num(4.0, 0));
        assert_eq!(nps_row[3], Cell::Text("40.0%".into()));
    }

    #[test]
    fn comparetest_prop_flags_significant_column() {
        let mut ds = Dataset::default();
        ds.dict.vars.push(make_num_var("buy", Measure::Nominal));
        ds.dict.vars.push(make_str_var("seg", 8));
        // Segment A: 40/50 buy=1 (80%); Segment B: 10/50 buy=1 (20%) -> strongly significant!
        let mut buy = Vec::new();
        let mut seg = Vec::new();
        for i in 0..50 {
            buy.push(if i < 40 { 1.0 } else { 2.0 });
            seg.push(Some("A_seg".to_string()));
        }
        for i in 0..50 {
            buy.push(if i < 10 { 1.0 } else { 2.0 });
            seg.push(Some("B_seg".to_string()));
        }
        ds.columns.push(Column {
            values: ColumnValues::Num(buy),
        });
        ds.columns.push(Column {
            values: ColumnValues::Str(seg),
        });
        ds.dict.n_cases = 100;

        let tables = run_ctables(
            ds,
            "/TABLE buy [COUNT, COLPCT.COUNT] BY seg /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE",
        );
        assert_eq!(tables.len(), 2);
        let comp = &tables[1];
        assert_eq!(comp.title, "Comparisons of Column Proportions");
        // Row 0 (buy=1.00): A_seg (A) beats B_seg (B), so col A cell == "B".
        assert_eq!(comp.rows[0][2], Cell::Text("B".into()));
        assert_eq!(comp.rows[0][3], Cell::Empty);
        // Row 1 (buy=2.00): B_seg (B) beats A_seg (A), so col B cell == "A".
        assert_eq!(comp.rows[1][2], Cell::Empty);
        assert_eq!(comp.rows[1][3], Cell::Text("A".into()));
        assert!(!comp.footnotes.is_empty());
    }

    /// 3 columns of 100 cases; `yes` is how many answer 1 in each.
    fn prop_dataset(yes: [usize; 3]) -> Dataset {
        let mut ds = Dataset::default();
        ds.dict.vars.push(make_num_var("buy", Measure::Nominal));
        ds.dict.vars.push(make_num_var("seg", Measure::Nominal));
        let (mut buy, mut seg) = (vec![], vec![]);
        for (s, y) in yes.into_iter().enumerate() {
            for i in 0..100 {
                buy.push(if i < y { 1.0 } else { 2.0 });
                seg.push(s as f64 + 1.0);
            }
        }
        for v in [buy, seg] {
            ds.columns.push(Column {
                values: ColumnValues::Num(v),
            });
        }
        ds.dict.n_cases = 300;
        ds
    }

    fn compare_row(yes: [usize; 3], opts: &str) -> Vec<String> {
        let tables = run_ctables(
            prop_dataset(yes),
            &format!("/TABLE buy [COLPCT.COUNT] BY seg /COMPARETEST TYPE=PROP {opts}"),
        );
        tables[1].rows[0][2..]
            .iter()
            .map(|c| match c {
                Cell::Text(s) => s.clone(),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn comparetest_leaves_out_zero_and_one_proportions() {
        // IBM SPSS Statistics Algorithms, CTABLES: such a proportion is discarded and marked ".".
        assert_eq!(compare_row([10, 0, 4], "ADJUST=NONE"), ["", ".", ""]);
        assert_eq!(compare_row([10, 100, 4], "ADJUST=NONE"), ["", ".", ""]);
        // One comparison is left, so Bonferroni has nothing to correct: p = .0476 stays significant.
        assert_eq!(
            compare_row([20, 0, 10], "ADJUST=BONFERRONI SHOWSIG=YES"),
            ["C (.048)", ".", ""]
        );
    }

    #[test]
    fn comparetest_adjustments_and_two_levels() {
        // unadjusted p: 1-2 .1025, 1-3 .0111, 2-3 .3521
        let yes = [30, 20, 15];
        let row = |opts: &str| compare_row(yes, opts)[0].clone();
        assert_eq!(
            row("ADJUST=NONE ALPHA=0.15 SHOWSIG=YES"),
            "B (.102) C (.011)"
        );
        assert_eq!(row("ADJUST=BONFERRONI ALPHA=0.05 SHOWSIG=YES"), "C (.033)");
        assert_eq!(row("ADJUST=BH ALPHA=0.16 SHOWSIG=YES"), "B (.154) C (.033)");
        assert_eq!(row("ADJUST=NONE ALPHA=0.05 0.15"), "b C");
    }

    #[test]
    fn comparetest_refuses_what_it_does_not_do() {
        for bad in [
            "ADJUST=HOLM",
            "SHOWSIG=MAYBE",
            "CATEGORIES=SUBTOTALS",
            "MEANSVARIANCE=SOME",
            "BOGUS=1",
            "ALPHA=0.01 0.05 0.1",
        ] {
            let mut session = Session::new(prop_dataset([10, 20, 30]));
            let body = format!("/TABLE buy [COLPCT.COUNT] BY seg /COMPARETEST TYPE=PROP {bad}");
            let cmd = Command {
                name: "CTABLES".to_string(),
                tokens: lex_simple(&body),
                line: 1,
            };
            assert!(run(&mut session, &cmd).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn missing_include_vs_exclude_and_hidesmallcounts() {
        let mut ds = Dataset::default();
        let mut q = make_num_var("q", Measure::Nominal);
        q.missing = MissingRules::One(99.0);
        ds.dict.vars.push(q);
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 99.0]),
        });
        ds.dict.n_cases = 8;

        let t_excl = run_ctables(ds.clone(), "/HIDESMALLCOUNTS COUNT=5 /TABLE q [COUNT]");
        assert_eq!(t_excl[0].rows.len(), 2);
        assert_eq!(t_excl[0].rows[0][2], Cell::Num(5.0, 0));
        assert_eq!(t_excl[0].rows[1][2], Cell::Text("<5".into()));

        let t_incl = run_ctables(
            ds,
            "/TABLE q [COUNT] /CATEGORIES VARIABLES=q MISSING=INCLUDE",
        );
        assert_eq!(t_incl[0].rows.len(), 3);
        assert_eq!(t_incl[0].rows[2][2], Cell::Num(1.0, 0));
    }

    #[test]
    fn stacked_nested_slabels_vlabels_and_titles() {
        let mut ds = Dataset::default();
        let mut s1 = make_num_var("s1", Measure::Nominal);
        s1.label = "Question 1".into();
        let mut s2 = make_num_var("s2", Measure::Nominal);
        s2.label = "Question 2".into();
        let mut b = make_num_var("b", Measure::Nominal);
        b.value_labels = Some(ValueLabelSet {
            labels: vec![
                (Value::Num(1.0), "Male".into()),
                (Value::Num(2.0), "Female".into()),
            ],
        });
        ds.dict.vars.extend([s1, s2, b]);
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 1.0, 2.0, 2.0]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 2.0, 1.0, 2.0]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 1.0, 2.0, 2.0]),
        });
        ds.dict.n_cases = 4;

        let tables = run_ctables(
            ds.clone(),
            "/TITLES TITLE='Brand Tracker' CAPTION='Base: All' CORNER='Metric' \
             /VLABELS VARIABLES=s1 DISPLAY=NAME \
             /SLABELS POSITION=ROW \
             /TABLE s1 + s2 [COUNT, COLPCT.COUNT] BY b",
        );
        assert_eq!(tables.len(), 1);
        let t = &tables[0];
        assert_eq!(t.title, "Brand Tracker");
        assert_eq!(t.column_titles[0], "Metric");
        assert_eq!(t.footnotes, vec!["Base: All"]);
        assert_eq!(t.rows[0][0], Cell::Text("s1".into()));

        let layer_tables = run_ctables(
            ds,
            "/SLABELS POSITION=LAYER /TABLE s1 [COUNT, COLPCT.COUNT] BY b",
        );
        assert_eq!(layer_tables.len(), 2);
        assert!(layer_tables[0].title.contains("Count"));
        assert!(layer_tables[1].title.contains("Column %"));
    }

    #[test]
    fn pcompute_ratio_and_comparetest_mean() {
        let mut ds = Dataset::default();
        ds.dict.vars.push(make_num_var("grp", Measure::Nominal));
        ds.dict.vars.push(make_num_var("score", Measure::Scale));
        // grp=1: mean=90, grp=2: mean=10 (highly significant mean diff)
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 2.0]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![
                88.0, 90.0, 92.0, 89.0, 91.0, 8.0, 10.0, 12.0, 9.0, 11.0,
            ]),
        });
        ds.dict.n_cases = 10;

        let tables = run_ctables(
            ds.clone(),
            "/TABLE score [MEAN F8.2, STDDEV F8.2] BY grp /COMPARETEST TYPE=MEAN ALPHA=0.05 ADJUST=NONE",
        );
        assert_eq!(tables.len(), 2);
        assert_eq!(tables[1].title, "Comparisons of Column Means");
        assert_eq!(tables[1].rows[0][1], Cell::Text("B".into()));
        assert_eq!(tables[1].rows[0][2], Cell::Empty);

        // Ratio PCOMPUTE: % in grp 1 = [1] / ([1] + [2]) * 100 = 50.0%
        let ratio_tables = run_ctables(
            ds,
            "/PCOMPUTE &pct1 = EXPR([1] / ([1] + [2]) * 100) \
             /PPROPERTIES &pct1 LABEL='% Group 1' FORMAT=COUNT PCT40.1 \
             /TABLE grp [COUNT] /CATEGORIES VARIABLES=grp [1, 2, &pct1]",
        );
        let pct_row = ratio_tables[0]
            .rows
            .iter()
            .find(|r| r[1] == Cell::Text("% Group 1".into()))
            .unwrap();
        assert_eq!(pct_row[2], Cell::Text("50.0%".into()));
    }

    #[test]
    fn dict_mrsets_dichotomy_counts_pcts_and_label_sources() {
        let mut ds = Dataset::default();
        let mut b1 = make_num_var("b1", Measure::Nominal);
        b1.label = "Brand Alpha".into();
        b1.value_labels = Some(ValueLabelSet {
            labels: vec![(Value::Num(1.0), "Aware Alpha".into())],
        });
        let mut b2 = make_num_var("b2", Measure::Nominal);
        b2.label = "Brand Beta".into();
        b2.value_labels = Some(ValueLabelSet {
            labels: vec![(Value::Num(1.0), "Aware Beta".into())],
        });
        let mut b3 = make_num_var("b3", Measure::Nominal);
        b3.label = "Brand Gamma".into();
        b3.value_labels = Some(ValueLabelSet {
            labels: vec![(Value::Num(1.0), "Aware Gamma".into())],
        });
        ds.dict.vars.extend([b1, b2, b3]);
        // 4 respondents:
        // R0: b1=1, b2=1, b3=0
        // R1: b1=1, b2=0, b3=1
        // R2: b1=0, b2=0, b3=0 (not in valid respondent base)
        // R3: b1=1, b2=1, b3=1
        // Base N = 3, Total responses = 7. Counts: b1=3 (100%), b2=2 (66.7%), b3=2 (66.7%).
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 1.0, 0.0, 1.0]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 0.0, 0.0, 1.0]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![0.0, 1.0, 0.0, 1.0]),
        });
        ds.dict.n_cases = 4;
        ds.dict.mrsets.push(MrSet {
            name: "$brands".into(),
            label: "Brand Awareness".into(),
            kind: MrSetKind::Dichotomy {
                counted: Value::Num(1.0),
                label_source: MrLabelSource::VarLabels,
            },
            variables: vec!["b1".into(), "b2".into(), "b3".into()],
        });
        ds.dict.mrsets.push(MrSet {
            name: "$brands_cv".into(),
            label: "Brand Awareness CV".into(),
            kind: MrSetKind::Dichotomy {
                counted: Value::Num(1.0),
                label_source: MrLabelSource::CountedValueLabel,
            },
            variables: vec!["b1".into(), "b2".into(), "b3".into()],
        });

        let tables = run_ctables(
            ds.clone(),
            "/TABLE $brands [COUNT F8.0, RESPONSES F8.0, COLPCT.COUNT PCT40.1, COLPCT.RESPONSES.COUNT PCT40.1, VALIDN F8.0] \
             /CATEGORIES VARIABLES=$brands TOTAL=YES",
        );
        let t = &tables[0];
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[0][0], Cell::Text("Brand Awareness".into()));
        assert_eq!(t.rows[0][1], Cell::Text("Brand Alpha".into()));
        assert_eq!(t.rows[0][2], Cell::Num(3.0, 0));
        assert_eq!(t.rows[0][3], Cell::Num(3.0, 0));
        assert_eq!(t.rows[0][4], Cell::Text("100.0%".into()));
        assert_eq!(t.rows[0][5], Cell::Text("42.9%".into()));
        assert_eq!(t.rows[0][6], Cell::Num(3.0, 0));

        // Total row: unique base = 3, total responses = 7, both % = 100.0%
        assert_eq!(t.rows[3][1], Cell::Text("Total".into()));
        assert_eq!(t.rows[3][2], Cell::Num(3.0, 0));
        assert_eq!(t.rows[3][3], Cell::Num(7.0, 0));
        assert_eq!(t.rows[3][4], Cell::Text("100.0%".into()));
        assert_eq!(t.rows[3][5], Cell::Text("100.0%".into()));
        assert_eq!(t.rows[3][6], Cell::Num(3.0, 0));

        // CountedValueLabel uses value labels of the counted value
        let tables_cv = run_ctables(ds, "/TABLE $brands_cv [COUNT F8.0]");
        assert_eq!(tables_cv[0].rows[0][1], Cell::Text("Aware Alpha".into()));
        assert_eq!(tables_cv[0].rows[1][1], Cell::Text("Aware Beta".into()));
        assert_eq!(tables_cv[0].rows[2][1], Cell::Text("Aware Gamma".into()));
    }

    #[test]
    fn dict_mrsets_category_countduplicates_no_vs_yes() {
        let mut ds = Dataset::default();
        let vlabels = ValueLabelSet {
            labels: vec![
                (Value::Num(1.0), "Coffee".into()),
                (Value::Num(2.0), "Tea".into()),
                (Value::Num(3.0), "Juice".into()),
            ],
        };
        for name in ["c1", "c2", "c3"] {
            let mut v = make_num_var(name, Measure::Nominal);
            v.value_labels = Some(vlabels.clone());
            ds.dict.vars.push(v);
        }
        // R0: 1, 1, 2 (duplicate 1!)
        // R1: 2, 3, SYSMIS
        // R2: SYSMIS, SYSMIS, SYSMIS (not in valid respondent base)
        let sm = stats::SYSMIS;
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 2.0, sm]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![1.0, 3.0, sm]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(vec![2.0, sm, sm]),
        });
        ds.dict.n_cases = 3;
        ds.dict.mrsets.push(MrSet {
            name: "$drinks".into(),
            label: "Favourite Drinks".into(),
            kind: MrSetKind::Category,
            variables: vec!["c1".into(), "c2".into(), "c3".into()],
        });

        // COUNTDUPLICATES=NO (default): Coffee=1, Tea=2, Juice=1; Total count=2, responses=4.
        let t_no = run_ctables(
            ds.clone(),
            "/MRSETS COUNTDUPLICATES=NO \
             /TABLE $drinks [COUNT F8.0, RESPONSES F8.0, COLPCT.COUNT PCT40.1, COLPCT.RESPONSES.COUNT PCT40.1] \
             /CATEGORIES VARIABLES=$drinks TOTAL=YES",
        );
        let t0 = &t_no[0];
        assert_eq!(t0.rows[0][1], Cell::Text("Coffee".into()));
        assert_eq!(t0.rows[0][2], Cell::Num(1.0, 0));
        assert_eq!(t0.rows[0][3], Cell::Num(1.0, 0));
        assert_eq!(t0.rows[0][4], Cell::Text("50.0%".into()));
        assert_eq!(t0.rows[0][5], Cell::Text("25.0%".into()));
        assert_eq!(t0.rows[3][1], Cell::Text("Total".into()));
        assert_eq!(t0.rows[3][2], Cell::Num(2.0, 0));
        assert_eq!(t0.rows[3][3], Cell::Num(4.0, 0));

        // COUNTDUPLICATES=YES: Coffee=2, Tea=2, Juice=1; Total count=2 (unique!), responses=5.
        let t_yes = run_ctables(
            ds,
            "/MRSETS COUNTDUPLICATES=YES \
             /TABLE $drinks [COUNT F8.0, RESPONSES F8.0, COLPCT.COUNT PCT40.1, COLPCT.RESPONSES.COUNT PCT40.1] \
             /CATEGORIES VARIABLES=$drinks TOTAL=YES",
        );
        let t1 = &t_yes[0];
        assert_eq!(t1.rows[0][1], Cell::Text("Coffee".into()));
        assert_eq!(t1.rows[0][2], Cell::Num(2.0, 0));
        assert_eq!(t1.rows[0][3], Cell::Num(2.0, 0));
        assert_eq!(t1.rows[0][4], Cell::Text("100.0%".into()));
        assert_eq!(t1.rows[0][5], Cell::Text("40.0%".into()));
        assert_eq!(t1.rows[3][1], Cell::Text("Total".into()));
        assert_eq!(t1.rows[3][2], Cell::Num(2.0, 0));
        assert_eq!(t1.rows[3][3], Cell::Num(5.0, 0));
    }

    #[test]
    fn inline_mdgroup_string_and_mrset_in_columns() {
        let mut ds = Dataset::default();
        let mut s1 = make_str_var("s1", 8);
        s1.label = "Feature X".into();
        let mut s2 = make_str_var("s2", 8);
        s2.label = "Feature Y".into();
        let mut reg = make_str_var("reg", 8);
        reg.label = "Region".into();
        ds.dict.vars.extend([s1, s2, reg]);
        ds.columns.push(Column {
            values: ColumnValues::Str(vec![
                Some("Yes".into()),
                Some("Yes".into()),
                Some("No".into()),
                Some("Yes".into()),
            ]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Str(vec![
                Some("Yes".into()),
                Some("No".into()),
                Some("Yes".into()),
                Some("No".into()),
            ]),
        });
        ds.columns.push(Column {
            values: ColumnValues::Str(vec![
                Some("East".into()),
                Some("East".into()),
                Some("West".into()),
                Some("West".into()),
            ]),
        });
        ds.dict.n_cases = 4;

        // MRSET in columns: reg BY $feat
        let tables = run_ctables(
            ds,
            "/MDGROUP NAME=$feat LABEL='Features' VARIABLES=s1 TO s2 VALUE='Yes' \
             /TABLE reg [COUNT F8.0, ROWPCT.COUNT PCT40.1] BY $feat \
             /CATEGORIES VARIABLES=$feat TOTAL=YES",
        );
        let t = &tables[0];
        // East: R0 (X,Y), R1 (X) -> base=2; X=2 (100%), Y=1 (50%), Total=2 (100%)
        let east_row = t
            .rows
            .iter()
            .find(|r| r[1] == Cell::Text("East".into()))
            .unwrap();
        assert_eq!(east_row[2], Cell::Num(2.0, 0));
        assert_eq!(east_row[3], Cell::Text("100.0%".into()));
        assert_eq!(east_row[4], Cell::Num(1.0, 0));
        assert_eq!(east_row[5], Cell::Text("50.0%".into()));
        assert_eq!(east_row[6], Cell::Num(2.0, 0));
        assert_eq!(east_row[7], Cell::Text("100.0%".into()));
    }

    #[test]
    fn mrset_by_mrset_and_comparetest_prop() {
        let mut ds = Dataset::default();
        for (name, lbl) in [
            ("aw1", "Aware A"),
            ("aw2", "Aware B"),
            ("co1", "Consider A"),
            ("co2", "Consider B"),
            ("grp", "Group"),
        ] {
            let mut v = make_num_var(name, Measure::Nominal);
            v.label = lbl.into();
            ds.dict.vars.push(v);
        }
        // 40 cases:
        // grp=1 (20 cases): 18 have aw1=1, 4 have aw2=1; co1=1 for first 15, co2=1 for last 10
        // grp=2 (20 cases): 5 have aw1=1, 17 have aw2=1; co1=1 for first 8, co2=1 for last 14
        let mut aw1 = Vec::new();
        let mut aw2 = Vec::new();
        let mut co1 = Vec::new();
        let mut co2 = Vec::new();
        let mut grp = Vec::new();
        for i in 0..20 {
            aw1.push(if i < 18 { 1.0 } else { 0.0 });
            aw2.push(if i >= 16 { 1.0 } else { 0.0 });
            co1.push(if i < 15 { 1.0 } else { 0.0 });
            co2.push(if i >= 10 { 1.0 } else { 0.0 });
            grp.push(1.0);
        }
        for i in 0..20 {
            aw1.push(if i < 5 { 1.0 } else { 0.0 });
            aw2.push(if i >= 3 { 1.0 } else { 0.0 });
            co1.push(if i < 8 { 1.0 } else { 0.0 });
            co2.push(if i >= 6 { 1.0 } else { 0.0 });
            grp.push(2.0);
        }
        for vals in [aw1, aw2, co1, co2, grp] {
            ds.columns.push(Column {
                values: ColumnValues::Num(vals),
            });
        }
        ds.dict.n_cases = 40;
        ds.dict.mrsets.push(MrSet {
            name: "$aware".into(),
            label: "Awareness".into(),
            kind: MrSetKind::Dichotomy {
                counted: Value::Num(1.0),
                label_source: MrLabelSource::VarLabels,
            },
            variables: vec!["aw1".into(), "aw2".into()],
        });
        ds.dict.mrsets.push(MrSet {
            name: "$cons".into(),
            label: "Consideration".into(),
            kind: MrSetKind::Dichotomy {
                counted: Value::Num(1.0),
                label_source: MrLabelSource::VarLabels,
            },
            variables: vec!["co1".into(), "co2".into()],
        });

        // MRSET x MRSET
        let cross = run_ctables(
            ds.clone(),
            "/TABLE $aware [COUNT F8.0, COLPCT.COUNT PCT40.1] BY $cons \
             /CATEGORIES VARIABLES=$aware TOTAL=YES \
             /CATEGORIES VARIABLES=$cons TOTAL=YES",
        );
        let t = &cross[0];
        // Every case has at least one aw=1 and at least one co=1 -> Total x Total == 40
        assert_eq!(t.rows[2][1], Cell::Text("Total".into()));
        assert_eq!(t.rows[2][6], Cell::Num(40.0, 0));
        assert_eq!(t.rows[2][7], Cell::Text("100.0%".into()));

        // COMPARETEST TYPE=PROP on $aware BY grp
        let sig = run_ctables(
            ds,
            "/TABLE $aware [COUNT F8.0, COLPCT.COUNT PCT40.1] BY grp \
             /CATEGORIES VARIABLES=$aware TOTAL=YES \
             /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE",
        );
        assert_eq!(sig.len(), 2);
        let comp = &sig[1];
        // Total row must be omitted from compare table -> 2 rows (Aware A, Aware B)
        assert_eq!(comp.rows.len(), 2);
        // Aware A: grp 1 (18/20=90%) beats grp 2 (5/20=25%) -> col A has "B"
        assert_eq!(comp.rows[0][2], Cell::Text("B".into()));
        assert_eq!(comp.rows[0][3], Cell::Empty);
        // Aware B: grp 2 (17/20=85%) beats grp 1 (4/20=20%) -> col B has "A"
        assert_eq!(comp.rows[1][2], Cell::Empty);
        assert_eq!(comp.rows[1][3], Cell::Text("A".into()));
    }

    #[test]
    fn stacked_banner_comparetest_apa_and_unweighted_weighted_bases() {
        let mut ds = Dataset::default();
        ds.dict.vars.push(make_num_var("q", Measure::Nominal));
        ds.dict.vars.push(make_str_var("region", 8));
        ds.dict.vars.push(make_str_var("gender", 8));
        ds.dict.vars.push(make_num_var("w", Measure::Scale));
        ds.dict.weight = Some(3);

        let mut q = Vec::new();
        let mut reg = Vec::new();
        let mut genders = Vec::new();
        let mut w = Vec::new();
        // 40 North (32 q=1, 8 q=2, weight 2.0) + 40 South (10 q=1, 30 q=2, weight 1.0)
        for i in 0..80 {
            let is_north = i < 40;
            let is_male = (i % 2) == 0;
            let qv = if is_north {
                if i < 32 { 1.0 } else { 2.0 }
            } else if i < 50 {
                1.0
            } else {
                2.0
            };
            q.push(qv);
            reg.push(Some(if is_north { "North" } else { "South" }.to_string()));
            genders.push(Some(if is_male { "Male" } else { "Female" }.to_string()));
            w.push(if is_north { 2.0 } else { 1.0 });
        }
        ds.columns.push(Column {
            values: ColumnValues::Num(q),
        });
        ds.columns.push(Column {
            values: ColumnValues::Str(reg),
        });
        ds.columns.push(Column {
            values: ColumnValues::Str(genders),
        });
        ds.columns.push(Column {
            values: ColumnValues::Num(w),
        });
        ds.dict.n_cases = 80;

        let tables = run_ctables(
            ds,
            "/TABLE q [UNWEIGHTED COUNT F8.0, WEIGHTED COUNT F8.0, COLPCT.COUNT PCT40.1] BY region + gender \
             /CATEGORIES VARIABLES=q TOTAL=YES POSITION=BEFORE \
             /COMPARETEST TYPE=PROP ALPHA=0.05 ADJUST=NONE APA=YES",
        );
        assert_eq!(tables.len(), 1);
        let t = &tables[0];
        // Stacked banner headers carry (A)/(B) per banner group (string categories sort alphabetically)
        assert!(t.column_titles.iter().any(|h| h.contains("North (A)")));
        assert!(t.column_titles.iter().any(|h| h.contains("South (B)")));
        assert!(t.column_titles.iter().any(|h| h.contains("Female (A)")));
        assert!(t.column_titles.iter().any(|h| h.contains("Male (B)")));
        // Total row: North unweighted=40, weighted=80
        assert_eq!(t.rows[0][1], Cell::Text("Total".into()));
        assert_eq!(t.rows[0][2], Cell::Num(40.0, 0));
        assert_eq!(t.rows[0][3], Cell::Num(80.0, 0));
        // q=1.00 row: North beats South -> significance letter "B" on Column % (col 4), NOT on Unweighted Count (col 2)
        assert_eq!(t.rows[1][2], Cell::Num(32.0, 0));
        assert_eq!(t.rows[1][4], Cell::Text("80.0% B".into()));
        // Footnotes include multi-banner Comparison groups legend
        assert!(t.footnotes.iter().any(|f| f.contains("Comparison groups:")));
    }
}
