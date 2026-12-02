//! `MRSETS` command: define, delete, and display multiple response sets.

use stubhead_core::{
    Cell, Command, Error, MrLabelSource, MrSet, MrSetKind, OutputItem, Result, Table, TokenKind,
    Value, VarType,
};

use crate::Runtime;
use crate::commands::Cur;

pub fn run(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    let mut cur = Cur::new(&cmd.tokens);
    while !cur.at_end() {
        cur.match_punct('/');
        let sub = match cur.word() {
            Some(w) => w.to_ascii_uppercase(),
            None => {
                return Err(Error::semantic(
                    "MRSETS: expected MDGROUP, MCGROUP, DELETE, or DISPLAY subcommand".to_string(),
                ));
            }
        };
        match sub.as_str() {
            "MDGROUP" => exec_mdgroup(rt, &mut cur)?,
            "MCGROUP" => exec_mcgroup(rt, &mut cur)?,
            "DELETE" => exec_delete(rt, &mut cur)?,
            "DISPLAY" => exec_display(rt, &mut cur)?,
            other => {
                return Err(Error::semantic(format!(
                    "MRSETS: unknown subcommand {other}"
                )));
            }
        }
    }
    Ok(())
}

fn parse_mrset_name(cur: &mut Cur) -> Result<String> {
    let bracketed = cur.match_punct('[');
    let raw = cur
        .word()
        .ok_or_else(|| Error::semantic("MRSETS: expected multiple response set name".to_string()))?
        .to_string();
    if bracketed {
        cur.expect_punct(']')?;
    }
    if !raw.starts_with('$') || raw.len() < 2 {
        return Err(Error::semantic(format!(
            "MRSETS: `{raw}' is not valid here because this identifier must start with `$'"
        )));
    }
    Ok(raw)
}

fn parse_mrset_name_list(cur: &mut Cur) -> Result<Option<Vec<String>>> {
    if cur.match_id("ALL") {
        return Ok(None);
    }
    let bracketed = cur.match_punct('[');
    if bracketed && cur.match_id("ALL") {
        cur.expect_punct(']')?;
        return Ok(None);
    }
    let mut names = Vec::new();
    while !cur.at_end() && !cur.peek_punct('/') {
        if bracketed && cur.match_punct(']') {
            return Ok(Some(names));
        }
        if cur.match_punct(',') {
            continue;
        }
        let w = cur
            .word()
            .ok_or_else(|| {
                Error::semantic("MRSETS: expected multiple response set name or ALL".to_string())
            })?
            .to_string();
        if !w.starts_with('$') || w.len() < 2 {
            return Err(Error::semantic(format!(
                "MRSETS: `{w}' is not valid here because this identifier must start with `$'"
            )));
        }
        names.push(w);
        if !bracketed {
            break;
        }
    }
    if bracketed {
        return Err(Error::semantic("MRSETS: expected `]`".to_string()));
    }
    if names.is_empty() {
        return Err(Error::semantic(
            "MRSETS: expected multiple response set name or ALL".to_string(),
        ));
    }
    Ok(Some(names))
}

