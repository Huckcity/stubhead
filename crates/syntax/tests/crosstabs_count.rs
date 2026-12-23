//! CROSSTABS `/COUNT`: how non-integer case weights are counted.
//!
//! Until 0.5.1 the subcommand was ignored: 2-way tables always used raw
//! weights, so `/COUNT ROUND CELL` (which SPSS's Crosstabs dialog pastes into
//! every CROSSTABS) printed 2.80 where SPSS prints 3. The 3-way path rounded
//! every case weight, whatever the syntax asked for.
//!
//! The oracle for the 2-way modes is PSPP's Autotest case "CROSSTABS rounding
//! weights with COUNT" (`tests/language/commands/crosstabs.at`), copied
//! unchanged into `fixtures/`.

use stubhead_core::{Dataset, Session};

fn csv(script: &str) -> String {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, script).unwrap_or_else(|e| panic!("{e}"));
    stubhead_output::items_to_csv(&session.output)
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.trim_end().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn two_way_count_modes_match_pspp() {
    let script = include_str!("fixtures/crosstabs_count.sps");
    let expected = include_str!("fixtures/crosstabs_count.pspp.csv");
    assert_eq!(lines(&csv(script)), lines(expected));
}

const DATA3: &str = "DATA LIST NOTABLE LIST /x y z w.
BEGIN DATA.
1 1 1 1.4
1 1 1 1.4
1 2 1 1.6
2 1 2 1
2 2 2 2.3
1 2 2 0.4
END DATA.
WEIGHT BY w.
";

fn count_rows(out: &str) -> Vec<String> {
    lines(out)
        .into_iter()
        .filter(|l| l.contains(",Count,") || l.starts_with("x × y × z,"))
        .collect()
}

#[test]
fn three_way_uses_raw_weights_without_count() {
    let out = csv(&format!("{DATA3}CROSSTABS /TABLES x BY y BY z."));
    assert_eq!(
        count_rows(&out),
        [
            "x × y × z,8.10,100.0%,.00,.0%,8.10,100.0%",
            "z,1.00,x,1.00,Count,2.80,1.60,4.40",
            ",,Total,,Count,2.80,1.60,4.40",
            ",2.00,x,1.00,Count,.00,.40,.40",
            ",,,2.00,Count,1.00,2.30,3.30",
            ",,Total,,Count,1.00,2.70,3.70",
        ]
    );
}

#[test]
fn three_way_round_cell_rounds_and_drops_empty_rows() {
    let out = csv(&format!(
        "{DATA3}CROSSTABS /TABLES x BY y BY z /COUNT ROUND CELL."
    ));
    assert_eq!(
        count_rows(&out),
        [
            "x × y × z,8.00,100.0%,.00,.0%,8.00,100.0%",
            "z,1.00,x,1.00,Count,3.00,2.00,5.00",
            ",,Total,,Count,3.00,2.00,5.00",
            ",2.00,x,2.00,Count,1.00,2.00,3.00",
            ",,Total,,Count,1.00,2.00,3.00",
        ]
    );
}

#[test]
fn three_way_case_truncate_truncates_each_weight() {
    let out = csv(&format!(
        "{DATA3}CROSSTABS /TABLES x BY y BY z /COUNT CASE TRUNCATE."
    ));
    // 1.4 → 1, 1.6 → 1, 2.3 → 2, 0.4 → 0 (dropped).
    assert_eq!(
        count_rows(&out),
        [
            "x × y × z,6.00,100.0%,.00,.0%,6.00,100.0%",
            "z,1.00,x,1.00,Count,2.00,1.00,3.00",
            ",,Total,,Count,2.00,1.00,3.00",
            ",2.00,x,2.00,Count,1.00,2.00,3.00",
            ",,Total,,Count,1.00,2.00,3.00",
        ]
    );
}

#[test]
fn rounded_cells_feed_percentages_and_chi_square() {
    // Cells 2.8/3.2/1/2 round to 3/3/1/2. Pearson chi-square on [[3,3],[1,2]]
    // with n = 9 is 0.225 (SciPy `chi2_contingency(..., correction=False)`).
    let out = csv("DATA LIST NOTABLE LIST /x y w.
BEGIN DATA.
1 1 1.4
1 1 1.4
1 2 1.6
1 2 1.6
2 1 1
2 2 2
END DATA.
WEIGHT BY w.
CROSSTABS /TABLES x BY y /CELLS=COUNT ROW /STATISTICS=CHISQ /COUNT ROUND CELL.");
    let l = lines(&out);
    assert!(
        l.contains(&",,Row %,50.0%,50.0%,100.0%".to_string()),
        "{out}"
    );
    assert!(
        l.contains(&"Pearson Chi-Square,.23,1.00,.635".to_string()),
        "{out}"
    );
    assert!(
        l.contains(&"N of Valid Cases,9.00,,,,".to_string()),
        "{out}"
    );
}

#[test]
fn fisher_one_tailed_takes_the_observed_tail() {
    // SciPy: fisher_exact([[3,3],[1,2]]) two-sided 1.0; the observed side
    // (a = 3 above its expectation 2.67) is alternative='greater', .595.
    let out = csv("DATA LIST NOTABLE LIST /x y n.
BEGIN DATA.
1 1 3
1 2 3
2 1 1
2 2 2
END DATA.
WEIGHT BY n.
CROSSTABS /TABLES x BY y /STATISTICS=CHISQ.");
    assert!(
        lines(&out).contains(&"Fisher's Exact Test,,,,1.000,.595".to_string()),
        "{out}"
    );
}
