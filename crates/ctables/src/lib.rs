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
        Cell, Column, ColumnValues, Dataset, Measure, MissingRules, OutputItem, Token, TokenKind,
        Value, ValueLabelSet, VarType, Variable,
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
            if c.is_ascii_alphabetic() || c == '_' {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '.')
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
}
