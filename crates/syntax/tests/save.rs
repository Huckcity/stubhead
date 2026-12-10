//! `SAVE` and `XSAVE` write a real system file (Huckcity/regwright-engine#11:
//! they used to keep the dataset in memory only, so a cleaning script ending in
//! `SAVE OUTFILE=` silently produced nothing).

use std::path::{Path, PathBuf};

use stubhead_core::{ColumnValues, Dataset, FileAccess, Session};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("stubhead-save-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

const DATA: &str = "DATA LIST LIST /id score grp (F8.0 F8.2 F8.0).
BEGIN DATA
1 10.5 1
2 20.25 2
3 30 1
4 40 2
END DATA.
VARIABLE LABELS score 'Test score'.
VALUE LABELS grp 1 'Control' 2 'Treatment'.
";

/// Run `DATA` + `tail` in an allowed session; returns the session.
fn run(tail: &str) -> Session {
    let mut session = Session::new(Dataset::default());
    session.file_access = FileAccess::Allowed;
    stubhead_syntax::run(&mut session, &format!("{DATA}{tail}")).expect("syntax runs");
    session
}

fn names(ds: &Dataset) -> Vec<String> {
    ds.dict.vars.iter().map(|v| v.name.clone()).collect()
}

fn nums(ds: &Dataset, name: &str) -> Vec<f64> {
    let idx = ds.dict.by_name(name).unwrap_or_else(|| panic!("no {name}"));
    match &ds.columns[idx].values {
        ColumnValues::Num(v) => v.clone(),
        ColumnValues::Str(_) => panic!("{name} is a string"),
    }
}

#[test]
fn save_writes_a_system_file_with_data_and_labels() {
    let dir = Scratch::new("basic");
    let out = dir.path("clean.sav");
    run(&format!("SAVE OUTFILE={}.\n", quoted(&out)));
    let bytes = std::fs::read(&out).expect("SAVE must create the file");
    assert_eq!(&bytes[..4], b"$FL2", "uncompressed system file by default");
    let back = stubhead_sav::read_path(&out).unwrap();
    assert_eq!(names(&back), ["id", "score", "grp"]);
    assert_eq!(nums(&back, "score"), [10.5, 20.25, 30.0, 40.0]);
    let score = &back.dict.vars[1];
    assert_eq!(score.label, "Test score");
    let grp = &back.dict.vars[2];
    assert_eq!(
        grp.value_labels.as_ref().and_then(|l| l.get_num(2.0)),
        Some("Treatment")
    );
}

#[test]
fn xsave_writes_too() {
    let dir = Scratch::new("xsave");
    let out = dir.path("x.sav");
    run(&format!("XSAVE OUTFILE={}.\nEXECUTE.\n", quoted(&out)));
    assert_eq!(stubhead_sav::read_path(&out).unwrap().n_cases(), 4);
}

#[test]
fn rename_keep_drop_shape_the_file_not_the_active_dataset() {
    let dir = Scratch::new("shape");
    let renamed = dir.path("renamed.sav");
    let kept = dir.path("kept.sav");
    let dropped = dir.path("dropped.sav");
    let session = run(&format!(
        "SAVE OUTFILE={} /RENAME=(score grp=points arm).\n\
         SAVE OUTFILE={} /RENAME=(score=points) /KEEP=grp points.\n\
         SAVE OUTFILE={} /DROP=score.\n",
        quoted(&renamed),
        quoted(&kept),
        quoted(&dropped)
    ));
    assert_eq!(
        names(session.active()),
        ["id", "score", "grp"],
        "SAVE must not rename or drop variables in the active dataset"
    );
    assert_eq!(
        names(&stubhead_sav::read_path(&renamed).unwrap()),
        ["id", "points", "arm"]
    );
    let k = stubhead_sav::read_path(&kept).unwrap();
    assert_eq!(
        names(&k),
        ["grp", "points"],
        "KEEP order, using the new name"
    );
    assert_eq!(nums(&k, "points"), [10.5, 20.25, 30.0, 40.0]);
    assert_eq!(
        names(&stubhead_sav::read_path(&dropped).unwrap()),
        ["id", "grp"]
    );
}

#[test]
fn unselected_delete_drops_filtered_cases_only_in_the_file() {
    let dir = Scratch::new("unselected");
    let retain = dir.path("retain.sav");
    let delete = dir.path("delete.sav");
    let session = run(&format!(
        "COMPUTE keep = grp = 1.\nFILTER BY keep.\n\
         SAVE OUTFILE={}.\nSAVE OUTFILE={} /UNSELECTED=DELETE.\n",
        quoted(&retain),
        quoted(&delete)
    ));
    assert_eq!(session.active().n_cases(), 4);
    assert_eq!(stubhead_sav::read_path(&retain).unwrap().n_cases(), 4);
    let d = stubhead_sav::read_path(&delete).unwrap();
    assert_eq!(nums(&d, "id"), [1.0, 3.0]);
}

#[test]
fn compression_follows_the_subcommand_or_the_zsav_extension() {
    let dir = Scratch::new("compression");
    let cases = [
        ("plain.sav", "", b"$FL2", 0u8),
        ("bytecode.sav", " /COMPRESSED", b"$FL2", 1),
        ("z.sav", " /ZCOMPRESSED", b"$FL3", 2),
        ("auto.zsav", "", b"$FL3", 2),
        ("forced.zsav", " /UNCOMPRESSED", b"$FL2", 0),
    ];
    for (name, sub, magic, code) in cases {
        let out = dir.path(name);
        run(&format!("SAVE OUTFILE={}{sub}.\n", quoted(&out)));
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(&bytes[..4], magic, "{name}");
        // Header compression field: 4 + 60 + 4 (layout code) + 4 (case size) = offset 72.
        assert_eq!(bytes[72], code, "{name} compression code");
        let back = stubhead_sav::read_path(&out).unwrap();
        assert_eq!(nums(&back, "score"), [10.5, 20.25, 30.0, 40.0], "{name}");
    }
}

#[test]
fn file_handles_and_a_later_get_in_another_run_see_the_file() {
    let dir = Scratch::new("handle");
    let out = dir.path("via-handle.sav");
    run(&format!(
        "FILE HANDLE clean /NAME={}.\nSAVE OUTFILE=clean.\n",
        quoted(&out)
    ));
    let mut later = Session::new(Dataset::default());
    stubhead_syntax::run(
        &mut later,
        &format!("GET FILE={}.\nDESCRIPTIVES score.", quoted(&out)),
    )
    .expect("a second run reads what the first saved");
    assert_eq!(later.active().n_cases(), 4);
}

#[test]
fn save_reports_what_it_cannot_do() {
    let dir = Scratch::new("errors");
    let mut session = Session::new(Dataset::default());
    let err = stubhead_syntax::run(&mut session, &format!("{DATA}SAVE /KEEP=id.\n"))
        .expect_err("SAVE without OUTFILE");
    assert!(err.to_string().contains("requires OUTFILE"), "{err}");

    let secret = dir.path("secret.sav");
    let mut session = Session::new(Dataset::default());
    let err = stubhead_syntax::run(
        &mut session,
        &format!("{DATA}SAVE OUTFILE={} /PASSWORD='x'.\n", quoted(&secret)),
    )
    .expect_err("encrypted SAVE is unsupported");
    assert!(err.to_string().contains("PASSWORD"), "{err}");
    assert!(
        !secret.exists(),
        "no unencrypted copy when a password was asked for"
    );

    let missing_dir = dir.path("no-such-dir").join("x.sav");
    let mut session = Session::new(Dataset::default());
    let err = stubhead_syntax::run(
        &mut session,
        &format!("{DATA}SAVE OUTFILE={}.\n", quoted(&missing_dir)),
    )
    .expect_err("a failed write is an error, not silence");
    assert!(err.to_string().contains("writing"), "{err}");
}
