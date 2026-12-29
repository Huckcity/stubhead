//! The session's `FileAccess` policy is enforced for every syntax command that
//! reads or writes a file. The hosted workbench and the CLI licence gate rely on
//! this: a command missing from a verb blocklist must still be refused here.

use std::path::{Path, PathBuf};

use stubhead_core::{Dataset, FileAccess, Session};

const DEMO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../site/demo/demo.sav");

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("stubhead-file-access-{tag}-{}", std::process::id()));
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

fn session_with(policy: FileAccess) -> Session {
    let mut session = Session::new(stubhead_sav::read_path(DEMO).expect("demo.sav"));
    session.file_access = policy;
    session
}

fn denied() -> FileAccess {
    FileAccess::denied("files are off in this test")
}

/// Run `syntax` under a denied policy and assert it is refused by the policy.
fn assert_refused(syntax: &str, verb: &str) {
    let mut session = session_with(denied());
    let err = stubhead_syntax::run(&mut session, syntax)
        .expect_err(&format!("expected refusal for:\n{syntax}"));
    let msg = err.to_string();
    assert!(
        msg.contains(&format!("cannot {verb}")) && msg.contains("files are off in this test"),
        "wrong error for:\n{syntax}\n-> {msg}"
    );
}

#[test]
fn reads_are_refused_for_every_command_family() {
    let dir = Scratch::new("reads");
    let text = dir.path("rows.txt");
    std::fs::write(&text, "1 2\n3 4\n").unwrap();
    let ods = dir.path("book.ods");
    std::fs::write(&ods, b"not really a workbook").unwrap();
    let sav = quoted(Path::new(DEMO));
    let txt = quoted(&text);
    let cases = [
        format!("GET FILE={sav}."),
        format!("IMPORT FILE={sav}."),
        format!("GET DATA /TYPE=ODS /FILE={}.", quoted(&ods)),
        format!("GET DATA /TYPE=XLSX /FILE={}.", quoted(&ods)),
        format!("GET DATA /TYPE=TXT /FILE={txt} /VARIABLES=a AUTO."),
        format!("DATA LIST FILE={txt} LIST /a b.\nLIST."),
        format!("INPUT PROGRAM.\nDATA LIST FILE={txt} LIST /a b.\nEND INPUT PROGRAM.\nLIST."),
        format!("APPLY DICTIONARY FROM {sav}."),
        format!("SYSFILE INFO {sav}."),
        format!("SYSFILE INFO FILE={sav}."),
        format!("MATCH FILES /FILE=* /TABLE={sav} /BY region."),
        format!("MATCH FILES /FILE={sav} /FILE=*."),
        format!("MATRIX DATA VARIABLES=a b /FILE={txt}."),
        format!("MCONVERT MATRIX=IN({sav})."),
        format!("FACTOR /MATRIX=IN(CORR={sav})."),
        format!("MATRIX.\nMGET /FILE={sav}.\nEND MATRIX."),
    ];
    for syntax in &cases {
        assert_refused(syntax, "read");
    }
}

#[test]
fn writes_are_refused_and_leave_no_file() {
    let dir = Scratch::new("writes");
    let cases = [
        ("export.por", "EXPORT OUTFILE=%."),
        ("save.sav", "SAVE OUTFILE=%."),
        ("xsave.sav", "XSAVE OUTFILE=%."),
        (
            "new.xlsx",
            "SAVE TRANSLATE OUTFILE=% /TYPE=XLS /VERSION=12.",
        ),
        (
            "append.xlsx",
            "SAVE TRANSLATE OUTFILE=% /TYPE=XLS /VERSION=12 /EXCELOPTIONS SHEET='a' /APPEND.",
        ),
        ("save.zsav", "SAVE OUTFILE=% /ZCOMPRESSED /KEEP=region."),
        (
            "msave.sav",
            "MATRIX.\nCOMPUTE X={1,2;3,4}.\nMSAVE X /TYPE=COV /OUTFILE=%.\nEND MATRIX.",
        ),
        (
            "msave2.sav",
            "MATRIX.\nCOMPUTE X={1,2;3,4}.\nSAVE X /OUTFILE=%.\nEND MATRIX.",
        ),
        (
            "mconvert.sav",
            "MATRIX DATA VARIABLES=ROWTYPE_ a b /CONTENTS=CORR.\nBEGIN DATA\nCORR 1\nCORR .5 1\nEND DATA.\nMCONVERT MATRIX=OUT(%).",
        ),
    ];
    for (name, template) in cases {
        let target = dir.path(name);
        let syntax = template.replace('%', &quoted(&target));
        let mut session = session_with(denied());
        let result = stubhead_syntax::run(&mut session, &syntax);
        assert!(
            !target.exists(),
            "{name} was written despite FileAccess::Denied:\n{syntax}"
        );
        let err = result.expect_err(&format!("expected refusal for:\n{syntax}"));
        assert!(
            err.to_string().contains("cannot write"),
            "wrong error for:\n{syntax}\n-> {err}"
        );
    }
}

#[test]
fn allowed_sessions_still_read_and_write() {
    let dir = Scratch::new("allowed");
    let out = dir.path("msave.sav");
    let syntax = format!(
        "MATRIX.\nCOMPUTE X={{1,2;3,4}}.\nMSAVE X /TYPE=COV /OUTFILE={}.\nEND MATRIX.\nSYSFILE INFO {}.",
        quoted(&out),
        quoted(Path::new(DEMO))
    );
    let mut session = session_with(FileAccess::Allowed);
    stubhead_syntax::run(&mut session, &syntax).expect("allowed session runs");
    assert!(out.exists(), "MSAVE should write when files are allowed");
}

#[test]
fn denied_sessions_still_read_their_own_dataset() {
    let canonical = std::fs::canonicalize(DEMO).unwrap();
    let mut session = Session::new(Dataset::default());
    session.file_access = FileAccess::Denied {
        reason: "only the supplied dataset".into(),
        readable: vec![canonical.clone()],
    };
    let syntax = format!(
        "GET FILE={}.\nFREQUENCIES VARIABLES=region.",
        quoted(&canonical)
    );
    stubhead_syntax::run(&mut session, &syntax).expect("own dataset is readable");
    assert_eq!(session.active().n_cases(), 500);
}

#[test]
fn inline_data_needs_no_files() {
    let mut session = Session::new(Dataset::default());
    session.file_access = denied();
    let syntax = "DATA LIST LIST /a b.\nBEGIN DATA\n1 2\n3 4\nEND DATA.\nDESCRIPTIVES a b.";
    stubhead_syntax::run(&mut session, syntax).expect("inline data runs with files denied");
    assert_eq!(session.active().n_cases(), 2);
}
