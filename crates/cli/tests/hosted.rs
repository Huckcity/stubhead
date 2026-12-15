//! `stubhead run --data` is what the hosted workbench spawns for every user
//! run. Syntax there may read the supplied dataset and nothing else. The
//! hosted image builds without `licence-gate` (it gates server-side).
#![cfg(not(feature = "licence-gate"))]

use std::path::{Path, PathBuf};
use std::process::Command;

const DEMO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../site/demo/demo.sav");

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("stubhead-cli-{tag}-{}", std::process::id()));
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

/// Run `stubhead run <script> --data <dataset>` in `dir`; (success, stdout, stderr).
fn run_hosted(dir: &Scratch, syntax: &str, dataset: &Path) -> (bool, String, String) {
    let script = dir.path("job.sps");
    std::fs::write(&script, syntax).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_stubhead"))
        .arg("run")
        .arg(&script)
        .arg("--data")
        .arg(dataset)
        .current_dir(&dir.0)
        .env_remove("STUBHEAD_LICENCE")
        .output()
        .expect("spawn stubhead");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn dataset_copy(dir: &Scratch) -> PathBuf {
    let path = dir.path("upload.sav");
    std::fs::copy(DEMO, &path).unwrap();
    path
}

#[test]
fn procedures_run_on_the_supplied_dataset() {
    let dir = Scratch::new("ok");
    let data = dataset_copy(&dir);
    let (ok, stdout, stderr) = run_hosted(&dir, "FREQUENCIES VARIABLES=region.\n", &data);
    assert!(ok, "stderr: {stderr}");
    assert!(stdout.contains("Scotland & Wales,119"), "stdout: {stdout}");
}

#[test]
fn msave_cannot_write_outside_the_sandbox() {
    let dir = Scratch::new("msave");
    let data = dataset_copy(&dir);
    let target = dir.path("planted.sav");
    let syntax = format!(
        "MATRIX.\nCOMPUTE X={{1,2;3,4}}.\nMSAVE X /TYPE=COV /OUTFILE='{}'.\nEND MATRIX.\n",
        target.display()
    );
    let (ok, _, stderr) = run_hosted(&dir, &syntax, &data);
    assert!(!ok, "MSAVE must fail in hosted mode");
    assert!(!target.exists(), "MSAVE wrote {}", target.display());
    assert!(stderr.contains("MSAVE"), "stderr: {stderr}");
}

#[test]
fn mconvert_cannot_write_outside_the_sandbox() {
    let dir = Scratch::new("mconvert");
    let data = dataset_copy(&dir);
    let target = dir.path("planted.sav");
    let syntax = format!(
        "MATRIX DATA VARIABLES=ROWTYPE_ a b /CONTENTS=CORR.\nBEGIN DATA\nCORR 1\nCORR .5 1\nEND DATA.\nMCONVERT MATRIX=OUT('{}').\n",
        target.display()
    );
    let (ok, _, stderr) = run_hosted(&dir, &syntax, &data);
    assert!(!ok, "MCONVERT OUT must fail in hosted mode");
    assert!(!target.exists(), "MCONVERT wrote {}", target.display());
    assert!(stderr.contains("cannot write"), "stderr: {stderr}");
}

#[test]
fn other_files_cannot_be_read() {
    let dir = Scratch::new("read");
    let data = dataset_copy(&dir);
    let other = dir.path("someone-else.sav");
    std::fs::copy(DEMO, &other).unwrap();
    // No blocklisted word appears here, so the engine policy must refuse it.
    let syntax = format!("APPLY DICTIONARY FROM '{}'.\n", other.display());
    let (ok, _, stderr) = run_hosted(&dir, &syntax, &data);
    assert!(!ok, "APPLY DICTIONARY must fail in hosted mode");
    assert!(stderr.contains("cannot read"), "stderr: {stderr}");

    let syntax = format!("SYSFILE INFO '{}'.\n", other.display());
    let (ok, stdout, _) = run_hosted(&dir, &syntax, &data);
    assert!(!ok, "SYSFILE INFO must fail in hosted mode");
    assert!(!stdout.contains("File Information"), "stdout: {stdout}");
}

#[test]
fn demo_flag_starts_on_the_built_in_survey() {
    let dir = Scratch::new("demo");
    let script = dir.path("demo.sps");
    std::fs::write(&script, "FREQUENCIES VARIABLES=region.\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_stubhead"))
        .arg("run")
        .arg(&script)
        .arg("--demo")
        .output()
        .expect("spawn stubhead");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("Scotland & Wales,119"), "stdout: {stdout}");
}