fn exec_mdgroup(rt: &mut Runtime, cur: &mut Cur) -> Result<()> {
    let mut name: Option<String> = None;
    let mut explicit_label: Option<String> = None;
    let mut label_source_varlabel = false;
    let mut category_labels = MrLabelSource::VarLabels;
    let mut var_indices: Option<Vec<usize>> = None;
    let mut value: Option<Value> = None;

    while !cur.at_end() && !cur.peek_punct('/') {
        let key = cur
            .word()
            .ok_or_else(|| {
                Error::semantic(
                    "MRSETS: expected NAME, VARIABLES, LABEL, LABELSOURCE, VALUE, or CATEGORYLABELS"
                        .to_string(),
                )
            })?
            .to_ascii_uppercase();
        cur.expect_punct('=')?;
        match key.as_str() {
            "NAME" => {
                name = Some(parse_mrset_name(cur)?);
            }
            "LABEL" => {
                let s = cur
                    .string()
                    .ok_or_else(|| {
                        Error::semantic("MRSETS: expected string for LABEL".to_string())
                    })?
                    .to_string();
                explicit_label = Some(s);
            }
            "LABELSOURCE" => {
                let mode = cur
                    .word()
                    .ok_or_else(|| {
                        Error::semantic(
                            "MRSETS: expected VARLABEL or LABEL for LABELSOURCE".to_string(),
                        )
                    })?
                    .to_ascii_uppercase();
                match mode.as_str() {
                    "VARLABEL" => label_source_varlabel = true,
                    "LABEL" => label_source_varlabel = false,
                    other => {
                        return Err(Error::semantic(format!(
                            "MRSETS: unknown LABELSOURCE `{other}'"
                        )));
                    }
                }
            }
            "CATEGORYLABELS" => {
                let mode = cur
                    .word()
                    .ok_or_else(|| {
                        Error::semantic(
                            "MRSETS: expected VARLABELS or COUNTEDVALUES for CATEGORYLABELS"
                                .to_string(),
                        )
                    })?
                    .to_ascii_uppercase();
                match mode.as_str() {
                    "VARLABELS" => category_labels = MrLabelSource::VarLabels,
                    "COUNTEDVALUES" => category_labels = MrLabelSource::CountedValueLabel,
                    other => {
                        return Err(Error::semantic(format!(
                            "MRSETS: unknown CATEGORYLABELS `{other}'"
                        )));
                    }
                }
            }
            "VARIABLES" => {
                let idxs = parse_mrset_vars(rt, cur)?;
                var_indices = Some(idxs);
            }
            "VALUE" => {
                let val = if let Some(s) = cur.string() {
                    Value::Str(s.to_string())
                } else {
                    let sign = if cur.match_punct('-') {
                        -1.0
                    } else {
                        cur.match_punct('+');
                        1.0
                    };
                    let n = cur.number().ok_or_else(|| {
                        Error::semantic("MRSETS: expected integer or string for VALUE".to_string())
                    })?;
                    let signed = sign * n;
                    if signed.fract() != 0.0 || !signed.is_finite() {
                        return Err(Error::semantic(
                            "MRSETS: Numeric VALUE must be an integer".to_string(),
                        ));
                    }
                    Value::Num(signed)
                };
                value = Some(val);
            }
            other => {
                return Err(Error::semantic(format!(
                    "MRSETS: unknown MDGROUP specification `{other}'"
                )));
            }
        }
    }

    let name = name.ok_or_else(|| {
        Error::semantic("MRSETS: Required NAME specification missing from MDGROUP".to_string())
    })?;
    let idxs = var_indices.ok_or_else(|| {
        Error::semantic("MRSETS: Required VARIABLES specification missing from MDGROUP".to_string())
    })?;
    let counted = value.ok_or_else(|| {
        Error::semantic("MRSETS: Required VALUE specification missing from MDGROUP".to_string())
    })?;

    validate_var_group(rt, &idxs, Some(&counted))?;

    let label = if let Some(lbl) = explicit_label {
        lbl
    } else if label_source_varlabel && category_labels == MrLabelSource::CountedValueLabel {
        rt.data().dict.vars[idxs[0]].label.clone()
    } else {
        String::new()
    };

    let variables: Vec<String> = idxs
        .iter()
        .map(|&i| rt.data().dict.vars[i].name.clone())
        .collect();

    upsert_mrset(
        rt,
        MrSet {
            name,
            label,
            kind: MrSetKind::Dichotomy {
                counted,
                label_source: category_labels,
            },
            variables,
        },
    );
    Ok(())
}

