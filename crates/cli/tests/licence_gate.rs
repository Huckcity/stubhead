//! Release binaries are built with `--features licence-gate`: inspecting files
//! and running syntax on inline data or the built-in demo is free; syntax that
//! opens files, and `--data`, need a valid SBH1 key. CI runs this file with
//! `cargo test -p stubhead-cli --features licence-gate`.
#![cfg(feature = "licence-gate")]

use std::path::PathBuf;
use std::process::{Command, Output};

const DEMO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../site/demo/demo.sav");

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("stubhead-gate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    /// Run `stubhead <args>` with no licence reachable (empty config dirs).
    fn stubhead(&self, args: &[&str], key: Option<&str>) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_stubhead"));
        cmd.args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", &self.0)
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env_remove("STUBHEAD_DEV")
            .env_remove("STUBHEAD_LICENCE");
        if let Some(key) = key {
            cmd.env("STUBHEAD_LICENCE", key);
        }
        cmd.output().expect("spawn stubhead")
    }
    fn script(&self, name: &str, syntax: &str) -> String {
        let path = self.path(name);
        std::fs::write(&path, syntax).unwrap();
        path.display().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn inline_data_runs_without_a_key() {
    let dir = Scratch::new("inline");
    let sps = dir.script(
        "inline.sps",
        "DATA LIST LIST /a b.\nBEGIN DATA\n1 2\n3 4\n5 9\nEND DATA.\nDESCRIPTIVES a b.\n",
    );
    let out = dir.stubhead(&["run", &sps], None);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("Descriptive Statistics"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn demo_runs_without_a_key_and_exports() {
    let dir = Scratch::new("demo");
    let sps = dir.script("demo.sps", "CROSSTABS /TABLES=region BY satisfaction.\n");
    let xlsx = dir.path("out.xlsx");
    let out = dir.stubhead(
        &["run", &sps, "--demo", "--xlsx", &xlsx.display().to_string()],
        None,
    );
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert!(xlsx.exists(), "output export is free");
}

#[test]
fn syntax_that_opens_files_needs_a_key() {
    let dir = Scratch::new("get");
    let own = dir.path("survey.sav");
    std::fs::copy(DEMO, &own).unwrap();
    let sps = dir.script(
        "get.sps",
        &format!(
            "GET FILE='{}'.\nFREQUENCIES VARIABLES=region.\n",
            own.display()
        ),
    );
    let out = dir.stubhead(&["run", &sps], None);
    assert!(!out.status.success(), "GET must need a key");
    let stderr = text(&out.stderr);
    assert!(stderr.contains("needs a Stubhead licence"), "{stderr}");
    assert!(stderr.contains("stubhead.com"), "{stderr}");
    assert!(
        text(&out.stdout).is_empty(),
        "nothing runs before the refusal is reported"
    );
}

#[test]
fn data_flag_needs_a_key() {
    let dir = Scratch::new("data");
    let sps = dir.script("freq.sps", "FREQUENCIES VARIABLES=region.\n");
    let out = dir.stubhead(&["run", &sps, "--data", DEMO], None);
    assert!(!out.status.success(), "--data must need a key");
    assert!(
        text(&out.stderr).contains("needs a Stubhead licence"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn an_invalid_key_is_named_in_the_refusal() {
    let dir = Scratch::new("badkey");
    let sps = dir.script("get.sps", &format!("GET FILE='{DEMO}'.\n"));
    let out = dir.stubhead(&["run", &sps], Some("SBH1.not.valid"));
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("installed key is not valid"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn inspection_stays_free() {
    let dir = Scratch::new("inspect");
    let out = dir.stubhead(&["vars", DEMO], None);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert!(text(&out.stdout).contains("500 cases"));
    let out = dir.stubhead(&["savdump", DEMO], None);
    assert!(out.status.success());
    let out = dir.stubhead(&["licence", "status"], None);
    assert!(
        text(&out.stdout).contains("No licence installed"),
        "{}",
        text(&out.stdout)
    );
}