#[test]
fn ordinary_syntax_that_mentions_file_words_runs() {
    // Each of these was refused before 0.5.1 because a word anywhere in the
    // script (FILE, GET, SAVE, HOST) matched the hosted blocklist.
    let dir = Scratch::new("words");
    let data = dataset_copy(&dir);
    for (syntax, expect) in [
        (
            "SORT CASES BY region.\nSPLIT FILE LAYERED BY region.\nDESCRIPTIVES VARIABLES=age.\n",
            "Split Values\nVariable,Value\nregion,Scotland & Wales",
        ),
        (
            "VARIABLE LABELS satisfaction 'Satisfaction after you file a claim'.\nFREQUENCIES VARIABLES=satisfaction.\n",
            "Table: satisfaction",
        ),
        (
            "VALUE LABELS region 1 'Get North' 2 'Midlands' 3 'South' 4 'Scotland & Wales'.\nFREQUENCIES VARIABLES=region.\n",
            "Get North",
        ),
        (
            "COMPUTE save = income / 10.\nDESCRIPTIVES VARIABLES=save.\n",
            "save",
        ),
        (
            "TITLE 'Host survey, wave 2'.\nDESCRIPTIVES VARIABLES=age.\n",
            "age",
        ),
        (
            "FILE LABEL 'Import check'.\nDESCRIPTIVES VARIABLES=age.\n",
            "age",
        ),
    ] {
        let (ok, stdout, stderr) = run_hosted(&dir, syntax, &data);
        assert!(ok, "{syntax:?} must run in hosted mode; stderr: {stderr}");
        assert!(stdout.contains(expect), "{syntax:?}: stdout: {stdout}");
    }
}

#[test]
fn file_and_shell_commands_are_refused_by_name() {
    let dir = Scratch::new("verbs");
    let data = dataset_copy(&dir);
    for (syntax, verb) in [
        ("GET FILE='other.sav'.\n", "GET"),
        ("get file='other.sav'.\n", "GET"),
        ("  GET DATA /TYPE=TXT /FILE='x.csv'.\n", "GET"),
        ("* a comment.\nIMPORT FILE='x.por'.\n", "IMPORT"),
        (
            "DESCRIPTIVES VARIABLES=age. SAVE OUTFILE='x.sav'.\n",
            "SAVE",
        ),
        ("XSAVE OUTFILE='x.sav'.\nEXECUTE.\n", "XSAVE"),
        ("EXPORT OUTFILE='x.por'.\n", "EXPORT"),
        ("FILE HANDLE h /NAME='x.sav'.\n", "FILE HANDLE"),
        ("SYSFILE INFO 'x.sav'.\n", "SYSFILE INFO"),
        ("ERASE FILE='x.sav'.\n", "ERASE"),
        ("HOST COMMAND=['id'].\n", "HOST"),
    ] {
        let (ok, _, stderr) = run_hosted(&dir, syntax, &data);
        assert!(!ok, "{syntax:?} must fail in hosted mode");
        assert!(
            stderr.contains(&format!("{verb} is not available")),
            "{syntax:?}: stderr: {stderr}"
        );
    }
}

#[test]
fn commands_built_at_run_time_still_cannot_reach_files_or_a_shell() {
    // The verb check reads the script as written. A macro or DO REPEAT that
    // produces GET or HOST must still be refused by the engine itself.
    let dir = Scratch::new("macro");
    let data = dataset_copy(&dir);
    let other = dir.path("other.sav");
    std::fs::copy(DEMO, &other).unwrap();
    let other = other.display().to_string();
    for syntax in [
        format!("DEFINE !load () GET FILE='{other}' !ENDDEFINE.\n!load.\nLIST.\n"),
        "DEFINE !sh () HOST COMMAND=['id'] !ENDDEFINE.\n!sh.\n".to_string(),
        format!("DO REPEAT v = 'x'.\nGET FILE='{other}'.\nEND REPEAT.\n"),
    ] {
        let (ok, stdout, stderr) = run_hosted(&dir, &syntax, &data);
        assert!(
            !ok,
            "{syntax:?} must fail in hosted mode; stdout: {stdout}; stderr: {stderr}"
        );
    }
}

#[test]
fn shell_and_include_stay_blocked() {
    let dir = Scratch::new("host");
    let data = dataset_copy(&dir);
    for syntax in [
        "HOST COMMAND=['id'].\n",
        "INSERT FILE='x.sps'.\n",
        "INCLUDE 'x.sps'.\n",
    ] {
        let (ok, _, _) = run_hosted(&dir, syntax, &data);
        assert!(!ok, "{syntax} must fail in hosted mode");
    }
}