fn exec_mcgroup(rt: &mut Runtime, cur: &mut Cur) -> Result<()> {
    let mut name: Option<String> = None;
    let mut label = String::new();
    let mut var_indices: Option<Vec<usize>> = None;

    while !cur.at_end() && !cur.peek_punct('/') {
        let key = cur
            .word()
            .ok_or_else(|| {
                Error::semantic("MRSETS: expected NAME, VARIABLES, or LABEL".to_string())
            })?
            .to_ascii_uppercase();
        cur.expect_punct('=')?;
        match key.as_str() {
            "NAME" => {
                name = Some(parse_mrset_name(cur)?);
            }
            "LABEL" => {
                label = cur
                    .string()
                    .ok_or_else(|| {
                        Error::semantic("MRSETS: expected string for LABEL".to_string())
                    })?
                    .to_string();
            }
            "VARIABLES" => {
                var_indices = Some(parse_mrset_vars(rt, cur)?);
            }
            other => {
                return Err(Error::semantic(format!(
                    "MRSETS: unknown MCGROUP specification `{other}'"
                )));
            }
        }
    }

    let name = name.ok_or_else(|| {
        Error::semantic("MRSETS: Required NAME specification missing from MCGROUP".to_string())
    })?;
    let idxs = var_indices.ok_or_else(|| {
        Error::semantic("MRSETS: Required VARIABLES specification missing from MCGROUP".to_string())
    })?;

    validate_var_group(rt, &idxs, None)?;

    let variables: Vec<String> = idxs
        .iter()
        .map(|&i| rt.data().dict.vars[i].name.clone())
        .collect();

    upsert_mrset(
        rt,
        MrSet {
            name,
            label,
            kind: MrSetKind::Category,
            variables,
        },
    );
    Ok(())
}

/// Parse variable names (supporting `A TO B` and `ALL`) stopping before `SPEC=`.
fn parse_mrset_vars(rt: &Runtime, cur: &mut Cur) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    loop {
        if cur.at_end() || cur.peek_punct('/') || cur.peek_punct('=') {
            break;
        }
        if cur.match_punct(',') {
            continue;
        }
        if let Some(w) = cur.peek_word()
            && is_mrset_spec_keyword(w)
            && matches!(cur.peek_at(1).map(|t| &t.kind), Some(TokenKind::Punct('=')))
        {
            break;
        }
        let word = match cur.word() {
            Some(w) => w,
            None => break,
        };
        if word.eq_ignore_ascii_case("ALL") {
            for idx in 0..rt.data().dict.vars.len() {
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
            continue;
        }
        let start = rt
            .data()
            .dict
            .by_name(word)
            .ok_or_else(|| Error::semantic(format!("MRSETS: unknown variable {word}")))?;
        if cur.match_id("TO") {
            let end_word = cur
                .word()
                .ok_or_else(|| Error::semantic("MRSETS: variable name expected after TO"))?;
            let end =
                rt.data().dict.by_name(end_word).ok_or_else(|| {
                    Error::semantic(format!("MRSETS: unknown variable {end_word}"))
                })?;
            let (lo, hi) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            for idx in lo..=hi {
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
        } else if !out.contains(&start) {
            out.push(start);
        }
    }
    if out.is_empty() {
        return Err(Error::semantic(
            "MRSETS: expected variable name".to_string(),
        ));
    }
    Ok(out)
}

fn is_mrset_spec_keyword(w: &str) -> bool {
    matches!(
        w.to_ascii_uppercase().as_str(),
        "NAME" | "LABEL" | "LABELSOURCE" | "CATEGORYLABELS" | "VARIABLES" | "VALUE"
    )
}

fn validate_var_group(rt: &Runtime, idxs: &[usize], counted: Option<&Value>) -> Result<()> {
    if idxs.len() < 2 {
        return Err(Error::semantic(
            "MRSETS: At least two variables are required".to_string(),
        ));
    }
    let first_is_num = rt.data().dict.vars[idxs[0]].is_numeric();
    let mut min_str_width = u32::MAX;
    for &idx in idxs {
        let var = &rt.data().dict.vars[idx];
        if var.is_numeric() != first_is_num {
            return Err(Error::semantic(
                "MRSETS: All variables in a multiple response set must have the same type"
                    .to_string(),
            ));
        }
        if let VarType::String(w) = var.var_type {
            min_str_width = min_str_width.min(w);
        }
    }
    if let Some(val) = counted {
        match (first_is_num, val) {
            (true, Value::Num(_)) => {}
            (false, Value::Str(s)) => {
                if s.len() > min_str_width as usize {
                    return Err(Error::semantic(
                        "MRSETS: The VALUE string must be no longer than the narrowest variable in the group"
                            .to_string(),
                    ));
                }
            }
            _ => {
                return Err(Error::semantic(
                    "MRSETS: VARIABLES and VALUE must have the same type".to_string(),
                ));
            }
        }
    }
    Ok(())
}

fn upsert_mrset(rt: &mut Runtime, set: MrSet) {
    let mrsets = &mut rt.data_mut().dict.mrsets;
    if let Some(existing) = mrsets
        .iter_mut()
        .find(|m| m.name.eq_ignore_ascii_case(&set.name))
    {
        *existing = set;
    } else {
        mrsets.push(set);
    }
}

fn exec_delete(rt: &mut Runtime, cur: &mut Cur) -> Result<()> {
    let key = cur
        .word()
        .ok_or_else(|| Error::semantic("MRSETS: expected NAME= on DELETE".to_string()))?;
    if !key.eq_ignore_ascii_case("NAME") {
        return Err(Error::semantic(
            "MRSETS: expected NAME= on DELETE".to_string(),
        ));
    }
    cur.expect_punct('=')?;
    match parse_mrset_name_list(cur)? {
        None => rt.data_mut().dict.mrsets.clear(),
        Some(names) => {
            rt.data_mut().dict.mrsets.retain(|m| {
                !names
                    .iter()
                    .any(|target| m.name.eq_ignore_ascii_case(target))
            });
        }
    }
    Ok(())
}

fn exec_display(rt: &mut Runtime, cur: &mut Cur) -> Result<()> {
    let target_names = if cur.at_end() || cur.peek_punct('/') {
        None
    } else {
        let key = cur
            .word()
            .ok_or_else(|| Error::semantic("MRSETS: expected NAME= on DISPLAY".to_string()))?;
        if !key.eq_ignore_ascii_case("NAME") {
            return Err(Error::semantic(
                "MRSETS: expected NAME= on DISPLAY".to_string(),
            ));
        }
        cur.expect_punct('=')?;
        parse_mrset_name_list(cur)?
    };

    let selected: Vec<MrSet> = match target_names {
        None => rt.data().dict.mrsets.clone(),
        Some(names) => names
            .iter()
            .filter_map(|n| rt.data().dict.by_mrset(n).cloned())
            .collect(),
    };

    if selected.is_empty() {
        rt.session.emit(OutputItem::Text(
            "note: MRSETS: The active dataset dictionary does not contain any multiple response sets."
                .to_string(),
        ));
        return Ok(());
    }

    let mut table = Table::new(
        "Multiple Response Sets",
        vec![
            "Name".to_string(),
            "Label".to_string(),
            "Encoding".to_string(),
            "Counted Value".to_string(),
            "Member Variables".to_string(),
        ],
    );
    for set in &selected {
        let (encoding, counted_cell) = match &set.kind {
            MrSetKind::Dichotomy { counted, .. } => {
                let c = match counted {
                    Value::Num(n) => Cell::Text(format!("{}", *n as i64)),
                    Value::Str(s) => Cell::Text(s.clone()),
                };
                ("Dichotomies", c)
            }
            MrSetKind::Category => ("Categories", Cell::Empty),
        };
        table.push_row(vec![
            Cell::Text(set.name.clone()),
            Cell::Text(set.label.clone()),
            Cell::Text(encoding.to_string()),
            counted_cell,
            Cell::Text(set.variables.join("\n")),
        ]);
    }
    rt.session.table(table);
    Ok(())
}

#[cfg(test)]
mod tests {
    use stubhead_core::{Dataset, MrLabelSource, MrSetKind, OutputItem, Session, Value};

    use crate::run;

    #[test]
    fn mrsets_mdgroup_mcgroup_replace_delete_display() {
        let sps = r#"
DATA LIST NOTABLE /w x y z 1-4 a b c d 5-8 (A).
BEGIN DATA.
1234acbd
5678efgh
END DATA.
VARIABLE LABELS w 'First var label' x 'Variable x'.
MRSETS
    /MDGROUP NAME=$a
     LABEL='First multiple dichotomy group'
     CATEGORYLABELS=VARLABELS
     VARIABLES=w x y z
     VALUE=5
    /MDGROUP NAME=$b
     CATEGORYLABELS=COUNTEDVALUES
     LABELSOURCE=VARLABEL
     VARIABLES=w x y z
     VALUE=1
    /MDGROUP NAME=$d
     VARIABLES=a TO d
     VALUE='c'
    /MCGROUP NAME=$e
     LABEL='First multiple category group'
     VARIABLES=w TO z.
"#;
        let mut session = Session::new(Dataset::default());
        run(&mut session, sps).unwrap();
        let dict = &session.active().dict;
        assert_eq!(dict.mrsets.len(), 4);

        let a = dict.by_mrset("$A").unwrap();
        assert_eq!(a.name, "$a");
        assert_eq!(a.label, "First multiple dichotomy group");
        assert_eq!(a.variables, vec!["w", "x", "y", "z"]);
        assert_eq!(
            a.kind,
            MrSetKind::Dichotomy {
                counted: Value::Num(5.0),
                label_source: MrLabelSource::VarLabels
            }
        );

        let b = dict.by_mrset("$b").unwrap();
        assert_eq!(b.label, "First var label");
        assert_eq!(
            b.kind,
            MrSetKind::Dichotomy {
                counted: Value::Num(1.0),
                label_source: MrLabelSource::CountedValueLabel
            }
        );

        let d = dict.by_mrset("$d").unwrap();
        assert_eq!(d.variables, vec!["a", "b", "c", "d"]);
        assert_eq!(
            d.kind,
            MrSetKind::Dichotomy {
                counted: Value::Str("c".to_string()),
                label_source: MrLabelSource::VarLabels
            }
        );

        let e = dict.by_mrset("$e").unwrap();
        assert_eq!(e.kind, MrSetKind::Category);
        assert_eq!(e.label, "First multiple category group");

        // Replace $a case-insensitively, display, delete single, delete all.
        let sps2 = r#"
MRSETS
    /MDGROUP NAME=$A LABEL='Updated' VARIABLES=w x VALUE=2
    /DISPLAY NAME=[$a]
    /DISPLAY NAME=ALL
    /DELETE NAME=[$b $d]
    /DISPLAY NAME=ALL
    /DELETE NAME=ALL
    /DISPLAY NAME=ALL.
"#;
        run(&mut session, sps2).unwrap();
        assert!(session.active().dict.mrsets.is_empty());

        let tables: Vec<_> = session
            .output
            .iter()
            .filter_map(|it| match it {
                OutputItem::Table(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(tables.len(), 3);
        assert_eq!(tables[0].title, "Multiple Response Sets");
        assert_eq!(tables[0].rows.len(), 1);
        assert_eq!(tables[1].rows.len(), 4);
        assert_eq!(tables[2].rows.len(), 2);
    }

    #[test]
    fn mrsets_validation_errors() {
        let setup = "DATA LIST NOTABLE /w x 1-2 a b 3-4 (A).\nBEGIN DATA.\n12ab\nEND DATA.\n";
        for bad in [
            "MRSETS /MDGROUP NAME=x VARIABLES=w x VALUE=1.",
            "MRSETS /MDGROUP NAME=$x VARIABLES=w VALUE=1.",
            "MRSETS /MDGROUP NAME=$x VARIABLES=w a VALUE=1.",
            "MRSETS /MDGROUP NAME=$x VARIABLES=w x VALUE='a'.",
            "MRSETS /MDGROUP NAME=$x VARIABLES=a b VALUE=1.",
            "MRSETS /MDGROUP NAME=$x VARIABLES=w x VALUE=1.5.",
            "MRSETS /MDGROUP NAME=$x VARIABLES=a b VALUE='too_long'.",
        ] {
            let mut session = Session::new(Dataset::default());
            let err = run(&mut session, &format!("{setup}{bad}"));
            assert!(err.is_err(), "expected error for: {bad}");
        }
    }

    #[test]
    fn host_include_insert_remain_blocked() {
        for forbidden in [
            "HOST COMMAND=['echo hi'].",
            "INCLUDE FILE='other.sps'.",
            "INSERT FILE='other.sps'.",
        ] {
            let mut session = Session::new(Dataset::default());
            let err = run(&mut session, forbidden);
            assert!(err.is_err(), "expected blocked error for: {forbidden}");
        }
    }
}
